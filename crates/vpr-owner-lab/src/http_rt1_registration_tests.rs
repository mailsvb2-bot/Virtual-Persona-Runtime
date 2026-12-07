use super::{
    RegistrationFailure, delivery_denied_after_revoke, finalize_registered_stop, register_visitor,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn revoked_registration_retains_retry_handle_until_remote_receipt() {
    let sessions = Mutex::new(HashMap::new());
    let conversation = Arc::new(7_u8);
    assert_eq!(
        register_visitor(&sessions, "revoked", &conversation, |_| false),
        Err(RegistrationFailure::Revoked)
    );
    assert!(Arc::ptr_eq(
        sessions.lock().get("revoked").unwrap(),
        &conversation
    ));
    assert!(
        finalize_registered_stop(
            &sessions,
            "revoked",
            &conversation,
            Err("RT1_REMOTE_MEDIA_STOP_UNCONFIRMED".into()),
            true,
        )
        .is_err()
    );
    assert!(sessions.lock().contains_key("revoked"));
    assert_eq!(
        finalize_registered_stop(&sessions, "revoked", &conversation, Ok(()), false),
        Err("RT1_REMOTE_VIDEO_STOP_UNCONFIRMED".into())
    );
    assert!(sessions.lock().contains_key("revoked"));
    finalize_registered_stop(&sessions, "revoked", &conversation, Ok(()), true).unwrap();
    assert!(sessions.lock().is_empty());
}

#[test]
fn revoke_after_successful_registration_preserves_retryable_stop() {
    let sessions = Mutex::new(HashMap::new());
    let conversation = Arc::new(17_u8);
    assert_eq!(
        register_visitor(&sessions, "late-revoke", &conversation, |_| true),
        Ok(())
    );
    // A pause can win after the registration check and before the HTTP
    // response. Unconfirmed remote STOP must retain the only retry handle.
    assert_eq!(
        finalize_registered_stop(
            &sessions,
            "late-revoke",
            &conversation,
            Err("remote sender still active".into()),
            true,
        ),
        Err("remote sender still active".into())
    );
    assert!(Arc::ptr_eq(
        sessions.lock().get("late-revoke").unwrap(),
        &conversation
    ));
    finalize_registered_stop(&sessions, "late-revoke", &conversation, Ok(()), true).unwrap();
    assert!(sessions.lock().is_empty());
}

#[test]
fn late_stop_cannot_remove_replacement_registration() {
    let sessions = Mutex::new(HashMap::new());
    let old = Arc::new(1_u8);
    let replacement = Arc::new(2_u8);
    sessions
        .lock()
        .insert("reused".into(), Arc::clone(&replacement));
    finalize_registered_stop(&sessions, "reused", &old, Ok(()), true).unwrap();
    assert!(Arc::ptr_eq(
        sessions.lock().get("reused").unwrap(),
        &replacement
    ));
}

#[test]
fn stalled_post_registration_authorization_never_holds_http_registry() {
    let sessions = Arc::new(Mutex::new(HashMap::new()));
    let worker_sessions = Arc::clone(&sessions);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        register_visitor(&worker_sessions, "slow", &Arc::new(1_u8), |_| {
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            false
        })
    });
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let lock_available = sessions.try_lock().is_some();
    release_tx.send(()).unwrap();
    assert!(lock_available, "slow provider STOP held all HTTP sessions");
    assert_eq!(worker.join().unwrap(), Err(RegistrationFailure::Revoked));
    // The HTTP registration survives until STOP is independently proven.
    assert!(sessions.lock().contains_key("slow"));
    let conversation = sessions.lock().get("slow").unwrap().clone();
    assert!(finalize_registered_stop(&sessions, "slow", &conversation, Ok(()), true).is_ok());
    assert!(sessions.lock().is_empty());
}

#[test]
fn revoked_candidate_cannot_erase_concurrent_replacement() {
    let sessions = Mutex::new(HashMap::new());
    let candidate = Arc::new(1_u8);
    let replacement = Arc::new(2_u8);
    let result = register_visitor(&sessions, "same", &candidate, |_| {
        sessions
            .lock()
            .insert("same".into(), Arc::clone(&replacement));
        false
    });
    assert_eq!(result, Err(RegistrationFailure::Revoked));
    assert!(Arc::ptr_eq(
        sessions.lock().get("same").unwrap(),
        &replacement
    ));
}

