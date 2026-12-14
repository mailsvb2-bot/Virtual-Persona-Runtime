use super::*;

fn validating_attempt() -> PreparationStatus {
    PreparationStatus {
        job_id: "job-1".into(),
        reference: ReferenceSummary {
            kind: ReferenceKind::Voice,
            persona_id: "persona-1".into(),
            persona_version: 1,
            media_type: "audio/wav".into(),
            sha256: "a".repeat(64),
            bytes: 44,
        },
        state: "validating".into(),
        dispatch_unresolved: false,
        configuration_sha256: None,
        external_operation_id: None,
        resource_id: None,
    }
}

#[test]
fn validating_attempt_cancellation_preserves_dispatch_fence() {
    let mut attempts = PreparationAttempts {
        voice: Some(validating_attempt()),
        ..PreparationAttempts::default()
    };
    attempts.cancel(ReferenceKind::Voice, "job-1").unwrap();
    assert!(attempts.require_resolved(ReferenceKind::Voice).is_err());
    assert!(attempts.statuses()[0].dispatch_unresolved);
    assert!(attempts.recover().is_ok());
}

#[test]
fn revocation_cancels_only_matching_reference_and_retains_dispatch() {
    let mut status = validating_attempt();
    status.configuration_sha256 = Some([3; 32]);
    let digest = status.reference.sha256.clone();
    let mut attempts = PreparationAttempts {
        voice: Some(status),
        ..PreparationAttempts::default()
    };
    attempts.revoke_reference("unrelated").unwrap();
    assert_eq!(attempts.statuses()[0].state, "validating");
    attempts.revoke_reference(&digest).unwrap();
    assert_eq!(attempts.statuses()[0].state, "cancelled");
    assert!(attempts.require_resolved(ReferenceKind::Voice).is_err());
}

#[test]
fn detached_cleanup_retains_financial_correlation() {
    let mut status = validating_attempt();
    status.configuration_sha256 = Some([3; 32]);
    let operation = PreparationOperation {
        binding: status.binding([3; 32]).unwrap(),
        external_id: "voice-1".into(),
    };
    let mut attempts = PreparationAttempts {
        voice: Some(status),
        ..PreparationAttempts::default()
    };
    attempts.invalidate(ReferenceKind::Voice).unwrap();
    attempts
        .apply_observation(&operation, &PreparationObservation::Cancelled)
        .unwrap();
    assert!(attempts.require_resolved(ReferenceKind::Voice).is_ok());
    let terminal = attempts.find("job-1").unwrap();
    assert_eq!(terminal.state, "cancelled");
    assert!(!terminal.dispatch_unresolved);
    assert_eq!(terminal.external_operation_id.as_deref(), Some("voice-1"));
    let restored: PreparationAttempts =
        serde_json::from_str(&serde_json::to_string(&attempts).unwrap()).unwrap();
    assert_eq!(restored.find("job-1"), Some(terminal));
    assert!(restored.recover().is_ok());
}

#[test]
fn asynchronous_resource_identity_is_durable_and_immutable() {
    let mut status = validating_attempt();
    status.configuration_sha256 = Some([3; 32]);
    let operation = PreparationOperation {
        binding: status.binding([3; 32]).unwrap(),
        external_id: "operation-1".into(),
    };
    let mut attempts = PreparationAttempts {
        voice: Some(status),
        ..PreparationAttempts::default()
    };
    let created = PreparationObservation::Created {
        resource_id: "resource-1".into(),
    };
    attempts.apply_observation(&operation, &created).unwrap();
    let restored: PreparationAttempts =
        serde_json::from_str(&serde_json::to_string(&attempts).unwrap()).unwrap();
    let status = restored.find("job-1").unwrap();
    assert_eq!(status.resource_id.as_deref(), Some("resource-1"));
    assert_eq!(status.external_operation_id.as_deref(), Some("operation-1"));
    assert_eq!(status.state, "validating");
    assert!(
        attempts
            .apply_observation(
                &operation,
                &PreparationObservation::Created {
                    resource_id: "resource-2".into(),
                },
            )
            .is_err()
    );
}

