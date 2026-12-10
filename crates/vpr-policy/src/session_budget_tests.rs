use super::*;
#[test]
fn undispatched_cancellation_retains_identity_without_claiming_a_receipt() {
    let mut budget = SessionBudget::new(100);
    budget.reserve("cancelled", 70).unwrap();
    budget.cancel_before_dispatch("cancelled").unwrap();
    budget.cancel_before_dispatch("cancelled").unwrap();
    let raw = serde_json::to_string(&budget).unwrap();
    let mut restored: SessionBudget = serde_json::from_str(&raw).unwrap();
    assert_eq!(restored.usage(), Ok((0, 0)));
    assert_eq!(restored.remaining(), Ok(100));
    assert_eq!(restored.pending_counts(), Ok((0, 0, 0)));
    assert!(restored.reserve("cancelled", 70).is_err());
    assert!(restored.require_continuable("cancelled").is_err());
    assert!(restored.settle("cancelled", 0).is_err());
}

#[test]
fn avatar_receipt_waits_for_durable_stop() {
    let currency = crate::tariffs::Currency::USD;
    let mut budget = SessionBudget::new_denominated(100, currency);
    budget.reserve("video", 80).unwrap();
    budget
        .bind_context(
            "video",
            ReservationContext {
                operation_kind: "avatar".into(),
                provider: "rt1-operation-worker".into(),
                model: "durable-aiortc-pcm".into(),
                representation: None,
                persona_id: "persona".into(),
                persona_version: 1,
                currency,
                contract_evidence_ref: "verified-contract".into(),
            },
        )
        .unwrap();
    assert_eq!(budget.settlement_ready("video"), Ok(false));
    assert_eq!(budget.pending_counts(), Ok((0, 1, 0)));
    assert_eq!(
        budget.settle("video", 20),
        Err(BudgetDenial::ConflictingReceipt)
    );
    assert_eq!(budget.usage(), Ok((0, 80)));
    assert_eq!(budget.require_continuable("video"), Ok(()));
    budget.bind_avatar_session("video", "sender-a").unwrap();
    assert_eq!(
        budget.bind_avatar_session("video", "sender-b"),
        Err(BudgetDenial::ConflictingReceipt)
    );
    budget.confirm_avatar_stop("video").unwrap();
    let raw = serde_json::to_string(&budget).unwrap();
    let mut restored: SessionBudget = serde_json::from_str(&raw).unwrap();
    assert_eq!(restored.settlement_ready("video"), Ok(true));
    assert_eq!(restored.avatar_session_id("video"), Ok(Some("sender-a")));
    assert_eq!(restored.pending_counts(), Ok((0, 0, 1)));
    assert_eq!(restored.require_outstanding("video"), Ok(()));
    assert_eq!(
        restored.settle("video", 20),
        Err(BudgetDenial::ConflictingReceipt)
    );
    assert_eq!(
        restored.require_continuable("video"),
        Err(BudgetDenial::InvalidOperation)
    );
    assert_eq!(
        restored.settle_with_receipt("video", 81, Some("video-receipt")),
        Err(BudgetDenial::AboveReservation)
    );
    restored
        .settle_with_receipt("video", 20, Some("video-receipt"))
        .unwrap();
    restored
        .settle_with_receipt("video", 20, Some("video-receipt"))
        .unwrap();
    assert_eq!(restored.usage(), Ok((20, 0)));
    assert_eq!(restored.pending_counts(), Ok((0, 0, 0)));
    assert_eq!(restored.remaining(), Ok(80));
}

#[test]
fn unknown_outcomes_retain_funds_and_retries_never_dispatch_twice() {
    let mut budget = SessionBudget::new(100);
    assert_eq!(budget.reserve("a", 70), Ok(()));
    assert_eq!(
        budget.reserve("a", 70),
        Err(BudgetDenial::DuplicateOperation)
    );
    assert_eq!(budget.reserve("b", 31), Err(BudgetDenial::Exhausted));
    let raw = serde_json::to_string(&budget).unwrap();
    let mut budget: SessionBudget = serde_json::from_str(&raw).unwrap();
    assert_eq!(budget.remaining(), Ok(30));
    assert_eq!(budget.usage(), Ok((0, 70)));
    assert_eq!(budget.settle("a", 71), Err(BudgetDenial::AboveReservation));
    assert_eq!(budget.require_outstanding("a"), Ok(()));
    assert_eq!(budget.settle("a", 20), Ok(()));
    assert_eq!(
        budget.require_outstanding("a"),
        Err(BudgetDenial::ConflictingReceipt)
    );
    assert_eq!(budget.settle("a", 20), Ok(()));
    assert_eq!(
        budget.settle("a", 21),
        Err(BudgetDenial::ConflictingReceipt)
    );
    assert_eq!(budget.reserve("b", 80), Ok(()));
    assert_eq!(budget.remaining(), Ok(0));
    assert_eq!(budget.usage(), Ok((20, 80)));
}

#[test]
fn receipt_replay_is_denied_after_restart() {
    let currency = crate::tariffs::Currency::USD;
    let mut budget = SessionBudget::new_denominated(100, currency);
    for operation in ["first", "second"] {
        budget.reserve(operation, 40).unwrap();
        budget
            .bind_context(
                operation,
                ReservationContext {
                    operation_kind: "stt".into(),
                    provider: "deepgram".into(),
                    model: "test-model".into(),
                    representation: None,
                    persona_id: "persona".into(),
                    persona_version: 1,
                    currency,
                    contract_evidence_ref: "test-contract".into(),
                },
            )
            .unwrap();
    }
    budget
        .settle_with_receipt("first", 20, Some("receipt-1"))
        .unwrap();
    let raw = serde_json::to_string(&budget).unwrap();
    let mut restored: SessionBudget = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        restored.settle("second", 20),
        Err(BudgetDenial::ConflictingReceipt)
    );
    restored
        .settle_with_receipt("first", 20, Some("receipt-1"))
        .unwrap();
    assert_eq!(
        restored.settle_with_receipt("second", 20, Some("receipt-1")),
        Err(BudgetDenial::ConflictingReceipt)
    );
    assert_eq!(
        restored.settle_with_receipt("first", 20, Some("receipt-2")),
        Err(BudgetDenial::ConflictingReceipt)
    );
    assert_eq!(restored.usage(), Ok((20, 40)));
}