#[test]
fn collision_never_invokes_provider_authorization() {
    let sessions = Mutex::new(HashMap::new());
    let existing = Arc::new(1_u8);
    sessions.lock().insert("same".into(), Arc::clone(&existing));
    let candidate = Arc::new(2_u8);
    let result = register_visitor(&sessions, "same", &candidate, |_| {
        panic!("colliding registration must not invoke provider")
    });
    assert_eq!(result, Err(RegistrationFailure::Collision));
    assert!(Arc::ptr_eq(sessions.lock().get("same").unwrap(), &existing));
}

#[test]
fn rejected_provider_result_cannot_be_tagged_as_authorized_http_delivery() {
    let routed = super::guarded_reply(Err(super::error_response(409, "RT1_VISITOR_TEXT_DENIED")));
    assert!(routed.delivery.is_none());
    assert_eq!(routed.response.status_code().0, 409);
}

#[test]
fn failed_startup_cleanup_retries_pending_stop_until_actual_receipt() {
    use std::net::TcpListener;
    use std::sync::mpsc;
    use vpr_provider_local_open_source::operation_client::RemoteOperationClient;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (pending_tx, pending_rx) = mpsc::channel();
    let (retry_tx, retry_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        for attempt in 0..2 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut buffer = [0_u8; 2048];
            let mut request = Vec::new();
            loop {
                let count = socket.read(&mut buffer).unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..count]);
                if request.windows(4).any(|chunk| chunk == b"\r\n\r\n") {
                    break;
                }
            }
            assert!(request.starts_with(b"DELETE /v1/avatar/operations/lost-offer "));
            if attempt == 0 {
                let body = r#"{"operation_id":"lost-offer","stop_confirmed":false}"#;
                write!(
                    socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                pending_tx.send(()).unwrap();
            } else {
                retry_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                let body = r#"{"operation_id":"lost-offer","generation":1,"session_id":"real-worker-sender","audio_stopped":true,"video_stopped":true}"#;
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        }
    });
    let worker_client =
        RemoteOperationClient::new(&endpoint, "secret", Duration::from_secs(3)).unwrap();
    let remote = Arc::new(
        super::Rt1RemoteMediaRevocation::new(worker_client, "lost-offer".into(), 1).unwrap(),
    );
    let weak = Arc::downgrade(&remote);
    let state = super::Rt1HttpState::default();
    state
        .register_remote("never-delivered-to-browser".into(), Arc::clone(&remote))
        .unwrap();
    drop(remote);
    // Only the HTTP-owned cleanup registry retains this operation after the
    // failed startup discards the visitor conversation and its session ID.
    let retained = weak.upgrade().expect("lost cleanup handle");
    let stopping = Arc::clone(&retained);
    let stop = std::thread::spawn(move || stopping.revoke_confirmed());
    pending_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(!retained.is_stop_confirmed(), "HTTP 202 is not STOP");
    retry_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(
        !retained.is_stop_confirmed(),
        "the registry must retain the operation until both RTP senders are confirmed"
    );
    release_tx.send(()).unwrap();
    stop.join().unwrap().unwrap();
    assert!(retained.is_stop_confirmed());
    drop(retained);
    assert!(
        weak.upgrade().is_some(),
        "confirmed operation lost before registry reconciliation"
    );
    state.reconcile_remote_stops();
    assert!(
        weak.upgrade().is_none(),
        "confirmed STOP retained stale cleanup handle"
    );
    worker.join().unwrap();
}
#[test]
fn registered_remote_revoke_wakes_one_existing_cleanup_reconciler() {
    use std::net::TcpListener;
    use vpr_provider_local_open_source::operation_client::RemoteOperationClient;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let client = RemoteOperationClient::new(&endpoint, "secret", Duration::from_secs(3)).unwrap();
    let remote = Arc::new(
        super::Rt1RemoteMediaRevocation::new(client, "wake-owner-stop".into(), 1).unwrap(),
    );
    let state = super::Rt1HttpState::default();
    state
        .register_remote("retry".into(), Arc::clone(&remote))
        .unwrap();
    let (sequence, _) = &*state.cleanup_notify;
    let before = *sequence.lock();
    remote.request_revoke();
    assert_ne!(
        *sequence.lock(),
        before,
        "revocation did not wake STOP reconciler"
    );
    assert!(remote.is_revoked());
    assert!(!remote.is_stop_confirmed());
    // Network STOP must run only in the already-registered reconciler.
    assert!(
        listener.accept().is_err(),
        "owner revoke performed blocking HTTP"
    );
}

