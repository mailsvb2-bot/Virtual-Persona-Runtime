//! Opt-in actual PostgreSQL tests. Set VPR_TEST_POSTGRES_DSN and run migrations 1-4 first.
//! NEVER run against production: tests create and erase data.
use vpr_rt1_text_memory_postgres::{
    TextMemory, advanced::ConsolidationResult, policy::fingerprint,
};
#[test]
#[ignore = "requires dedicated isolated PostgreSQL integration runner"]
fn approved_fact_history_and_durable_queue() {
    let Ok(dsn) = std::env::var("VPR_TEST_POSTGRES_DSN") else {
        return;
    };
    let store = TextMemory::connect(&dsn).expect("PostgreSQL must connect");
    store.check_schema().unwrap();
    let uid = std::process::id().to_string();
    let cred = store
        .enroll_authorized(&format!("test_{uid}"), "persona")
        .unwrap();
    let p = store.authenticate(&cred.token).unwrap();
    store.set_consent(&p, true).unwrap();
    let fact = store
        .remember_reviewed(&p, "approved_first", "occupation", "Работаю врачом", 90)
        .unwrap();
    assert_eq!(fact, ConsolidationResult::Inserted);
    assert_eq!(
        store
            .remember_reviewed(
                &p,
                "approved_second",
                "occupation",
                "Теперь работаю учителем",
                90
            )
            .unwrap(),
        ConsolidationResult::Corrected
    );
    assert!(!store.recall_hybrid(&p, "учителем", 8).unwrap().is_empty());
    let receipt = store
        .enqueue_explicit_fact(&p, "queued_once", "preference", "Люблю чай", 90)
        .unwrap();
    assert!(receipt.durable);
    assert_eq!(store.drain_scope_outbox(&p, 4).unwrap(), 1);
    assert_eq!(store.drain_scope_outbox(&p, 4).unwrap(), 0);
    assert!(!fingerprint("Люблю чай").is_empty());
    store.erase_complete(&p, 30).unwrap();
    assert!(store.recall(&p, "", 8).is_err());
    store.revoke_credential(&cred.token).unwrap();
}

fn summary_namespace() -> String {
    format!(
        "summary_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

#[test]
#[ignore = "requires disposable TLS PostgreSQL with exact migrations"]
fn summary_drafts_are_bound_to_the_authenticated_memory_scope() {
    use vpr_rt1_text_memory_postgres::MemoryError;
    let dsn = std::env::var("VPR_TEST_POSTGRES_DSN").expect("isolated PostgreSQL DSN");
    let store = TextMemory::connect(&dsn).unwrap();
    let namespace = summary_namespace();
    let a = store.enroll_authorized(&namespace, "persona").unwrap();
    let b = store.enroll_authorized(&namespace, "persona").unwrap();
    let pa = store.authenticate(&a.token).unwrap();
    let pb = store.authenticate(&b.token).unwrap();
    store.set_consent(&pa, true).unwrap();
    store.set_consent(&pb, true).unwrap();
    store
        .remember_reviewed(&pa, "note_a", "preference", "Synthetic tea", 30)
        .unwrap();
    store
        .remember_reviewed(&pb, "note_b", "preference", "Synthetic coffee", 30)
        .unwrap();
    let (a_text, a_digest) = store.draft_fact_summary(&pa).unwrap();
    let (_, b_digest) = store.draft_fact_summary(&pb).unwrap();
    assert_ne!(a_digest, b_digest);
    assert_eq!(
        store.save_approved_summary(&pb, "summary", &a_text, &a_digest),
        Err(MemoryError::Conflict)
    );
    assert!(store.list_summaries(&pb).unwrap().is_empty());
    let (text, digest) = store.draft_fact_summary(&pb).unwrap();
    store
        .save_approved_summary(&pb, "summary", &text, &digest)
        .unwrap();
    assert_eq!(
        store.list_summaries(&pb).unwrap(),
        vec![("summary".to_owned(), text)]
    );
    assert!(store.list_summaries(&pa).unwrap().is_empty());
    store.revoke_credential(&a.token).unwrap();
    store.revoke_credential(&b.token).unwrap();
}

#[test]
#[ignore = "requires disposable TLS PostgreSQL with exact migrations"]
fn summary_approval_rechecks_current_source_inside_the_existing_owner() {
    use vpr_rt1_text_memory_postgres::MemoryError;
    let dsn = std::env::var("VPR_TEST_POSTGRES_DSN").expect("isolated PostgreSQL DSN");
    let store = TextMemory::connect(&dsn).unwrap();
    let credential = store
        .enroll_authorized(&summary_namespace(), "persona")
        .unwrap();
    let p = store.authenticate(&credential.token).unwrap();
    store.set_consent(&p, true).unwrap();
    store
        .remember_reviewed(&p, "note_first", "preference", "Synthetic first", 30)
        .unwrap();
    let (text, stale) = store.draft_fact_summary(&p).unwrap();
    store
        .remember_reviewed(&p, "note_second", "preference", "Synthetic second", 30)
        .unwrap();
    assert_eq!(
        store.save_approved_summary(&p, "summary", &text, &stale),
        Err(MemoryError::Conflict)
    );
    assert!(store.list_summaries(&p).unwrap().is_empty());
    let (text, current) = store.draft_fact_summary(&p).unwrap();
    let replacement = store.rotate_credential(&credential.token).unwrap();
    let p_new = store.authenticate(&replacement).unwrap();
    assert_eq!(
        store.save_approved_summary(&p_new, "summary", &text, &current),
        Err(MemoryError::Conflict)
    );
    assert!(store.list_summaries(&p_new).unwrap().is_empty());
    let (text, current) = store.draft_fact_summary(&p_new).unwrap();
    store
        .forget(&p_new, "forget_preference", "preference")
        .unwrap();
    store
        .remember_reviewed(
            &p_new,
            "note_recreated",
            "preference",
            "Synthetic re-created",
            30,
        )
        .unwrap();
    assert_eq!(
        store.save_approved_summary(&p_new, "summary", &text, &current),
        Err(MemoryError::Conflict)
    );
    let (text, current) = store.draft_fact_summary(&p_new).unwrap();
    store.set_consent(&p_new, false).unwrap();
    store.set_consent(&p_new, true).unwrap();
    store
        .remember_reviewed(
            &p_new,
            "note_after_consent",
            "preference",
            "Synthetic re-created",
            30,
        )
        .unwrap();
    assert_eq!(
        store.save_approved_summary(&p_new, "summary", &text, &current),
        Err(MemoryError::Conflict)
    );
    assert_eq!(
        store.save_approved_summary(&p_new, "summary", &text, &"f".repeat(64)),
        Err(MemoryError::Conflict)
    );
    let (text, current) = store.draft_fact_summary(&p_new).unwrap();
    store
        .save_approved_summary(&p_new, "summary", &text, &current)
        .unwrap();
    assert_eq!(
        store.list_summaries(&p_new).unwrap(),
        vec![("summary".to_owned(), text)]
    );
    store.revoke_credential(&replacement).unwrap();
}