#[test]
fn invalidating_validating_attempt_retains_detached_dispatch() {
    let mut attempts = PreparationAttempts {
        voice: Some(validating_attempt()),
        ..PreparationAttempts::default()
    };
    attempts.invalidate(ReferenceKind::Voice).unwrap();
    assert!(attempts.voice.is_none());
    assert!(attempts.require_resolved(ReferenceKind::Voice).is_err());
    assert!(attempts.require_resolved(ReferenceKind::Appearance).is_ok());
    assert!(attempts.recover().is_ok());
}

#[test]
fn local_portrait_is_only_for_validation_and_can_be_erased_after_settlement() {
    let mut status = validating_attempt();
    status.reference.kind = ReferenceKind::Appearance;
    status.reference.media_type = "image/png".into();
    status.configuration_sha256 = Some([3; 32]);
    status.dispatch_unresolved = true;
    let operation = PreparationOperation {
        binding: status.binding([3; 32]).unwrap(),
        external_id: "h3:job-1".into(),
    };
    let mut attempts = PreparationAttempts {
        appearance: Some(status),
        ..Default::default()
    };
    let resource_id = "b".repeat(64);
    attempts
        .apply_observation(
            &operation,
            &PreparationObservation::Created {
                resource_id: resource_id.clone(),
            },
        )
        .unwrap();
    assert!(!attempts.find("job-1").unwrap().preview_prepared());
    assert!(
        attempts
            .confirm_local_preview(&operation, &"f".repeat(64))
            .is_err()
    );
    let mut foreign = operation.clone();
    foreign.binding.persona_version = PersonaVersion::new(2).unwrap();
    assert!(
        attempts
            .confirm_local_preview(&foreign, &resource_id)
            .is_err()
    );
    attempts
        .confirm_local_preview(&operation, &resource_id)
        .unwrap();
    let mut restored: PreparationAttempts =
        serde_json::from_slice(&serde_json::to_vec(&attempts).unwrap()).unwrap();
    assert!(restored.find("job-1").unwrap().preview_prepared());
    assert!(
        restored
            .require_resolved(ReferenceKind::Appearance)
            .is_err()
    );
    restored.invalidate(ReferenceKind::Appearance).unwrap();
    assert!(restored.require_resolved(ReferenceKind::Appearance).is_ok());
    assert_eq!(restored.find("job-1").unwrap().state, "cancelled");
    attempts.cancel(ReferenceKind::Appearance, "job-1").unwrap();
    assert!(!attempts.find("job-1").unwrap().dispatch_unresolved);
}

#[test]
fn cancelled_portrait_cannot_be_confirmed_by_late_created_observation() {
    let mut status = validating_attempt();
    status.reference.kind = ReferenceKind::Appearance;
    status.reference.media_type = "image/png".into();
    status.configuration_sha256 = Some([3; 32]);
    status.dispatch_unresolved = true;
    let operation = PreparationOperation {
        binding: status.binding([3; 32]).unwrap(),
        external_id: "h3:job-1".into(),
    };
    let mut attempts = PreparationAttempts {
        appearance: Some(status),
        ..Default::default()
    };
    let resource_id = "b".repeat(64);
    attempts.cancel(ReferenceKind::Appearance, "job-1").unwrap();
    attempts
        .apply_observation(
            &operation,
            &PreparationObservation::Created {
                resource_id: resource_id.clone(),
            },
        )
        .unwrap();
    assert!(
        attempts
            .confirm_local_preview(&operation, &resource_id)
            .is_err()
    );
    let current = attempts.find("job-1").unwrap();
    assert_eq!(current.state, "cancelled");
    assert!(current.dispatch_unresolved);
    assert!(!current.preview_prepared());
    attempts
        .apply_observation(&operation, &PreparationObservation::Cancelled)
        .unwrap();
    assert!(attempts.require_resolved(ReferenceKind::Appearance).is_ok());
}

#[test]
fn local_voice_route_validation_does_not_grant_public_readiness() {
    let mut status = validating_attempt();
    status.configuration_sha256 = Some([3; 32]);
    status.dispatch_unresolved = true;
    let operation = PreparationOperation {
        binding: status.binding([3; 32]).unwrap(),
        external_id: "local-voice:job-1".into(),
    };
    let digest = status.reference.sha256.clone();
    let mut attempts = PreparationAttempts {
        voice: Some(status),
        ..Default::default()
    };
    attempts
        .apply_observation(
            &operation,
            &PreparationObservation::Created {
                resource_id: digest.clone(),
            },
        )
        .unwrap();
    assert!(!attempts.find("job-1").unwrap().local_voice_prepared());
    attempts.confirm_local_preview(&operation, &digest).unwrap();
    assert!(attempts.find("job-1").unwrap().local_voice_prepared());
    assert!(attempts.require_resolved(ReferenceKind::Voice).is_err());
    attempts.invalidate(ReferenceKind::Voice).unwrap();
    assert!(attempts.require_resolved(ReferenceKind::Voice).is_ok());
    assert_eq!(attempts.find("job-1").unwrap().state, "cancelled");
}