#[test]
fn duplicate_start_id_is_denied_before_provider_create() {
    let state = Arc::new(super::Rt1HttpState::default());
    let first = super::reserve_start(&state, "same-id".into())
        .expect("first START must reserve a retry identity");
    let other = Arc::clone(&state);
    let attempted =
        std::thread::spawn(move || super::reserve_start(&other, "same-id".into()).is_none());
    assert!(
        attempted.join().unwrap(),
        "second START could reuse a pending remote CREATE identity"
    );
    drop(first);
    assert!(
        super::reserve_start(&state, "same-id".into()).is_some(),
        "failure must release the local reservation"
    );
}

#[test]
fn unresolved_remote_stop_target_cannot_be_reused_by_start() {
    use vpr_provider_local_open_source::operation_client::RemoteOperationClient;
    let state = super::Rt1HttpState::default();
    let client =
        RemoteOperationClient::new("http://127.0.0.1:1", "test-secret", Duration::from_secs(1))
            .unwrap();
    let remote =
        Arc::new(super::Rt1RemoteMediaRevocation::new(client, "pending-remote".into(), 1).unwrap());
    state.remote_cleanup.lock().insert("same-id".into(), remote);
    assert!(
        super::reserve_start(&state, "same-id".into()).is_none(),
        "unconfirmed STOP identity must not be overwritten by CREATE"
    );
}

#[test]
fn denied_delivery_without_remote_video_stop_receipt_is_not_ordinary_409() {
    assert_eq!(
        delivery_denied_after_revoke(false, false).status_code().0,
        502
    );
    // A contradictory supplied flag cannot manufacture a remote STOP path.
    assert_eq!(
        delivery_denied_after_revoke(false, true).status_code().0,
        502
    );
}

#[test]
fn denied_delivery_with_pending_dual_track_stop_is_gateway_failure() {
    assert_eq!(
        delivery_denied_after_revoke(true, false).status_code().0,
        502
    );
}

#[test]
fn denied_delivery_with_verified_remote_stop_is_routine_visitor_denial() {
    assert_eq!(
        delivery_denied_after_revoke(true, true).status_code().0,
        409
    );
}

#[test]
fn rt1_publication_cannot_issue_unusable_did_livekit_visitor_token() {
    use super::start::publication_media_transport_ready as ready;
    // D-ID V2 has no authenticated remote video STOP receipt.
    assert_eq!(
        ready(false, false, Some("http://127.0.0.1:9000"), Some("token")),
        Err("RT1_REMOTE_VIDEO_STOP_UNCONFIRMED")
    );
    assert_eq!(
        ready(false, false, None, None),
        Err("RT1_REMOTE_VIDEO_STOP_UNCONFIRMED")
    );
    // Diagnostic aiortc tracks are transport fixtures, not Persona video.
    // They must never authorize a public invitation, with or without worker
    // credentials or a verified-worker selection flag.
    for worker in [false, true] {
        assert_eq!(
            ready(worker, true, Some("http://127.0.0.1:9000"), Some("token")),
            Err("RT1_VIDEO_RENDERER_UNAVAILABLE")
        );
    }
    // Only the verified worker route may issue a public invitation.
    assert_eq!(
        ready(true, false, None, Some("token")),
        Err("RT1_WORKER_NOT_CONFIGURED")
    );
    assert_eq!(
        ready(true, false, Some("  "), Some("token")),
        Err("RT1_WORKER_NOT_CONFIGURED")
    );
    assert_eq!(
        ready(true, false, Some("http://127.0.0.1:9000"), Some("  ")),
        Err("RT1_WORKER_NOT_CONFIGURED")
    );
    assert_eq!(
        ready(true, false, Some("http://127.0.0.1:9000"), Some("token")),
        Ok(())
    );
}

#[test]
fn completed_stop_is_retryable_bounded_and_never_admits_start() {
    let state = super::Rt1HttpState::default();
    assert!(!state.completed_stop("unknown"));
    state.remember_completed_stop("verified");
    state.remember_completed_stop("verified");
    assert!(state.completed_stop("verified"));
    assert_eq!(state.completed_stops.lock().len(), 1);
    assert!(super::reserve_start(&state, "verified".into()).is_none());
    for id in 0..256 {
        state.remember_completed_stop(&format!("closed-{id}"));
    }
    assert_eq!(state.completed_stops.lock().len(), 256);
    assert!(!state.completed_stop("verified"));
    assert!(state.completed_stop("closed-255"));
    assert!(!state.completed_stop("unknown"));
}
