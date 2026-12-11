use super::*;
use crate::{
    ClaimId, ClaimKind, ConstitutionBoundary, DerivationKind, OwnerClaim, OwnerClaimRecord,
    PersonaIdentity, PersonaMode, SourceKind, VerificationState,
};

fn reviewed_profile() -> PersonaProfile {
    let mut profile = PersonaProfile::new(
        PersonaIdentity::new(
            PersonaId::new("persona-1").unwrap(),
            PersonaVersion::new(1).unwrap(),
            PersonaMode::DigitalTwin,
        ),
        ConstitutionBoundary::strict_digital_twin(),
    );
    let id = ClaimId::new("owner-opinion").unwrap();
    profile
        .add_captured_claim(
            OwnerClaimRecord::capture(
                id.clone(),
                OwnerClaim {
                    statement: "Прямой ответ владельца".into(),
                    kind: ClaimKind::Opinion,
                    source: SourceKind::Owner,
                    verification: VerificationState::Unverified,
                    derivation: DerivationKind::Direct,
                },
            )
            .unwrap(),
        )
        .unwrap();
    profile.mark_capture_complete().unwrap();
    profile.approve_claim(&id).unwrap();
    profile.approve_initial_review().unwrap();
    profile
}

#[test]
fn durable_attempt_restore_preserves_identity_and_terminal_fence() {
    for state in [
        PreparationJobState::Queued,
        PreparationJobState::Preparing,
        PreparationJobState::Validating,
        PreparationJobState::Ready,
        PreparationJobState::Failed,
        PreparationJobState::Cancelled,
    ] {
        let mut job = PreparationJob::restore(
            PreparationJobId::new("durable-job").unwrap(),
            PersonaId::new("persona").unwrap(),
            PersonaVersion::new(4).unwrap(),
            Modality::Voice,
            state,
        )
        .unwrap();
        assert_eq!(job.state(), state);
        assert_eq!(job.id().as_str(), "durable-job");
        assert_eq!(job.persona_id().as_str(), "persona");
        assert_eq!(job.persona_version().get(), 4);
        if matches!(
            state,
            PreparationJobState::Ready
                | PreparationJobState::Failed
                | PreparationJobState::Cancelled
        ) {
            assert!(job.begin().is_err());
            assert!(job.cancel().is_err());
        }
    }
    assert!(
        PreparationJob::restore(
            PreparationJobId::new("text-job").unwrap(),
            PersonaId::new("persona").unwrap(),
            PersonaVersion::new(4).unwrap(),
            Modality::Text,
            PreparationJobState::Queued,
        )
        .is_err()
    );
}

#[test]
fn reviewed_persona_is_text_ready_without_voice_or_video() {
    let profile = reviewed_profile();
    let readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    assert!(readiness.is_test_ready_for(&profile));
    assert_eq!(readiness.modality(Modality::Text), ModalityReadiness::Ready);
    assert_eq!(
        readiness.modality(Modality::Voice),
        ModalityReadiness::NotReady
    );
    assert_eq!(
        readiness.modality(Modality::Video),
        ModalityReadiness::NotReady
    );
}

#[test]
fn voice_and_video_fail_independently_without_damaging_text_readiness() {
    let profile = reviewed_profile();
    let mut readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    let mut voice = readiness
        .start_preparation(PreparationJobId::new("voice-1").unwrap(), Modality::Voice)
        .unwrap();
    voice.begin().unwrap();
    readiness.apply_job(&voice).unwrap();
    voice.begin_validation().unwrap();
    voice.mark_ready().unwrap();
    readiness.apply_job(&voice).unwrap();

    let mut video = readiness
        .start_preparation(PreparationJobId::new("video-1").unwrap(), Modality::Video)
        .unwrap();
    video.begin().unwrap();
    video.fail().unwrap();
    readiness.apply_job(&video).unwrap();

    assert_eq!(
        readiness.modality(Modality::Voice),
        ModalityReadiness::Ready
    );
    assert_eq!(
        readiness.modality(Modality::Video),
        ModalityReadiness::Failed
    );
    assert!(readiness.is_test_ready_for(&profile));
}

#[test]
fn persona_correction_invalidates_prior_readiness_evidence() {
    let mut profile = reviewed_profile();
    let readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    let id = ClaimId::new("owner-opinion").unwrap();
    profile
        .correct_claim(&id, "Исправленная позиция", ClaimKind::Opinion)
        .unwrap();
    assert!(!readiness.is_current_for(&profile));
    assert!(!readiness.is_test_ready_for(&profile));
}

