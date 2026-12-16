use super::*;

fn persona_identity() -> PersonaIdentity {
    PersonaIdentity::new(
        PersonaId::new("persona-context-test").unwrap(),
        PersonaVersion::new(1).unwrap(),
        PersonaMode::DigitalTwin,
    )
}

fn reviewed_profile() -> PersonaProfile {
    let mut profile = PersonaProfile::new(
        persona_identity(),
        ConstitutionBoundary::strict_digital_twin(),
    );
    let id = ClaimId::new("opinion-working-style").unwrap();
    profile
        .add_captured_claim(
            OwnerClaimRecord::capture(
                id.clone(),
                OwnerClaim {
                    statement: "Люблю быстрые итерации".into(),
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
fn durable_snapshot_round_trips_exact_revision_history() {
    let mut context = ReviewedOwnerContext::new(reviewed_profile()).unwrap();
    let id = ClaimId::new("opinion-working-style").unwrap();
    context
        .correct_claim_with_persistence(
            &id,
            "Предпочитаю короткие циклы проверки",
            ClaimKind::Preference,
            |_| Ok(()),
        )
        .unwrap();

    let durable = context.durable_snapshot();
    assert!(durable.claims[0].history_complete);
    assert_eq!(durable.claims[0].revisions.len(), 3);
    assert_eq!(
        durable.claims[0].revisions[0].statement,
        "Люблю быстрые итерации"
    );
    assert_eq!(durable.claims[0].revisions[0].verification, "unverified");
    assert_eq!(
        durable.claims[0].revisions[1].statement,
        "Люблю быстрые итерации"
    );
    assert_eq!(
        durable.claims[0].revisions[1].verification,
        "owner_verified"
    );
    assert_eq!(
        durable.claims[0].revisions[2].statement,
        "Предпочитаю короткие циклы проверки"
    );
    assert_eq!(durable.claims[0].revisions[2].kind, "preference");

    let restored = ReviewedOwnerContext::from_durable_snapshot(&durable).unwrap();
    assert_eq!(restored.durable_snapshot(), durable);
    assert_eq!(restored.snapshot(), context.snapshot());
}

#[test]
fn legacy_partial_history_stays_partial_after_new_correction() {
    let durable = DurableReviewedOwnerContextSnapshot {
        persona_id: "legacy-owner".into(),
        persona_version: 7,
        claims: vec![DurableReviewedOwnerClaimSnapshot {
            claim_id: "legacy-opinion".into(),
            history_complete: false,
            revisions: vec![DurableOwnerClaimRevisionSnapshot {
                revision: 7,
                statement: "Известное legacy-значение".into(),
                kind: "opinion".into(),
                source: "owner".into(),
                verification: "owner_verified".into(),
                derivation: "direct".into(),
            }],
        }],
    };
    let mut context = ReviewedOwnerContext::from_durable_snapshot(&durable).unwrap();
    let id = ClaimId::new("legacy-opinion").unwrap();
    context
        .correct_claim_with_persistence(
            &id,
            "Новое точное значение",
            ClaimKind::Preference,
            |_| Ok(()),
        )
        .unwrap();

    let after = context.durable_snapshot();
    assert!(!after.claims[0].history_complete);
    assert_eq!(after.claims[0].revisions.len(), 2);
    assert_eq!(after.claims[0].revisions[0].revision, 7);
    assert_eq!(after.claims[0].revisions[1].revision, 8);
    assert_eq!(
        after.claims[0].revisions[0].statement,
        "Известное legacy-значение"
    );
    assert_eq!(
        after.claims[0].revisions[1].statement,
        "Новое точное значение"
    );
}
#[test]
fn failed_persistence_restores_exact_reviewed_context() {
    let mut context = ReviewedOwnerContext::new(reviewed_profile()).unwrap();
    let id = ClaimId::new("opinion-working-style").unwrap();
    let before = context.snapshot();

    let result = context.correct_claim_with_persistence(
        &id,
        "Не должен сохраниться",
        ClaimKind::Opinion,
        |_| Err("simulated persistence failure".into()),
    );

    assert_eq!(result, Err(OwnerContextError::PersistenceFailed));
    assert_eq!(context.snapshot(), before);
}

#[test]
fn unreviewed_profile_is_rejected() {
    let profile = PersonaProfile::new(
        persona_identity(),
        ConstitutionBoundary::strict_digital_twin(),
    );
    assert_eq!(
        ReviewedOwnerContext::new(profile).unwrap_err(),
        OwnerContextError::ProfileNotReviewed
    );
}

#[test]
fn instructions_contain_only_current_reviewed_revision_and_kind() {
    let mut context = ReviewedOwnerContext::new(reviewed_profile()).unwrap();
    let id = ClaimId::new("opinion-working-style").unwrap();
    context
        .correct_claim_with_persistence(
            &id,
            "Предпочитаю короткие циклы проверки",
            ClaimKind::Opinion,
            |_| Ok(()),
        )
        .unwrap();

    let instructions = context.conversation_instructions();
    assert!(instructions.contains("[verified_owner_opinion] Предпочитаю короткие циклы проверки"));
    assert!(instructions.contains("answer directly in the first person"));
    assert!(instructions.contains("Do not mention 'verified material'"));
    assert!(!instructions.contains("Люблю быстрые итерации"));
    assert!(!instructions.contains("Какой стиль работы тебе близок?"));
    assert_eq!(context.identity().version().get(), 3);

    let snapshot = context.snapshot();
    assert_eq!(snapshot.persona_version, 3);
    assert_eq!(snapshot.claims.len(), 1);
    assert_eq!(snapshot.claims[0].claim_id, "opinion-working-style");
    assert_eq!(snapshot.claims[0].kind, "opinion");
    assert_eq!(snapshot.claims[0].revision, 3);
    assert_eq!(
        snapshot.claims[0].statement,
        "Предпочитаю короткие циклы проверки"
    );
    assert!(
        !snapshot.claims[0]
            .statement
            .contains("Люблю быстрые итерации")
    );
}

#[test]
fn visibility_mutations_restore_exact_state_on_failure_and_survive_reload() {
    let mut context = ReviewedOwnerContext::new(reviewed_profile()).unwrap();
    let id = ClaimId::new("owner-material-visibility").unwrap();
    let material = "Private visibility regression marker";
    context
        .add_claim_with_persistence(id.clone(), material.into(), ClaimKind::Factual, |_| {
            Ok(())
        })
        .unwrap();
    let before = context.durable_snapshot();
    for delete in [false, true] {
        assert_eq!(
            context.change_claim_visibility(&id, delete, |_| Err("disk failure".into())),
            Err(OwnerContextError::PersistenceFailed)
        );
        assert_eq!(context.durable_snapshot(), before);
    }
    context
        .change_claim_visibility(&id, false, |_| Ok(()))
        .unwrap();
    let hidden = context.durable_snapshot();
    assert_eq!(hidden.persona_version, before.persona_version + 1);
    let mut restored = ReviewedOwnerContext::from_durable_snapshot(&hidden).unwrap();
    assert_eq!(restored.durable_snapshot(), hidden);
    assert!(!restored.conversation_instructions().contains(material));
    assert!(
        restored
            .snapshot()
            .claims
            .iter()
            .any(|claim| claim.claim_id == id.as_str() && claim.kind == "hidden:factual")
    );
    restored
        .change_claim_visibility(&id, true, |_| Ok(()))
        .unwrap();
    let deleted = restored.durable_snapshot();
    assert_eq!(deleted.persona_version, hidden.persona_version + 1);
    assert!(
        !deleted
            .claims
            .iter()
            .any(|claim| claim.claim_id == id.as_str())
    );
    let reloaded = ReviewedOwnerContext::from_durable_snapshot(&deleted).unwrap();
    assert_eq!(reloaded.durable_snapshot(), deleted);
    assert!(!reloaded.conversation_instructions().contains(material));
}