#[test]
fn musetalk_candidate_retains_external_cleanup_fence() {
    let mut status = validating_attempt();
    status.reference.kind = ReferenceKind::Appearance;
    status.reference.media_type = "image/png".into();
    status.configuration_sha256 = Some([3; 32]);
    status.dispatch_unresolved = true;
    let operation = PreparationOperation {
        binding: status.binding([3; 32]).unwrap(),
        external_id: "musetalk:job-1".into(),
    };
    let mut attempts = PreparationAttempts {
        appearance: Some(status),
        ..Default::default()
    };
    let resource_id = "b".repeat(64);
    attempts
        .apply_observation(&operation, &PreparationObservation::Created { resource_id })
        .unwrap();
    assert!(attempts.find("job-1").unwrap().musetalk_candidate());
    assert!(
        attempts
            .require_resolved(ReferenceKind::Appearance)
            .is_err()
    );
    attempts.invalidate(ReferenceKind::Appearance).unwrap();
    let cancelled = attempts.find("job-1").unwrap();
    assert!(!cancelled.musetalk_candidate());
    assert!(cancelled.dispatch_unresolved);
    attempts
        .apply_observation(&operation, &PreparationObservation::Cancelled)
        .unwrap();
    assert!(attempts.require_resolved(ReferenceKind::Appearance).is_ok());
}

#[test]
fn external_voice_creation_preserves_cleanup_fence() {
    let mut status = validating_attempt();
    status.configuration_sha256 = Some([3; 32]);
    status.dispatch_unresolved = true;
    let operation = PreparationOperation {
        binding: status.binding([3; 32]).unwrap(),
        external_id: "VoiceResource1".into(),
    };
    let mut attempts = PreparationAttempts {
        voice: Some(status),
        ..Default::default()
    };
    attempts
        .apply_observation(
            &operation,
            &PreparationObservation::Created {
                resource_id: operation.external_id.clone(),
            },
        )
        .unwrap();
    assert!(attempts.find("job-1").unwrap().external_voice_candidate());
    attempts.invalidate(ReferenceKind::Voice).unwrap();
    let cancelled = attempts.find("job-1").unwrap();
    assert!(!cancelled.external_voice_candidate());
    assert!(cancelled.dispatch_unresolved);
    attempts
        .apply_observation(&operation, &PreparationObservation::Cancelled)
        .unwrap();
    assert!(attempts.require_resolved(ReferenceKind::Voice).is_ok());
}

#[test]
fn flashhead_candidate_retains_external_cleanup_fence() {
    let mut status = validating_attempt();
    status.reference.kind = ReferenceKind::Appearance;
    status.reference.media_type = "image/png".into();
    status.configuration_sha256 = Some([3; 32]);
    status.dispatch_unresolved = true;
    let operation = PreparationOperation {
        binding: status.binding([3; 32]).unwrap(),
        external_id: "flashhead:job-1".into(),
    };
    let mut attempts = PreparationAttempts {
        appearance: Some(status),
        ..Default::default()
    };
    let resource_id = "b".repeat(64);
    attempts
        .apply_observation(&operation, &PreparationObservation::Created { resource_id })
        .unwrap();
    assert!(attempts.find("job-1").unwrap().musetalk_candidate());
    assert!(
        attempts
            .require_resolved(ReferenceKind::Appearance)
            .is_err()
    );
    attempts.invalidate(ReferenceKind::Appearance).unwrap();
    let cancelled = attempts.find("job-1").unwrap();
    assert!(!cancelled.musetalk_candidate());
    assert!(cancelled.dispatch_unresolved);
    attempts
        .apply_observation(&operation, &PreparationObservation::Cancelled)
        .unwrap();
    assert!(attempts.require_resolved(ReferenceKind::Appearance).is_ok());
}