#[test]
fn stale_job_cannot_mutate_new_revision_readiness() {
    let mut profile = reviewed_profile();
    let mut old_readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    let mut old_job = old_readiness
        .start_preparation(PreparationJobId::new("voice-old").unwrap(), Modality::Voice)
        .unwrap();
    old_job.begin().unwrap();
    old_job.begin_validation().unwrap();
    old_job.mark_ready().unwrap();

    let id = ClaimId::new("owner-opinion").unwrap();
    profile
        .correct_claim(&id, "Исправленная позиция", ClaimKind::Opinion)
        .unwrap();
    let mut new_readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    assert_eq!(
        new_readiness.apply_job(&old_job),
        Err(ReadinessError::StalePersonaVersion)
    );
    assert_eq!(
        new_readiness.modality(Modality::Voice),
        ModalityReadiness::NotReady
    );
}

#[test]
fn preparation_job_cannot_skip_validation_or_leave_terminal_state() {
    let profile = reviewed_profile();
    let mut readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    let mut job = readiness
        .start_preparation(
            PreparationJobId::new("video-guard").unwrap(),
            Modality::Video,
        )
        .unwrap();
    assert!(job.mark_ready().is_err());
    job.begin().unwrap();
    job.begin_validation().unwrap();
    job.cancel().unwrap();
    assert!(job.mark_ready().is_err());
}
#[test]
fn concurrent_job_for_same_modality_is_rejected() {
    let profile = reviewed_profile();
    let mut readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    let _first = readiness
        .start_preparation(PreparationJobId::new("voice-a").unwrap(), Modality::Voice)
        .unwrap();
    assert_eq!(
        readiness.start_preparation(PreparationJobId::new("voice-b").unwrap(), Modality::Voice),
        Err(ReadinessError::PreparationAlreadyActive)
    );
}

#[test]
fn terminal_evidence_from_superseded_job_cannot_overwrite_retry() {
    let profile = reviewed_profile();
    let mut readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    let mut old = readiness
        .start_preparation(
            PreparationJobId::new("voice-old-2").unwrap(),
            Modality::Voice,
        )
        .unwrap();
    old.begin().unwrap();
    old.fail().unwrap();
    readiness.apply_job(&old).unwrap();
    let mut retry = readiness
        .start_preparation(
            PreparationJobId::new("voice-retry").unwrap(),
            Modality::Voice,
        )
        .unwrap();
    retry.begin().unwrap();
    assert_eq!(
        readiness.apply_job(&old),
        Err(ReadinessError::StalePreparationJob)
    );
    readiness.apply_job(&retry).unwrap();
    assert_eq!(
        readiness.modality(Modality::Voice),
        ModalityReadiness::Preparing
    );
}

#[test]
fn text_cannot_enter_provider_preparation_plane() {
    let profile = reviewed_profile();
    let mut readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    assert_eq!(
        readiness.start_preparation(PreparationJobId::new("text-job").unwrap(), Modality::Text),
        Err(ReadinessError::TextPreparationNotRequired)
    );
}

#[test]
fn restored_projection_rejects_duplicate_and_foreign_attempts() {
    let profile = reviewed_profile();
    let mut readiness = PersonaReadiness::from_reviewed_profile(&profile).unwrap();
    let mut job = readiness
        .start_preparation(
            PreparationJobId::new("voice-attempt").unwrap(),
            Modality::Voice,
        )
        .unwrap();
    job.begin().unwrap();
    let projection = PersonaReadiness::from_reviewed_jobs(&profile, &[job.clone()]).unwrap();
    assert_eq!(
        projection.modality(Modality::Voice),
        ModalityReadiness::Preparing
    );
    assert_eq!(
        projection.modality(Modality::Video),
        ModalityReadiness::NotReady
    );
    assert!(PersonaReadiness::from_reviewed_jobs(&profile, &[job.clone(), job]).is_err());
    let foreign = PreparationJob::restore(
        PreparationJobId::new("foreign").unwrap(),
        PersonaId::new("foreign-persona").unwrap(),
        PersonaVersion::new(1).unwrap(),
        Modality::Voice,
        PreparationJobState::Queued,
    )
    .unwrap();
    assert!(PersonaReadiness::from_reviewed_jobs(&profile, &[foreign]).is_err());
}
