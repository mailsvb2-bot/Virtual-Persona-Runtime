use super::echo_pcm::RevocableEchoPcmStream;
use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use vpr_integration::{ProviderErrorKind, RealtimeAvatarCapability};

struct Probe(AtomicBool);

impl CancellationProbe for Probe {
    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let mut total = None;
    loop {
        let read = stream.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);
        if total.is_none()
            && let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
        {
            let headers = String::from_utf8_lossy(&request[..header_end]);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            total = Some(header_end + 4 + content_length);
        }
        if total.is_some_and(|expected| request.len() >= expected) {
            break;
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

fn serve(responses: Vec<(&'static str, String)>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for (status, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = tx.send(read_request(&mut stream));
            let headers = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
        }
    });
    (format!("http://{address}"), rx)
}

fn adapter(endpoint: String) -> DidAgentStreamsAvatar {
    DidAgentStreamsAvatar::new(DidAgentStreamsConfig::new(
        endpoint,
        "secret-key",
        "agent-7",
    ))
    .unwrap()
}

fn fluent_adapter(endpoint: String) -> DidAgentStreamsAvatar {
    DidAgentStreamsAvatar::new(
        DidAgentStreamsConfig::new(endpoint, "secret-key", "agent-7").with_fluent(true),
    )
    .unwrap()
}

fn legacy_agent_body() -> String {
    r#"{"presenter":{"type":"clip"}}"#.to_owned()
}

fn expressive_agent_body() -> String {
    r#"{"presenter":{"type":"expressive"}}"#.to_owned()
}

#[test]
fn presenter_probe_is_read_only_and_uses_authorization() {
    let (endpoint, captured) = serve(vec![("200 OK", expressive_agent_body())]);
    let provider = adapter(endpoint);

    assert_eq!(provider.probe_presenter_type().unwrap(), "expressive");
    let request = captured.recv().unwrap();
    assert!(request.starts_with("GET /agents/agent-7 "));
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: basic secret-key")
    );
}

#[test]
fn presenter_probe_reports_provider_policy_denial_without_creating_session() {
    let (endpoint, captured) = serve(vec![("401 Unauthorized", "{}".to_owned())]);
    let provider = adapter(endpoint);

    let error = provider.probe_presenter_type().unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
    assert!(captured.recv().unwrap().starts_with("GET /agents/agent-7 "));
}

fn session() -> RealtimeAvatarSession {
    RealtimeAvatarSession {
        provider_resource_id: "stream-1".to_owned(),
        provider_session_id: "session-1".to_owned(),
        transport: RealtimeAvatarTransport::WebRtc {
            offer: WebRtcSessionDescription {
                kind: "offer".to_owned(),
                sdp: "offer-sdp".to_owned(),
            },
            ice_servers: Vec::new(),
        },
    }
}

fn assert_client_interrupt_contract(
    provider: &DidAgentStreamsAvatar,
    live: &RealtimeAvatarSession,
    probe: &Probe,
) {
    let control = provider.client_control(live).unwrap();
    assert_eq!(
        control.event_route,
        Some(RealtimeAvatarClientRoute::WebRtcDataChannel {
            label: "JanusDataChannel".to_owned(),
        })
    );
    assert!(control.interrupt);
    assert!(control.interrupt_requires_playback_id);
    assert!(!control.text_input);

    let event = provider
        .parse_client_event(live, r#"stream/started:{"metadata":{"videoId":"video-7"}}"#)
        .unwrap();
    assert_eq!(
        event,
        Some(RealtimeAvatarClientEvent::PlaybackStarted {
            playback_id: "video-7".to_owned(),
        })
    );
    assert_eq!(
        provider.parse_client_event(live, "stream/done:{}").unwrap(),
        Some(RealtimeAvatarClientEvent::PlaybackDone)
    );
    assert_eq!(
        provider
            .parse_client_event(live, r#"chat/partial:{"value":"ignored"}"#)
            .unwrap(),
        None
    );

    let command = provider
        .prepare_client_interrupt(live, Some("video-7"), probe)
        .unwrap();
    assert_eq!(
        command.route,
        RealtimeAvatarClientRoute::WebRtcDataChannel {
            label: "JanusDataChannel".to_owned(),
        }
    );
    let payload: serde_json::Value = serde_json::from_str(&command.payload).unwrap();
    assert_eq!(payload["type"], "stream/interrupt");
    assert_eq!(payload["videoId"], "video-7");
    assert!(payload["timestamp"].as_u64().is_some_and(|value| value > 0));
    assert!(!format!("{command:?}").contains("video-7"));
}

#[test]
fn full_agents_streams_control_plane_matches_contract() {
    let create_body = r#"{"id":"stream-1","session_id":"session-1","offer":{"type":"offer","sdp":"offer-sdp"},"ice_servers":[{"urls":["stun:one","turn:two"],"username":"u","credential":"c"}],"fluent":true,"interrupt_enabled":true}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", legacy_agent_body()),
        ("201 Created", create_body.to_owned()),
        ("200 OK", "{}".to_owned()),
        ("200 OK", "{}".to_owned()),
        ("200 OK", "{}".to_owned()),
        ("200 OK", "{}".to_owned()),
        ("200 OK", "{}".to_owned()),
    ]);
    let provider = fluent_adapter(endpoint);
    let probe = Probe(AtomicBool::new(false));

    let live = provider.create_session(&probe).unwrap();
    assert_eq!(live.provider_resource_id, "stream-1");
    assert_eq!(live.provider_session_id, "session-1");
    let RealtimeAvatarTransport::WebRtc { offer, ice_servers } = &live.transport else {
        panic!("expected WebRTC transport");
    };
    assert_eq!(offer.kind, "offer");
    assert_eq!(ice_servers[0].urls.len(), 2);
    assert_client_interrupt_contract(&provider, &live, &probe);

    provider
        .submit_answer(
            &live,
            &WebRtcSessionDescription {
                kind: "answer".to_owned(),
                sdp: "answer-sdp".to_owned(),
            },
            &probe,
        )
        .unwrap();
    provider
        .submit_ice_candidate(
            &live,
            &WebRtcIceCandidate {
                candidate: Some("candidate-x".to_owned()),
                sdp_mid: Some("0".to_owned()),
                sdp_mline_index: Some(0),
            },
            &probe,
        )
        .unwrap();
    provider.speak_text(&live, "Привет", &probe).unwrap();
    provider
        .speak_audio_url(&live, "https://cdn.example.com/voice.mp3", &probe)
        .unwrap();
    provider.close_session(&live).unwrap();
    assert!(provider.client_control(&live).is_none());

    let requests: Vec<String> = (0..7).map(|_| captured.recv().unwrap()).collect();
    let lower = requests
        .iter()
        .map(|value| value.to_ascii_lowercase())
        .collect::<Vec<_>>();
    assert!(
        lower
            .iter()
            .all(|request| request.contains("authorization: basic secret-key"))
    );
    assert!(requests[0].starts_with("GET /agents/agent-7 "));
    assert!(requests[1].starts_with("POST /agents/agent-7/streams "));
    assert!(requests[1].contains("\"fluent\":true"));
    assert!(requests[2].starts_with("POST /agents/agent-7/streams/stream-1/sdp "));
    assert!(requests[2].contains("\"session_id\":\"session-1\""));
    assert!(requests[2].contains("\"type\":\"answer\""));
    assert!(requests[3].starts_with("POST /agents/agent-7/streams/stream-1/ice "));
    assert!(requests[3].contains("\"candidate\":\"candidate-x\""));
    assert!(requests[4].starts_with("POST /agents/agent-7/streams/stream-1 "));
    assert!(requests[4].contains("\"type\":\"text\""));
    assert!(requests[4].contains("Привет"));
    assert!(requests[5].starts_with("POST /agents/agent-7/streams/stream-1 "));
    assert!(requests[5].contains("\"type\":\"audio\""));
    assert!(requests[5].contains("\"audio_url\":\"https://cdn.example.com/voice.mp3\""));
    assert!(requests[6].starts_with("DELETE /agents/agent-7/streams/stream-1 "));
}

#[test]
fn legacy_or_non_interruptible_stream_never_advertises_client_interrupt() {
    for create_body in [
        r#"{"id":"stream-1","session_id":"session-1","offer":{"type":"offer","sdp":"offer-sdp"},"fluent":false,"interrupt_enabled":true}"#,
        r#"{"id":"stream-1","session_id":"session-1","offer":{"type":"offer","sdp":"offer-sdp"},"fluent":true,"interrupt_enabled":false}"#,
    ] {
        let (endpoint, _) = serve(vec![
            ("200 OK", legacy_agent_body()),
            ("201 Created", create_body.to_owned()),
        ]);
        let provider = adapter(endpoint);
        let live = provider
            .create_session(&Probe(AtomicBool::new(false)))
            .unwrap();
        assert!(provider.client_control(&live).is_none());
        let event_error = provider
            .parse_client_event(
                &live,
                r#"stream/started:{"metadata":{"videoId":"video-7"}}"#,
            )
            .unwrap_err();
        assert_eq!(event_error.kind, ProviderErrorKind::Unavailable);
        let error = provider
            .prepare_client_interrupt(&live, Some("video-7"), &Probe(AtomicBool::new(false)))
            .unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    }
}

#[test]
fn malformed_client_playback_event_fails_closed() {
    let create_body = r#"{"id":"stream-1","session_id":"session-1","offer":{"type":"offer","sdp":"offer-sdp"},"fluent":true,"interrupt_enabled":true}"#;
    let (endpoint, _) = serve(vec![
        ("200 OK", legacy_agent_body()),
        ("201 Created", create_body.to_owned()),
    ]);
    let provider = adapter(endpoint);
    let live = provider
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap();

    for message in [
        "stream/started:{}",
        r#"stream/started:{"metadata":{}}"#,
        "stream/started:not-json",
    ] {
        let error = provider.parse_client_event(&live, message).unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
    }
}

#[test]
fn forbidden_presenter_metadata_falls_back_to_historical_stream_path() {
    let create_body = r#"{"id":"stream-1","session_id":"session-1","offer":{"type":"offer","sdp":"offer-sdp"},"fluent":false,"interrupt_enabled":false}"#;
    let (endpoint, captured) = serve(vec![
        ("403 Forbidden", "{}".to_owned()),
        ("201 Created", create_body.to_owned()),
    ]);
    let provider = adapter(endpoint);
    let live = provider
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap();

    assert!(matches!(
        live.transport,
        RealtimeAvatarTransport::WebRtc { .. }
    ));
    let requests: Vec<String> = (0..2).map(|_| captured.recv().unwrap()).collect();
    assert!(requests[0].starts_with("GET /agents/agent-7 "));
    assert!(requests[1].starts_with("POST /agents/agent-7/streams "));
}

#[test]
fn runtime_access_probe_uses_legacy_stream_only_when_metadata_is_forbidden() {
    let create_body = r#"{"id":"stream-1","session_id":"session-1","offer":{"type":"offer","sdp":"offer-sdp"},"fluent":false,"interrupt_enabled":false}"#;
    let (endpoint, captured) = serve(vec![
        ("403 Forbidden", "{}".to_owned()),
        ("201 Created", create_body.to_owned()),
        ("200 OK", "{}".to_owned()),
    ]);
    let provider = adapter(endpoint);

    assert_eq!(
        provider.probe_runtime_access().unwrap(),
        DidRuntimeAccessProbe::LegacyStreamFallback
    );
    let requests: Vec<String> = (0..3).map(|_| captured.recv().unwrap()).collect();
    assert!(requests[0].starts_with("GET /agents/agent-7 "));
    assert!(requests[1].starts_with("POST /agents/agent-7/streams "));
    assert!(requests[2].starts_with("DELETE /agents/agent-7/streams/stream-1 "));
}

#[test]
fn unauthorized_presenter_metadata_does_not_fall_back_to_stream_creation() {
    let (endpoint, captured) = serve(vec![("401 Unauthorized", "{}".to_owned())]);
    let provider = adapter(endpoint);

    let error = provider
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
    assert!(captured.recv().unwrap().starts_with("GET /agents/agent-7 "));
    assert!(captured.try_recv().is_err());
}

#[test]
fn account_auth_probe_uses_account_credits_and_basic_authorization() {
    let (endpoint, captured) = serve(vec![("200 OK", "[]".to_owned())]);
    let provider = adapter(endpoint);

    provider.probe_account_auth_detailed().unwrap();

    let request = captured.recv().unwrap();
    assert!(request.starts_with("GET /credits "));
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: basic secret-key")
    );
}

#[test]
fn account_auth_probe_fails_on_explicit_zero_balance() {
    let (endpoint, captured) = serve(vec![(
        "200 OK",
        r#"{"remaining":0.0,"total":15.0}"#.to_owned(),
    )]);
    let provider = adapter(endpoint);

    let error = provider.probe_account_auth_detailed().unwrap_err();
    let DidRuntimeAccessFailure::Provider(error) = error else {
        panic!("expected typed provider error");
    };
    assert_eq!(error.kind, ProviderErrorKind::InsufficientCredits);
    assert!(!error.retryable);
    assert!(captured.recv().unwrap().starts_with("GET /credits "));
}

#[test]
fn account_auth_probe_fails_when_all_legacy_credit_buckets_are_empty() {
    let (endpoint, _) = serve(vec![(
        "200 OK",
        r#"[{"remaining":0.0,"total":5.0},{"remaining":0.0,"total":10.0}]"#.to_owned(),
    )]);
    let provider = adapter(endpoint);

    let error = provider.probe_account_auth_detailed().unwrap_err();
    let DidRuntimeAccessFailure::Provider(error) = error else {
        panic!("expected typed provider error");
    };
    assert_eq!(error.kind, ProviderErrorKind::InsufficientCredits);
}

#[test]
fn account_auth_probe_accepts_positive_known_balance() {
    let (endpoint, _) = serve(vec![(
        "200 OK",
        r#"{"remaining":1.25,"total":15.0}"#.to_owned(),
    )]);
    let provider = adapter(endpoint);

    provider.probe_account_auth_detailed().unwrap();
}

#[test]
fn account_auth_probe_does_not_treat_not_found_as_zero_balance() {
    let (endpoint, _) = serve(vec![("404 Not Found", "{}".to_owned())]);
    let provider = adapter(endpoint);

    let error = provider.probe_account_auth_detailed().unwrap_err();
    let DidRuntimeAccessFailure::Provider(error) = error else {
        panic!("expected typed provider error");
    };
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
}

#[test]
fn account_auth_probe_preserves_unauthorized_status() {
    let (endpoint, captured) = serve(vec![("401 Unauthorized", "{}".to_owned())]);
    let provider = adapter(endpoint);

    assert_eq!(
        provider.probe_account_auth_detailed().unwrap_err(),
        DidRuntimeAccessFailure::Unauthorized
    );
    assert!(captured.recv().unwrap().starts_with("GET /credits "));
}

#[test]
fn detailed_probe_reports_401_without_stream_fallback() {
    let (endpoint, captured) = serve(vec![("401 Unauthorized", "{}".to_owned())]);
    let provider = adapter(endpoint);

    assert_eq!(
        provider.probe_runtime_access_detailed().unwrap_err(),
        DidRuntimeAccessFailure::Unauthorized
    );
    assert!(captured.recv().unwrap().starts_with("GET /agents/agent-7 "));
    assert!(captured.try_recv().is_err());
}

#[test]
fn detailed_probe_reports_403_when_legacy_stream_is_forbidden() {
    let (endpoint, captured) = serve(vec![
        ("403 Forbidden", "{}".to_owned()),
        ("403 Forbidden", "{}".to_owned()),
    ]);
    let provider = adapter(endpoint);

    assert_eq!(
        provider.probe_runtime_access_detailed().unwrap_err(),
        DidRuntimeAccessFailure::Forbidden
    );
    let requests: Vec<String> = (0..2).map(|_| captured.recv().unwrap()).collect();
    assert!(requests[0].starts_with("GET /agents/agent-7 "));
    assert!(requests[1].starts_with("POST /agents/agent-7/streams "));
}

#[test]
fn expressive_without_server_echo_fails_closed_before_session_creation() {
    let (endpoint, captured) = serve(vec![("200 OK", expressive_agent_body())]);
    let provider = adapter(endpoint);
    let probe = Probe(AtomicBool::new(false));
    let error = provider.create_session(&probe).unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
    // Never create a LiveKit viewer with browser-publishing privileges.
    let request = captured.recv().unwrap();
    assert!(request.starts_with("GET /agents/agent-7 "));
    // Even if a previously created LiveKit session is passed in, the
    // adapter must not expose a client speech route.
    let stale = RealtimeAvatarSession {
        provider_resource_id: "old-livekit".to_owned(),
        provider_session_id: "old-livekit".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };
    assert!(provider.client_control(&stale).is_none());
    assert!(
        provider
            .prepare_client_text(&stale, "Привет", &probe)
            .is_err()
    );
}

#[test]
fn did_v2_livekit_close_without_echo_never_claims_remote_stop() {
    // A stale LiveKit session can still be reachable at D-ID after the
    // viewer disconnects. No backend STOP exists to acknowledge here.
    let provider = adapter("http://127.0.0.1:1".to_owned());
    let stale = RealtimeAvatarSession {
        provider_resource_id: "old-livekit".to_owned(),
        provider_session_id: "old-livekit".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };
    let result = provider.close_session(&stale).unwrap_err();
    assert_eq!(result.kind, ProviderErrorKind::Unavailable);
    assert!(!result.retryable);
    // Repeat cannot silently convert an unconfirmed remote STOP to success.
    assert_eq!(
        provider.close_session(&stale).unwrap_err().kind,
        ProviderErrorKind::Unavailable
    );
}

#[test]
fn did_v2_exact_session_delete_requires_explicit_opt_in_and_never_proves_rtp_stop() {
    // DELETE permanently removes vendor-side session transcript/recording.
    // It must not be sent in the default provider configuration.
    let opaque_id = "sess/one?visitor=2";
    for status in ["204 No Content", "404 Not Found", "200 OK"] {
        let (endpoint, captured) = serve(vec![(status, String::new())]);
        let provider = DidAgentStreamsAvatar::new(
            DidAgentStreamsConfig::new(endpoint, "secret-key", "agent-7")
                .with_v2_delete_on_close(true),
        )
        .unwrap();
        let session = RealtimeAvatarSession {
            provider_resource_id: opaque_id.to_owned(),
            provider_session_id: opaque_id.to_owned(),
            transport: RealtimeAvatarTransport::LiveKit {
                server_url: "wss://livekit.example.test".to_owned(),
                token: "viewer-token".to_owned(),
            },
        };
        let error = provider.close_session(&session).unwrap_err();
        // Even a documented 204 receipt does not attest cessation of
        // both remote RTP publishers or grant RT1 release permission.
        assert_eq!(error.kind, ProviderErrorKind::Unavailable);
        assert!(!error.retryable);
        let request = captured.recv().unwrap();
        assert!(
            request.starts_with("DELETE /v2/agents/sessions/sess%2Fone%3Fvisitor=2 HTTP/1.1"),
            "only the exact opaque session may be deleted"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: basic secret-key")
        );
        assert!(!request.starts_with("DELETE /agents/"));
    }
}

#[test]
fn stale_expressive_session_rejects_speech_without_reopening_legacy_transport() {
    let provider = adapter("http://127.0.0.1:1".to_owned());
    let stale = RealtimeAvatarSession {
        provider_resource_id: "old-livekit".to_owned(),
        provider_session_id: "old-livekit".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };
    let error = provider
        .speak_text(
            &stale,
            "Stale audio cannot be sent",
            &Probe(AtomicBool::new(false)),
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
}

#[test]
fn configured_echo_rejects_legacy_webrtc_speech_instead_of_falling_back() {
    let provider = adapter("http://127.0.0.1:1".to_owned())
        .with_echo_backend(Arc::new(MockEchoBackend::default()));
    let error = provider
        .speak_text(
            &session(),
            "Wrong transport",
            &Probe(AtomicBool::new(false)),
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
}

#[test]
fn pre_cancelled_session_creation_never_starts_network_work() {
    let provider = adapter("http://127.0.0.1:1".to_owned());
    let error = provider
        .create_session(&Probe(AtomicBool::new(true)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
}

#[test]
fn empty_speak_text_is_rejected_before_network() {
    let provider = adapter("http://127.0.0.1:1".to_owned());
    let error = provider
        .speak_text(&session(), "   ", &Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
}

#[test]
fn maps_insufficient_credits_without_collapsing_to_internal_error() {
    // Exercise the supported legacy WebRTC billing-error path. Expressive
    // without Echo is refused before session creation by design.
    let (endpoint, _) = serve(vec![
        ("200 OK", r#"{"presenter":{"type":"standard"}}"#.to_owned()),
        (
            "402 Payment Required",
            r#"{"kind":"InsufficientCreditsError"}"#.to_owned(),
        ),
    ]);
    let error = adapter(endpoint)
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InsufficientCredits);
    assert!(!error.retryable);
}

#[test]
fn maps_rate_limit_to_retryable_provider_error() {
    let (endpoint, _) = serve(vec![("429 Too Many Requests", "{}".to_owned())]);
    let error = adapter(endpoint)
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::RateLimited);
    assert!(error.retryable);
}

#[test]
fn rejects_external_plain_http() {
    let error = DidAgentStreamsAvatar::new(DidAgentStreamsConfig::new(
        "http://example.com",
        "secret",
        "agent",
    ))
    .err()
    .expect("external plaintext must fail");
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
}

#[test]
fn malformed_create_session_response_is_rejected() {
    let (endpoint, _) = serve(vec![
        ("200 OK", legacy_agent_body()),
        ("201 Created", "{}".to_owned()),
    ]);
    let error = adapter(endpoint)
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
}

#[test]
fn descriptor_and_capabilities_do_not_expose_secret() {
    let provider = DidAgentStreamsAvatar::new(DidAgentStreamsConfig::new(
        "https://api.d-id.com",
        "super-secret",
        "agent-x",
    ))
    .unwrap();
    let descriptor = provider.descriptor();
    assert_eq!(descriptor.provider, "d-id-agents-streams");
    assert_eq!(descriptor.representation.as_deref(), Some("agent-x"));
    let capabilities = provider.capabilities();
    assert!(capabilities.supports(RealtimeAvatarCapability::TextInput));
    assert!(capabilities.supports(RealtimeAvatarCapability::AudioUrlInput));
    assert!(!capabilities.supports(RealtimeAvatarCapability::Interrupt));
    assert!(!format!("{descriptor:?}").contains("super-secret"));
}

#[test]
fn insecure_audio_url_is_rejected_before_network() {
    let provider = adapter("http://127.0.0.1:1".to_owned());
    let error = provider
        .speak_audio_url(
            &session(),
            "http://example.com/private.wav",
            &Probe(AtomicBool::new(false)),
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
}

#[test]
fn path_identifiers_are_percent_encoded_instead_of_becoming_routes() {
    let (endpoint, captured) = serve(vec![("200 OK", "{}".to_owned())]);
    let provider = DidAgentStreamsAvatar::new(DidAgentStreamsConfig::new(
        endpoint,
        "secret-key",
        "agent/7?admin=true",
    ))
    .unwrap();
    let mut live = session();
    live.provider_resource_id = "stream/1?delete=true".to_owned();

    provider
        .speak_text(&live, "Привет", &Probe(AtomicBool::new(false)))
        .unwrap();
    let request = captured.recv().unwrap();
    assert!(
        request
            .starts_with("POST /agents/agent%2F7%3Fadmin=true/streams/stream%2F1%3Fdelete=true ")
    );
}

#[test]
fn invalid_session_is_rejected_before_network() {
    let provider = adapter("http://127.0.0.1:1".to_owned());
    let mut invalid = session();
    invalid.provider_resource_id.clear();
    let error = provider
        .speak_text(&invalid, "Привет", &Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
}

#[test]
fn endpoint_userinfo_is_rejected() {
    let error = DidAgentStreamsAvatar::new(DidAgentStreamsConfig::new(
        "https://embedded:secret@example.com",
        "secret",
        "agent",
    ))
    .err()
    .expect("endpoint userinfo must fail closed");
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
}

#[test]
fn audio_url_userinfo_is_rejected_before_network() {
    let provider = adapter("http://127.0.0.1:1".to_owned());
    let error = provider
        .speak_audio_url(
            &session(),
            "https://embedded:secret@example.com/voice.wav",
            &Probe(AtomicBool::new(false)),
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
}

#[derive(Default)]
struct MockEchoBackend {
    calls: std::sync::Mutex<Vec<String>>,
}

impl DidEchoBackend for MockEchoBackend {
    fn open(
        &self,
        session_id: &str,
        session_url: &str,
        echo_token: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        assert!(!cancellation.is_cancelled());
        assert_eq!(session_id, "echo-session-1");
        assert_eq!(session_url, "wss://livekit.example.test/room/agent-echo");
        assert_eq!(echo_token, "server-ONLY-echo-token");
        self.calls.lock().unwrap().push("open".to_owned());
        Ok(())
    }

    fn speak(
        &self,
        session_id: &str,
        text: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        assert!(!cancellation.is_cancelled());
        assert_eq!(session_id, "echo-session-1");
        assert_eq!(text, "Серверный ответ.");
        self.calls.lock().unwrap().push("speak".to_owned());
        Ok(())
    }

    fn interrupt(&self, session_id: &str) -> Result<(), ProviderError> {
        assert_eq!(session_id, "echo-session-1");
        self.calls.lock().unwrap().push("interrupt".to_owned());
        Ok(())
    }

    fn stop(&self, session_id: &str) -> Result<(), ProviderError> {
        assert_eq!(session_id, "echo-session-1");
        self.calls.lock().unwrap().push("stop".to_owned());
        Ok(())
    }
}

struct RetryableEchoStop {
    calls: std::sync::Mutex<Vec<&'static str>>,
    fail_stop_once: AtomicBool,
}

impl DidEchoBackend for RetryableEchoStop {
    fn open(
        &self,
        _id: &str,
        _url: &str,
        _token: &str,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        self.calls.lock().unwrap().push("open");
        Ok(())
    }

    fn speak(
        &self,
        _id: &str,
        _text: &str,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        Err(unavailable())
    }

    fn stop(&self, _id: &str) -> Result<(), ProviderError> {
        self.calls.lock().unwrap().push("stop");
        if self.fail_stop_once.swap(false, Ordering::SeqCst) {
            Err(unavailable())
        } else {
            Ok(())
        }
    }

    fn forget(&self, _id: &str) -> Result<(), ProviderError> {
        self.calls.lock().unwrap().push("forget");
        Ok(())
    }
}

struct AbsentEchoSender;

impl DidEchoBackend for AbsentEchoSender {
    fn open(
        &self,
        _id: &str,
        _url: &str,
        _token: &str,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        Err(unavailable())
    }

    fn speak(
        &self,
        _id: &str,
        _text: &str,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        Err(unavailable())
    }

    fn stop(&self, _id: &str) -> Result<(), ProviderError> {
        panic!("absent sender must not receive STOP")
    }

    fn sender_definitely_absent(&self, _id: &str) -> Result<bool, ProviderError> {
        Ok(true)
    }
}

#[test]
fn failed_echo_open_without_worker_releases_reservation_after_each_attempt() {
    let registry = DidEchoRegistry::default();
    let backend = AbsentEchoSender;
    let probe = Probe(AtomicBool::new(false));
    for i in 0..300 {
        let id = format!("missing-sender-{i}");
        assert!(
            registry
                .open_session(&backend, &id, "wss://unused", "private", &probe)
                .is_err()
        );
        assert!(!registry.contains(&id).unwrap());
    }
    registry.insert("later-real-sender").unwrap();
    assert!(registry.contains("later-real-sender").unwrap());
}

struct UncertainEchoOpen {
    calls: std::sync::Mutex<Vec<&'static str>>,
    fail_stop_once: AtomicBool,
}

impl DidEchoBackend for UncertainEchoOpen {
    fn open(
        &self,
        _id: &str,
        _url: &str,
        _token: &str,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        Err(unavailable())
    }

    fn speak(
        &self,
        _id: &str,
        _text: &str,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        Err(unavailable())
    }

    fn sender_definitely_absent(&self, _id: &str) -> Result<bool, ProviderError> {
        Err(unavailable())
    }

    fn stop(&self, _id: &str) -> Result<(), ProviderError> {
        self.calls.lock().unwrap().push("stop");
        if self.fail_stop_once.swap(false, Ordering::SeqCst) {
            Err(unavailable())
        } else {
            Ok(())
        }
    }
}

#[test]
fn failed_echo_open_with_unknown_worker_state_attempts_stop_and_retains_retry_id() {
    let registry = DidEchoRegistry::default();
    let backend = UncertainEchoOpen {
        calls: std::sync::Mutex::new(Vec::new()),
        fail_stop_once: AtomicBool::new(true),
    };
    let probe = Probe(AtomicBool::new(false));
    assert!(
        registry
            .open_session(
                &backend,
                "uncertain-open",
                "wss://unused",
                "private",
                &probe
            )
            .is_err()
    );
    assert_eq!(*backend.calls.lock().unwrap(), vec!["stop"]);
    assert!(!registry.contains("uncertain-open").unwrap());
    assert_eq!(registry.pending_ids().unwrap(), vec!["uncertain-open"]);
    registry.close_session(&backend, "uncertain-open").unwrap();
    assert_eq!(*backend.calls.lock().unwrap(), vec!["stop", "stop"]);
    assert!(!registry.contains("uncertain-open").unwrap());
}

#[test]
fn echo_unconfirmed_stop_preserves_sender_identity_until_confirmed_retry() {
    let registry = DidEchoRegistry::default();
    let backend = RetryableEchoStop {
        calls: std::sync::Mutex::new(Vec::new()),
        fail_stop_once: AtomicBool::new(true),
    };
    registry.insert("echo-retry").unwrap();
    assert!(registry.close_session(&backend, "echo-retry").is_err());
    assert!(!registry.contains("echo-retry").unwrap());
    assert_eq!(registry.pending_ids().unwrap(), vec!["echo-retry"]);
    assert_eq!(*backend.calls.lock().unwrap(), vec!["stop"]);
    registry.close_session(&backend, "echo-retry").unwrap();
    assert!(!registry.contains("echo-retry").unwrap());
    assert_eq!(
        *backend.calls.lock().unwrap(),
        vec!["stop", "stop", "forget"]
    );
}

#[test]
fn cancelled_echo_open_retains_identity_when_stop_is_unconfirmed() {
    struct CancelOnOpen<'a> {
        cancelled: &'a AtomicBool,
        transport: RetryableEchoStop,
    }
    impl DidEchoBackend for CancelOnOpen<'_> {
        fn open(
            &self,
            _id: &str,
            _url: &str,
            _token: &str,
            _cancellation: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            self.cancelled.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn speak(
            &self,
            id: &str,
            text: &str,
            cancellation: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            self.transport.speak(id, text, cancellation)
        }
        fn stop(&self, id: &str) -> Result<(), ProviderError> {
            self.transport.stop(id)
        }
        fn forget(&self, id: &str) -> Result<(), ProviderError> {
            self.transport.forget(id)
        }
    }
    let probe = Probe(AtomicBool::new(false));
    let backend = CancelOnOpen {
        cancelled: &probe.0,
        transport: RetryableEchoStop {
            calls: std::sync::Mutex::new(Vec::new()),
            fail_stop_once: AtomicBool::new(true),
        },
    };
    let registry = DidEchoRegistry::default();
    assert!(
        registry
            .open_session(&backend, "echo-cancel", "wss://unused", "private", &probe)
            .is_err()
    );
    assert!(!registry.contains("echo-cancel").unwrap());
    assert_eq!(registry.pending_ids().unwrap(), vec!["echo-cancel"]);
    assert_eq!(*backend.transport.calls.lock().unwrap(), vec!["stop"]);
    registry.close_session(&backend, "echo-cancel").unwrap();
    assert!(!registry.contains("echo-cancel").unwrap());
}

#[test]
fn revoked_echo_registration_never_calls_private_sender() {
    let registry = DidEchoRegistry::default();
    let backend = MockEchoBackend::default();
    let probe = Probe(AtomicBool::new(true));
    let error = registry
        .open_session(
            &backend,
            "revoked-before-registration",
            "wss://unused",
            "private",
            &probe,
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
    assert!(!registry.contains("revoked-before-registration").unwrap());
    assert!(backend.calls.lock().unwrap().is_empty());
}

#[test]
fn revoke_during_echo_registration_releases_reservation_without_open() {
    use std::sync::atomic::AtomicUsize;

    // First check passes, then the reservation is inserted. The second
    // check observes revoke and must not call the private sender backend.
    struct RevokeDuringReservation(AtomicUsize);
    impl CancellationProbe for RevokeDuringReservation {
        fn is_cancelled(&self) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst) >= 1
        }
    }

    let registry = DidEchoRegistry::default();
    let backend = MockEchoBackend::default();
    let probe = RevokeDuringReservation(AtomicUsize::new(0));
    let error = registry
        .open_session(
            &backend,
            "revoked-during-registration",
            "wss://unused",
            "private",
            &probe,
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
    assert!(!registry.contains("revoked-during-registration").unwrap());
    assert!(backend.calls.lock().unwrap().is_empty());
}

#[test]
fn livekit_late_revoke_after_201_never_opens_private_echo_sender() {
    use std::sync::atomic::AtomicUsize;

    // create_session and create_livekit_session each check before CREATE;
    // the third check is after the authenticated bounded response is parsed.
    struct RevokeAfterCreate(AtomicUsize);
    impl CancellationProbe for RevokeAfterCreate {
        fn is_cancelled(&self) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst) >= 2
        }
    }

    let body = r#"{"id":"echo-session-1","session_url":"wss://livekit.example.test/room/agent-echo","session_token":"viewer-token","echo_token":"server-ONLY-echo-token"}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("201 Created", body.to_owned()),
    ]);
    let backend = Arc::new(MockEchoBackend::default());
    let provider = adapter(endpoint).with_echo_backend(backend.clone());
    let error = provider
        .create_session(&RevokeAfterCreate(AtomicUsize::new(0)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    assert!(!error.retryable);
    assert!(captured.recv().unwrap().starts_with("GET /agents/agent-7 "));
    assert!(
        captured
            .recv()
            .unwrap()
            .starts_with("POST /v2/agents/agent-7/sessions ")
    );
    assert!(backend.calls.lock().unwrap().is_empty());
    assert!(!provider.echo_sessions.contains("echo-session-1").unwrap());
    // The remote V2 session might still exist: this is not STOP proof.
}

#[test]
fn livekit_revoke_after_private_open_closes_sender_before_viewer_grant() {
    use std::sync::atomic::AtomicUsize;

    struct RevokeAfterOpen {
        opened: AtomicBool,
        checks_after_open: AtomicUsize,
    }
    impl CancellationProbe for RevokeAfterOpen {
        fn is_cancelled(&self) -> bool {
            self.opened.load(Ordering::SeqCst)
                && self.checks_after_open.fetch_add(1, Ordering::SeqCst) >= 1
        }
    }
    struct OpeningEcho {
        probe: Arc<RevokeAfterOpen>,
        inner: MockEchoBackend,
    }
    impl DidEchoBackend for OpeningEcho {
        fn open(
            &self,
            id: &str,
            url: &str,
            token: &str,
            cancellation: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            self.inner.open(id, url, token, cancellation)?;
            self.probe.opened.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn speak(
            &self,
            id: &str,
            text: &str,
            cancellation: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            self.inner.speak(id, text, cancellation)
        }
        fn stop(&self, id: &str) -> Result<(), ProviderError> {
            self.inner.stop(id)
        }
    }

    let body = r#"{"id":"echo-session-1","session_url":"wss://livekit.example.test/room/agent-echo","session_token":"viewer-token","echo_token":"server-ONLY-echo-token"}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("201 Created", body.to_owned()),
    ]);
    let probe = Arc::new(RevokeAfterOpen {
        opened: AtomicBool::new(false),
        checks_after_open: AtomicUsize::new(0),
    });
    let backend = Arc::new(OpeningEcho {
        probe: probe.clone(),
        inner: MockEchoBackend::default(),
    });
    let provider = adapter(endpoint).with_echo_backend(backend.clone());
    let error = provider.create_session(probe.as_ref()).unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    assert!(!error.retryable);
    assert!(captured.recv().unwrap().starts_with("GET /agents/agent-7 "));
    assert!(
        captured
            .recv()
            .unwrap()
            .starts_with("POST /v2/agents/agent-7/sessions ")
    );
    assert_eq!(*backend.inner.calls.lock().unwrap(), vec!["open", "stop"]);
    assert!(!provider.echo_sessions.contains("echo-session-1").unwrap());
    // This proves local private Echo cleanup, not remote D-ID video/audio STOP.
}

#[test]
fn echo_sender_stays_server_private_and_browser_speak_is_impossible() {
    use std::sync::Arc;

    let body = r#"{"id":"echo-session-1","session_url":"wss://livekit.example.test/room/agent-echo","session_token":"viewer-token","echo_token":"server-ONLY-echo-token"}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("201 Created", body.to_owned()),
    ]);
    let backend = Arc::new(MockEchoBackend::default());
    let provider = adapter(endpoint).with_echo_backend(backend.clone());
    assert!(
        provider
            .capabilities()
            .supports(RealtimeAvatarCapability::Interrupt),
        "private Echo backend STOP must be available without browser publisher"
    );
    let probe = Probe(AtomicBool::new(false));
    let session = provider.create_session(&probe).unwrap();
    let create = captured.recv().unwrap();
    assert!(create.starts_with("GET /agents/agent-7 "));
    let created = captured.recv().unwrap();
    assert!(created.starts_with("POST /v2/agents/agent-7/sessions "));
    assert!(created.contains(r#""session_type":"echo""#));

    if let RealtimeAvatarTransport::LiveKit { server_url, token } = &session.transport {
        assert_eq!(token, "viewer-token");
        // Vendor Echo includes /room/<id>, but LiveKit Room.connect expects
        // the websocket server URL; the room is authorized by the token.
        assert_eq!(server_url, "wss://livekit.example.test");
    } else {
        panic!("Echo must use the LiveKit viewer transport");
    }
    assert!(!format!("{session:?}").contains("server-ONLY-echo-token"));
    let control = provider.client_control(&session).unwrap();
    assert!(
        !control.text_input,
        "Echo viewer must not publish did.speak"
    );
    assert!(!control.interrupt);
    assert!(
        provider
            .prepare_client_text(&session, "forbidden browser text", &probe)
            .is_err()
    );
    assert!(
        provider
            .prepare_client_interrupt(&session, None, &probe)
            .is_err()
    );
    provider
        .speak_text(&session, "Серверный ответ.", &probe)
        .unwrap();
    // An Echo STOP is server-owned and contains no browser did.interrupt
    // command, nor any extra utterance.
    provider.interrupt(&session, &probe).unwrap();
    // The private Echo sender is stopped locally, but that is not a D-ID
    // remote A/V STOP receipt. Keep the provider session quarantined.
    let remote_stop = provider.close_session(&session).unwrap_err();
    assert_eq!(remote_stop.kind, ProviderErrorKind::Unavailable);
    assert!(!remote_stop.retryable);
    assert!(
        !provider
            .echo_sessions
            .contains(&session.provider_session_id)
            .unwrap()
    );
    assert!(provider.interrupt(&session, &probe).is_err());
    assert!(
        provider
            .speak_text(&session, "stale after revoke", &probe)
            .is_err()
    );
    assert!(!provider.client_control(&session).unwrap().text_input);
    assert_eq!(
        *backend.calls.lock().unwrap(),
        vec!["open", "speak", "interrupt", "stop"]
    );
}

#[test]
fn echo_speech_revoked_inside_backend_never_reports_success() {
    use std::sync::Arc;

    struct RevokingEchoBackend {
        revoked: Arc<AtomicBool>,
    }

    impl DidEchoBackend for RevokingEchoBackend {
        fn open(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            Ok(())
        }

        fn speak(&self, _: &str, _: &str, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            self.revoked.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn stop(&self, _: &str) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    struct SharedProbe(Arc<AtomicBool>);
    impl CancellationProbe for SharedProbe {
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    let revoked = Arc::new(AtomicBool::new(false));
    let backend = Arc::new(RevokingEchoBackend {
        revoked: Arc::clone(&revoked),
    });
    let provider = adapter("http://127.0.0.1:1".to_owned()).with_echo_backend(backend);
    provider.echo_sessions.insert("echo-session-1").unwrap();
    let session = RealtimeAvatarSession {
        provider_resource_id: "echo-session-1".to_owned(),
        provider_session_id: "echo-session-1".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };
    // Use a shared probe state: the backend flips this flag during publication.
    // The result must not acknowledge successful playback after revoke.
    let shared = SharedProbe(Arc::clone(&revoked));
    assert!(!shared.is_cancelled());
    let error = provider
        .speak_text(&session, "late speech", &shared)
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
}

#[test]
fn duplicate_echo_session_id_never_opens_a_second_sender_or_replaces_the_first() {
    use std::sync::Arc;

    let body = r#"{"id":"echo-session-1","session_url":"wss://livekit.example.test/room/agent-echo","session_token":"viewer-token","echo_token":"server-ONLY-echo-token"}"#;
    let (endpoint, _captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("201 Created", body.to_owned()),
        ("200 OK", expressive_agent_body()),
        ("201 Created", body.to_owned()),
    ]);
    let backend = Arc::new(MockEchoBackend::default());
    let provider = adapter(endpoint).with_echo_backend(backend.clone());
    let probe = Probe(AtomicBool::new(false));
    let first = provider.create_session(&probe).unwrap();
    let duplicate = provider.create_session(&probe).unwrap_err();
    assert_eq!(duplicate.kind, ProviderErrorKind::InvalidResponse);
    assert_eq!(*backend.calls.lock().unwrap(), vec!["open"]);
    assert!(
        provider
            .echo_sessions
            .contains(&first.provider_session_id)
            .unwrap()
    );

    provider
        .speak_text(&first, "Серверный ответ.", &probe)
        .unwrap();
    // Duplicate-ID protection retains the first local sender until its
    // local STOP succeeds, but D-ID remote A/V termination remains unknown.
    let remote_stop = provider.close_session(&first).unwrap_err();
    assert_eq!(remote_stop.kind, ProviderErrorKind::Unavailable);
    assert!(!remote_stop.retryable);
    assert!(
        !provider
            .echo_sessions
            .contains(&first.provider_session_id)
            .unwrap()
    );
    assert_eq!(
        *backend.calls.lock().unwrap(),
        vec!["open", "speak", "stop"]
    );
}

#[test]
fn duplicate_echo_session_id_cannot_delete_the_first_sender_even_with_opt_in() {
    use std::sync::Arc;

    let body = r#"{"id":"echo-session-1","session_url":"wss://livekit.example.test/room/agent-echo","session_token":"viewer-token","echo_token":"server-ONLY-echo-token"}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("201 Created", body.to_owned()),
        ("200 OK", expressive_agent_body()),
        ("201 Created", body.to_owned()),
        ("204 No Content", String::new()),
    ]);
    let backend = Arc::new(MockEchoBackend::default());
    let provider = DidAgentStreamsAvatar::new(
        DidAgentStreamsConfig::new(endpoint, "secret-key", "agent-7").with_v2_delete_on_close(true),
    )
    .unwrap()
    .with_echo_backend(backend.clone());
    let probe = Probe(AtomicBool::new(false));
    let first = provider.create_session(&probe).unwrap();
    let duplicate = provider.create_session(&probe).unwrap_err();
    assert_eq!(duplicate.kind, ProviderErrorKind::InvalidResponse);
    assert_eq!(*backend.calls.lock().unwrap(), vec!["open"]);
    assert!(
        provider
            .echo_sessions
            .contains(&first.provider_session_id)
            .unwrap()
    );

    for _ in 0..4 {
        let request = captured
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        assert!(!request.starts_with("DELETE "));
    }
    assert!(captured.try_recv().is_err());
    provider
        .speak_text(&first, "Серверный ответ.", &probe)
        .unwrap();
    // Duplicate-ID protection retains the first local sender until its
    // local STOP succeeds, but D-ID remote A/V termination remains unknown.
    let remote_stop = provider.close_session(&first).unwrap_err();
    assert_eq!(remote_stop.kind, ProviderErrorKind::Unavailable);
    assert!(!remote_stop.retryable);
    let request = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert!(request.starts_with("DELETE /v2/agents/sessions/echo-session-1 HTTP/1.1"));
    assert!(
        !provider
            .echo_sessions
            .contains(&first.provider_session_id)
            .unwrap()
    );
    assert_eq!(
        *backend.calls.lock().unwrap(),
        vec!["open", "speak", "stop"]
    );
}

struct CancelledDuringEchoOpen {
    cancellation: std::sync::Arc<Probe>,
    calls: std::sync::Mutex<Vec<&'static str>>,
}

impl DidEchoBackend for CancelledDuringEchoOpen {
    fn open(
        &self,
        _session_id: &str,
        _session_url: &str,
        _echo_token: &str,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        self.calls.lock().unwrap().push("open");
        // A second tab can revoke while the private LiveKit room connects.
        self.cancellation.0.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn speak(
        &self,
        _session_id: &str,
        _text: &str,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        panic!("cancelled Echo session must never send speech");
    }

    fn stop(&self, _session_id: &str) -> Result<(), ProviderError> {
        self.calls.lock().unwrap().push("stop");
        Ok(())
    }
}

#[test]
fn echo_start_cancelled_during_open_stops_private_sender_and_returns_no_session() {
    use std::sync::Arc;

    let body = r#"{"id":"echo-session-1","session_url":"wss://livekit.example.test/room/agent-echo","session_token":"viewer-token","echo_token":"server-ONLY-echo-token"}"#;
    let (endpoint, _captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("201 Created", body.to_owned()),
    ]);
    let cancellation = Arc::new(Probe(AtomicBool::new(false)));
    let backend = Arc::new(CancelledDuringEchoOpen {
        cancellation: Arc::clone(&cancellation),
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let provider = adapter(endpoint).with_echo_backend(backend.clone());
    let error = provider.create_session(cancellation.as_ref()).unwrap_err();

    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
    assert_eq!(*backend.calls.lock().unwrap(), vec!["open", "stop"]);
    assert!(!provider.echo_sessions.contains("echo-session-1").unwrap());
}

#[test]
fn echo_requires_a_real_sender_token_and_never_falls_back_to_browser_speak() {
    use std::sync::Arc;

    let (endpoint, captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("201 Created", r#"{"id":"echo-session-1","session_url":"wss://livekit.example.test/room/agent-echo","session_token":"viewer-token"}"#.to_owned()),
    ]);
    let backend = Arc::new(MockEchoBackend::default());
    let provider = adapter(endpoint).with_echo_backend(backend.clone());
    let error = provider
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
    assert!(backend.calls.lock().unwrap().is_empty());
    assert!(captured.recv().unwrap().starts_with("GET /agents/agent-7 "));
    assert!(
        captured
            .recv()
            .unwrap()
            .contains(r#""session_type":"echo""#)
    );
}

#[test]
fn revoke_during_create_body_read_keeps_remote_id_for_compensating_delete() {
    use std::sync::Arc;
    use std::time::Duration;

    struct SharedProbe(Arc<AtomicBool>);
    impl CancellationProbe for SharedProbe {
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
    }

    let revoked = Arc::new(AtomicBool::new(false));
    let server_revoke = Arc::clone(&revoked);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (tx, captured) = mpsc::channel();
    thread::spawn(move || {
        let responses = [
            ("200 OK", legacy_agent_body()),
            (
                "201 Created",
                r#"{"id":"allocated-after-revoke","session_id":"real-session","offer":{"type":"offer","sdp":"offer-sdp"}}"#.to_owned(),
            ),
            ("200 OK", "{}".to_owned()),
        ];
        for (index, (status, body)) in responses.into_iter().enumerate() {
            let (mut stream, _) = listener.accept().unwrap();
            tx.send(read_request(&mut stream)).unwrap();
            let headers = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).unwrap();
            if index == 1 {
                // The remote sender has already been allocated. Revoke just
                // before the CREATE body containing its identity arrives.
                server_revoke.store(true, Ordering::Release);
            }
            stream.write_all(body.as_bytes()).unwrap();
        }
    });

    let error = adapter(endpoint)
        .create_session(&SharedProbe(revoked))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
    let timeout = Duration::from_secs(3);
    assert!(
        captured
            .recv_timeout(timeout)
            .unwrap()
            .starts_with("GET /agents/")
    );
    assert!(
        captured
            .recv_timeout(timeout)
            .unwrap()
            .starts_with("POST /agents/")
    );
    let cleanup = captured.recv_timeout(timeout).unwrap();
    assert!(cleanup.starts_with("DELETE /agents/agent-7/streams/allocated-after-revoke "));
    assert!(cleanup.contains(r#""session_id":"real-session""#));
}

#[test]
fn late_legacy_create_after_revoke_attempts_provider_delete_before_offer() {
    use std::sync::atomic::AtomicUsize;

    struct RevokeAtFinalCheck(AtomicUsize);
    impl CancellationProbe for RevokeAtFinalCheck {
        fn is_cancelled(&self) -> bool {
            // Two admission checks precede CREATE. Cancellation becomes
            // true on the first would-be body-reader probe; a reader that
            // checks it before decoding loses the already allocated sender ID.
            // The compensation path MUST still send DELETE for that identity.
            self.0.fetch_add(1, Ordering::SeqCst) >= 2
        }
    }

    let created = r#"{"id":"stream-1","session_id":"session-1","offer":{"type":"offer","sdp":"offer-sdp"},"ice_servers":[],"fluent":false,"interrupt_enabled":false}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", legacy_agent_body()),
        ("200 OK", created.to_owned()),
        ("200 OK", "{}".to_owned()),
    ]);
    let provider = adapter(endpoint);
    let probe = RevokeAtFinalCheck(AtomicUsize::new(0));
    let error = provider.create_session(&probe).unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
    assert!(probe.0.load(Ordering::SeqCst) >= 3);
    // Never hang the entire workspace suite if a future change moves
    // cancellation ahead of the provider-id decode/compensating DELETE.
    let timeout = std::time::Duration::from_secs(3);
    assert!(
        captured
            .recv_timeout(timeout)
            .unwrap()
            .starts_with("GET /agents/agent-7 ")
    );
    assert!(
        captured
            .recv_timeout(timeout)
            .unwrap()
            .starts_with("POST /agents/agent-7/streams ")
    );
    let stop_request = captured.recv_timeout(timeout).unwrap();
    assert!(stop_request.starts_with("DELETE /agents/agent-7/streams/stream-1 "));
    assert!(stop_request.contains("session-1"));
}

#[test]
fn late_revoked_create_with_failed_delete_reports_unconfirmed_cleanup() {
    use std::sync::atomic::AtomicUsize;

    struct RevokeAtFinalCheck(AtomicUsize);
    impl CancellationProbe for RevokeAtFinalCheck {
        fn is_cancelled(&self) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst) >= 2
        }
    }

    let created =
        r#"{"id":"stream-1","session_id":"session-1","offer":{"type":"offer","sdp":"offer-sdp"}}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", legacy_agent_body()),
        ("201 Created", created.to_owned()),
        ("503 Service Unavailable", "{}".to_owned()),
    ]);
    let error = adapter(endpoint)
        .create_session(&RevokeAtFinalCheck(AtomicUsize::new(0)))
        .unwrap_err();
    // A cancellation without a confirmed provider DELETE is NOT a clean STOP.
    assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    let timeout = std::time::Duration::from_secs(3);
    let _ = captured.recv_timeout(timeout).unwrap();
    let _ = captured.recv_timeout(timeout).unwrap();
    assert!(
        captured
            .recv_timeout(timeout)
            .unwrap()
            .starts_with("DELETE /agents/agent-7/streams/stream-1 ")
    );
}

#[test]
fn allocated_webrtc_sender_with_malformed_create_schema_is_compensated() {
    // The provider allocated a real sender, but omitted the mandatory offer.
    // Typed decoding must not discard its authenticated DELETE identity.
    let malformed = r#"{"id":"schema-orphan","session_id":"schema-session"}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", legacy_agent_body()),
        ("201 Created", malformed.to_owned()),
        ("200 OK", "{}".to_owned()),
    ]);
    let error = adapter(endpoint)
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
    let _ = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    let _ = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    let delete = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert!(delete.starts_with("DELETE /agents/agent-7/streams/schema-orphan "));
    assert!(delete.contains(r#""session_id":"schema-session""#));
}

#[test]
fn failed_delete_after_malformed_create_schema_remains_unconfirmed() {
    // A failed compensating DELETE must dominate a mere JSON schema error.
    let malformed = r#"{"id":"schema-orphan","session_id":"schema-session","offer":[]}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", legacy_agent_body()),
        ("201 Created", malformed.to_owned()),
        ("503 Service Unavailable", "{}".to_owned()),
    ]);
    let error = adapter(endpoint)
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    let _ = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    let _ = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    let delete = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert!(delete.starts_with("DELETE /agents/agent-7/streams/schema-orphan "));
    assert!(delete.contains(r#""session_id":"schema-session""#));
}

#[test]
fn allocated_webrtc_sender_with_invalid_offer_is_compensated_before_error() {
    // A provider-generated identity remains authoritative even when the SDP
    // cannot be delivered to the browser. The same session must be deleted.
    let malformed =
        r#"{"id":"stream-orphan","session_id":"session-orphan","offer":{"type":"offer","sdp":""}}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", legacy_agent_body()),
        ("201 Created", malformed.to_owned()),
        ("200 OK", "{}".to_owned()),
    ]);
    let error = adapter(endpoint)
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
    let _ = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    let _ = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    let delete = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert!(delete.starts_with("DELETE /agents/agent-7/streams/stream-orphan "));
    assert!(delete.contains(r#""session_id":"session-orphan""#));
}

#[test]
fn failed_compensation_of_invalid_offer_is_never_reported_as_clean() {
    let malformed =
        r#"{"id":"stream-orphan","session_id":"session-orphan","offer":{"type":"offer","sdp":""}}"#;
    let (endpoint, captured) = serve(vec![
        ("200 OK", legacy_agent_body()),
        ("201 Created", malformed.to_owned()),
        ("503 Service Unavailable", "{}".to_owned()),
    ]);
    let error = adapter(endpoint)
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    let _ = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    let _ = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert!(
        captured
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .starts_with("DELETE /agents/agent-7/streams/stream-orphan ")
    );
}

#[test]
fn did_v2_echo_local_stop_does_not_claim_remote_session_stop() {
    use std::sync::Arc;

    let (endpoint, captured) = serve(vec![("204 No Content", String::new())]);
    let backend = Arc::new(MockEchoBackend::default());
    let provider = adapter(endpoint).with_echo_backend(backend.clone());
    let probe = Probe(AtomicBool::new(false));
    provider
        .echo_sessions
        .open_session(
            backend.as_ref(),
            "echo-session-1",
            "wss://livekit.example.test/room/agent-echo",
            "server-ONLY-echo-token",
            &probe,
        )
        .unwrap();
    let session = RealtimeAvatarSession {
        provider_resource_id: "echo-session-1".to_owned(),
        provider_session_id: "echo-session-1".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };

    let error = provider.close_session(&session).unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    assert!(!error.retryable);
    assert_eq!(
        *backend.calls.lock().unwrap(),
        vec!["open".to_owned(), "stop".to_owned()]
    );
    assert!(!provider.echo_sessions.contains("echo-session-1").unwrap());
    // Local Echo STOP must not be followed by an invented V2 DELETE request.
    assert!(captured.try_recv().is_err());
}

#[test]
fn did_v2_opt_in_exact_delete_204_does_not_prove_remote_rtp_stop() {
    let (endpoint, captured) = serve(vec![("204 No Content", String::new())]);
    let provider = DidAgentStreamsAvatar::new(
        DidAgentStreamsConfig::new(endpoint, "secret-key", "agent-7").with_v2_delete_on_close(true),
    )
    .unwrap();
    let session = RealtimeAvatarSession {
        provider_resource_id: "session-delete-test".to_owned(),
        provider_session_id: "session-delete-test".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };

    // A DELETE receipt can acknowledge session data removal, but it is NOT
    // independently measured cessation of both remote audio/video tracks.
    let error = provider.close_session(&session).unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    assert!(!error.retryable);
    let request = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert!(request.starts_with("DELETE /v2/agents/sessions/session-delete-test HTTP/1.1"));
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: basic secret-key")
    );
    assert!(!request.contains("viewer-token"));
}

#[test]
fn did_v2_opt_in_404_cannot_claim_idempotent_stop() {
    let (endpoint, captured) = serve(vec![("404 Not Found", String::new())]);
    let provider = DidAgentStreamsAvatar::new(
        DidAgentStreamsConfig::new(endpoint, "secret-key", "agent-7").with_v2_delete_on_close(true),
    )
    .unwrap();
    let session = RealtimeAvatarSession {
        provider_resource_id: "session-unknown".to_owned(),
        provider_session_id: "session-unknown".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };

    // A 404 after a lost 204 reply may be ambiguous: no inferred success.
    let error = provider.close_session(&session).unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    assert!(!error.retryable);
    let request = captured
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert!(request.starts_with("DELETE /v2/agents/sessions/session-unknown HTTP/1.1"));
}

#[test]
fn did_v2_opt_in_delete_refuses_mismatched_session_identity_without_network_io() {
    let (endpoint, captured) = serve(vec![("204 No Content", String::new())]);
    let provider = DidAgentStreamsAvatar::new(
        DidAgentStreamsConfig::new(endpoint, "secret-key", "agent-7").with_v2_delete_on_close(true),
    )
    .unwrap();
    let session = RealtimeAvatarSession {
        provider_resource_id: "resource-other".to_owned(),
        provider_session_id: "session-delete-test".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };
    let error = provider.close_session(&session).unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
    assert!(captured.try_recv().is_err());
}

#[test]
fn ambiguous_v2_create_timeout_is_not_marked_retryable() {
    use std::sync::Arc;
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (tx, captured) = mpsc::channel();
    thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        tx.send(read_request(&mut first)).unwrap();
        let body = expressive_agent_body();
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        first.write_all(headers.as_bytes()).unwrap();
        first.write_all(body.as_bytes()).unwrap();

        let (mut second, _) = listener.accept().unwrap();
        tx.send(read_request(&mut second)).unwrap();
        thread::sleep(Duration::from_millis(300));
        let late = r#"{"id":"echo-created-after-timeout","session_url":"wss://livekit.example.test/room/agent-echo","session_token":"viewer-token","echo_token":"server-ONLY-echo-token"}"#;
        let headers = format!(
            "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            late.len()
        );
        let _ = second.write_all(headers.as_bytes());
        let _ = second.write_all(late.as_bytes());
    });

    let provider = DidAgentStreamsAvatar::new(
        DidAgentStreamsConfig::new(endpoint, "secret-key", "agent-7")
            .with_timeout(Duration::from_millis(100)),
    )
    .unwrap()
    .with_echo_backend(Arc::new(MockEchoBackend::default()));

    let error = provider
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Timeout);
    assert!(!error.retryable);
    let _ = captured.recv_timeout(Duration::from_secs(3)).unwrap();
    let _ = captured.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(captured.try_recv().is_err());
}

#[test]
fn ambiguous_v2_create_server_failure_is_not_marked_retryable() {
    use std::sync::Arc;

    let (endpoint, captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("503 Service Unavailable", "{}".to_owned()),
    ]);
    let provider = adapter(endpoint).with_echo_backend(Arc::new(MockEchoBackend::default()));
    let error = provider
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Unavailable);
    assert!(!error.retryable);
    let _ = captured.recv().unwrap();
    let _ = captured.recv().unwrap();
    assert!(captured.try_recv().is_err());
}

#[test]
fn concurrent_echo_close_stops_each_sender_once() {
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    struct SlowStop {
        stops: std::sync::atomic::AtomicUsize,
    }
    impl DidEchoBackend for SlowStop {
        fn open(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            Ok(())
        }
        fn speak(&self, _: &str, _: &str, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Err(unavailable())
        }
        fn stop(&self, _: &str) -> Result<(), ProviderError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(30));
            Ok(())
        }
    }

    let registry = Arc::new(DidEchoRegistry::default());
    let backend = Arc::new(SlowStop {
        stops: std::sync::atomic::AtomicUsize::new(0),
    });
    registry.insert("same-sender").unwrap();
    let barrier = Arc::new(Barrier::new(9));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let registry = Arc::clone(&registry);
            let backend = Arc::clone(&backend);
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                registry
                    .close_session(backend.as_ref(), "same-sender")
                    .unwrap();
            })
        })
        .collect();
    barrier.wait();
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(backend.stops.load(Ordering::SeqCst), 1);
    assert!(!registry.contains("same-sender").unwrap());
}

#[test]
fn blocked_echo_stop_does_not_block_another_sender() {
    use std::sync::Arc;
    use std::time::Duration;

    struct BlockingStop {
        started: mpsc::Sender<()>,
        release: std::sync::Mutex<mpsc::Receiver<()>>,
    }
    impl DidEchoBackend for BlockingStop {
        fn open(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            Ok(())
        }
        fn speak(&self, _: &str, _: &str, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Err(unavailable())
        }
        fn stop(&self, id: &str) -> Result<(), ProviderError> {
            if id == "blocked" {
                self.started.send(()).unwrap();
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
            }
            Ok(())
        }
    }

    let registry = Arc::new(DidEchoRegistry::default());
    registry.insert("blocked").unwrap();
    registry.insert("independent").unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let backend = Arc::new(BlockingStop {
        started: started_tx,
        release: std::sync::Mutex::new(release_rx),
    });
    let blocked_registry = Arc::clone(&registry);
    let blocked_backend = Arc::clone(&backend);
    let blocked =
        thread::spawn(move || blocked_registry.close_session(blocked_backend.as_ref(), "blocked"));
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let independent_registry = Arc::clone(&registry);
    let independent_backend = Arc::clone(&backend);
    let (done_tx, done_rx) = mpsc::channel();
    let independent = thread::spawn(move || {
        let result =
            independent_registry.close_session(independent_backend.as_ref(), "independent");
        done_tx.send(result).unwrap();
    });
    let independent_result = done_rx.recv_timeout(Duration::from_secs(2));
    release_tx.send(()).unwrap();
    blocked.join().unwrap().unwrap();
    independent.join().unwrap();
    independent_result
        .expect("independent STOP blocked by unrelated sender")
        .unwrap();
    assert!(!registry.contains("blocked").unwrap());
    assert!(!registry.contains("independent").unwrap());
}

#[test]
fn echo_interrupt_cannot_overtake_in_flight_final_stop() {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct StopFenceBackend {
        started: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        interrupts: std::sync::atomic::AtomicUsize,
    }
    impl DidEchoBackend for StopFenceBackend {
        fn open(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            Ok(())
        }
        fn speak(&self, _: &str, _: &str, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Err(unavailable())
        }
        fn stop(&self, _: &str) -> Result<(), ProviderError> {
            self.started.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Ok(())
        }
        fn interrupt(&self, _: &str) -> Result<(), ProviderError> {
            self.interrupts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let registry = Arc::new(DidEchoRegistry::default());
    registry.insert("revoked-sender").unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let backend = Arc::new(StopFenceBackend {
        started: started_tx,
        release: Mutex::new(release_rx),
        interrupts: std::sync::atomic::AtomicUsize::new(0),
    });
    let stop_registry = Arc::clone(&registry);
    let stop_backend = Arc::clone(&backend);
    let stopper =
        thread::spawn(move || stop_registry.close_session(stop_backend.as_ref(), "revoked-sender"));
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let interrupt_registry = Arc::clone(&registry);
    let interrupt_backend = Arc::clone(&backend);
    let (done_tx, done_rx) = mpsc::channel();
    let interrupter = thread::spawn(move || {
        done_tx
            .send(
                interrupt_registry
                    .interrupt_session(Some(interrupt_backend.as_ref()), "revoked-sender"),
            )
            .unwrap();
    });
    // While STOP is in flight, interrupt must not be delivered to the sender.
    assert!(done_rx.recv_timeout(Duration::from_millis(80)).is_err());
    assert_eq!(backend.interrupts.load(Ordering::SeqCst), 0);
    release_tx.send(()).unwrap();
    stopper.join().unwrap().unwrap();
    interrupter.join().unwrap();
    assert_eq!(
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap_err()
            .kind,
        ProviderErrorKind::Unavailable
    );
    assert_eq!(backend.interrupts.load(Ordering::SeqCst), 0);
}

#[test]
fn echo_stop_waits_for_in_flight_private_open_before_forgetting_sender() {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct DelayedOpen {
        started: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        stops: std::sync::atomic::AtomicUsize,
    }
    impl DidEchoBackend for DelayedOpen {
        fn open(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            self.started.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Ok(())
        }
        fn speak(&self, _: &str, _: &str, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Err(unavailable())
        }
        fn stop(&self, _: &str) -> Result<(), ProviderError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let registry = Arc::new(DidEchoRegistry::default());
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let backend = Arc::new(DelayedOpen {
        started: started_tx,
        release: Mutex::new(release_rx),
        stops: std::sync::atomic::AtomicUsize::new(0),
    });
    let opening_registry = Arc::clone(&registry);
    let opening_backend = Arc::clone(&backend);
    let opening = thread::spawn(move || {
        opening_registry.open_session(
            opening_backend.as_ref(),
            "opening-sender",
            "wss://livekit.example.test",
            "private-token",
            &Probe(AtomicBool::new(false)),
        )
    });
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let closing_registry = Arc::clone(&registry);
    let closing_backend = Arc::clone(&backend);
    let (done_tx, done_rx) = mpsc::channel();
    let closing = thread::spawn(move || {
        done_tx
            .send(closing_registry.close_session(closing_backend.as_ref(), "opening-sender"))
            .unwrap();
    });
    assert!(done_rx.recv_timeout(Duration::from_millis(80)).is_err());
    assert_eq!(backend.stops.load(Ordering::SeqCst), 0);
    release_tx.send(()).unwrap();
    opening.join().unwrap().unwrap();
    closing.join().unwrap();
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert_eq!(backend.stops.load(Ordering::SeqCst), 1);
    assert!(!registry.contains("opening-sender").unwrap());
}

#[test]
fn echo_pcm_open_revoked_by_backend_aborts_stream_and_denies_handoff() {
    use std::sync::Arc;

    struct SharedProbe(Arc<AtomicBool>);
    impl CancellationProbe for SharedProbe {
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct PendingStream(Arc<AtomicBool>);
    impl RealtimeAvatarPcmStream for PendingStream {
        fn push_pcm(&mut self, _: &[u8], _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Ok(())
        }

        fn finish(&mut self, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Ok(())
        }

        fn abort(&mut self) -> Result<(), ProviderError> {
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    struct RevokingBackend {
        revoked: Arc<AtomicBool>,
        aborted: Arc<AtomicBool>,
    }
    impl DidEchoBackend for RevokingBackend {
        fn open(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            Ok(())
        }

        fn speak(&self, _: &str, _: &str, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Ok(())
        }

        fn stop(&self, _: &str) -> Result<(), ProviderError> {
            Ok(())
        }

        fn open_pcm_stream(
            &self,
            _: &str,
            _: u32,
            _: u16,
            _: &dyn CancellationProbe,
        ) -> Result<Box<dyn RealtimeAvatarPcmStream>, ProviderError> {
            self.revoked.store(true, Ordering::SeqCst);
            Ok(Box::new(PendingStream(Arc::clone(&self.aborted))))
        }
    }

    let revoked = Arc::new(AtomicBool::new(false));
    let aborted = Arc::new(AtomicBool::new(false));
    let backend = Arc::new(RevokingBackend {
        revoked: Arc::clone(&revoked),
        aborted: Arc::clone(&aborted),
    });
    let provider = adapter("http://127.0.0.1:1".to_owned()).with_echo_backend(backend);
    provider.echo_sessions.insert("echo-session-1").unwrap();
    let session = RealtimeAvatarSession {
        provider_resource_id: "echo-session-1".to_owned(),
        provider_session_id: "echo-session-1".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };
    let probe = SharedProbe(Arc::clone(&revoked));
    let error = match provider.open_pcm_stream(&session, 24000, 1, &probe) {
        Ok(_) => panic!("revoked private stream must never be returned"),
        Err(error) => error,
    };
    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
    assert!(aborted.load(Ordering::SeqCst));
}

#[test]
fn echo_one_shot_pcm_revoked_inside_backend_never_reports_success() {
    use std::sync::Arc;

    struct RevokingPcmBackend {
        revoked: Arc<AtomicBool>,
    }
    impl DidEchoBackend for RevokingPcmBackend {
        fn open(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            Ok(())
        }
        fn speak(&self, _: &str, _: &str, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Ok(())
        }
        fn speak_pcm(
            &self,
            _: &str,
            _: &[u8],
            _: u32,
            _: u16,
            _: &dyn CancellationProbe,
        ) -> Result<(), ProviderError> {
            self.revoked.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn stop(&self, _: &str) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    struct SharedProbe(Arc<AtomicBool>);
    impl CancellationProbe for SharedProbe {
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    let revoked = Arc::new(AtomicBool::new(false));
    let provider =
        adapter("http://127.0.0.1:1".to_owned()).with_echo_backend(Arc::new(RevokingPcmBackend {
            revoked: Arc::clone(&revoked),
        }));
    provider.echo_sessions.insert("pcm-one-shot").unwrap();
    let session = RealtimeAvatarSession {
        provider_resource_id: "pcm-one-shot".to_owned(),
        provider_session_id: "pcm-one-shot".to_owned(),
        transport: RealtimeAvatarTransport::LiveKit {
            server_url: "wss://livekit.example.test".to_owned(),
            token: "viewer-token".to_owned(),
        },
    };
    let error = provider
        .speak_pcm(&session, &[0, 0], 16_000, 1, &SharedProbe(revoked))
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
}

#[test]
fn echo_pcm_stream_rechecks_stop_and_cancel_after_backend_write() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    struct Probe(Arc<AtomicBool>);
    impl CancellationProbe for Probe {
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct RacingStream {
        registry: Arc<DidEchoRegistry>,
        revoked: Arc<AtomicBool>,
        aborts: Arc<AtomicUsize>,
        cancel_during_write: bool,
    }
    impl RealtimeAvatarPcmStream for RacingStream {
        fn push_pcm(&mut self, _: &[u8], _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            if self.cancel_during_write {
                self.revoked.store(true, Ordering::SeqCst);
            } else {
                self.registry.remove("pcm-race").unwrap();
            }
            Ok(())
        }

        fn finish(&mut self, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            self.registry.remove("pcm-race").unwrap();
            Ok(())
        }

        fn abort(&mut self) -> Result<(), ProviderError> {
            self.aborts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    for cancel_during_write in [false, true] {
        let registry = Arc::new(DidEchoRegistry::default());
        registry.insert("pcm-race").unwrap();
        let revoked = Arc::new(AtomicBool::new(false));
        let aborts = Arc::new(AtomicUsize::new(0));
        let mut stream = RevocableEchoPcmStream {
            inner: Box::new(RacingStream {
                registry: Arc::clone(&registry),
                revoked: Arc::clone(&revoked),
                aborts: Arc::clone(&aborts),
                cancel_during_write,
            }),
            sessions: Arc::clone(&registry),
            session_id: "pcm-race".to_owned(),
            terminated: false,
        };
        let probe = Probe(revoked);
        let error = stream.push_pcm(&[0, 0], &probe).unwrap_err();
        assert_eq!(
            error.kind,
            if cancel_during_write {
                ProviderErrorKind::Cancelled
            } else {
                ProviderErrorKind::PolicyDenied
            }
        );
        assert_eq!(aborts.load(Ordering::SeqCst), 1);
        assert!(stream.push_pcm(&[0, 0], &probe).is_err());
    }

    let registry = Arc::new(DidEchoRegistry::default());
    registry.insert("pcm-race").unwrap();
    let revoked = Arc::new(AtomicBool::new(false));
    let aborts = Arc::new(AtomicUsize::new(0));
    let mut stream = RevocableEchoPcmStream {
        inner: Box::new(RacingStream {
            registry: Arc::clone(&registry),
            revoked: Arc::clone(&revoked),
            aborts: Arc::clone(&aborts),
            cancel_during_write: false,
        }),
        sessions: registry,
        session_id: "pcm-race".to_owned(),
        terminated: false,
    };
    let error = stream.finish(&Probe(revoked)).unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
    assert_eq!(aborts.load(Ordering::SeqCst), 1);
}

#[test]
fn echo_pcm_backend_failure_fences_the_same_utterance() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    struct Active;
    impl CancellationProbe for Active {
        fn is_cancelled(&self) -> bool {
            false
        }
    }

    struct FailingStream(Arc<AtomicUsize>);
    impl RealtimeAvatarPcmStream for FailingStream {
        fn push_pcm(&mut self, _: &[u8], _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Err(super::unavailable())
        }

        fn finish(&mut self, _: &dyn CancellationProbe) -> Result<(), ProviderError> {
            Err(super::unavailable())
        }

        fn abort(&mut self) -> Result<(), ProviderError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    for finish in [false, true] {
        let registry = Arc::new(DidEchoRegistry::default());
        registry.insert("pcm-failed").unwrap();
        let aborts = Arc::new(AtomicUsize::new(0));
        let mut stream = RevocableEchoPcmStream {
            inner: Box::new(FailingStream(Arc::clone(&aborts))),
            sessions: registry,
            session_id: "pcm-failed".to_owned(),
            terminated: false,
        };
        let result = if finish {
            stream.finish(&Active)
        } else {
            stream.push_pcm(&[0, 0], &Active)
        };
        assert!(result.is_err());
        assert_eq!(aborts.load(Ordering::SeqCst), 1);
        assert!(stream.push_pcm(&[0, 0], &Active).is_err());
        assert!(stream.finish(&Active).is_err());
        assert_eq!(aborts.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn malformed_v2_grant_retains_identity_and_compensates_without_opening_echo() {
    let (endpoint, captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("201 Created", r#"{"id":"malformed-v2"}"#.to_owned()),
        ("204 No Content", String::new()),
    ]);
    let backend = Arc::new(MockEchoBackend::default());
    let provider = DidAgentStreamsAvatar::new(
        DidAgentStreamsConfig::new(endpoint, "secret-key", "agent-7").with_v2_delete_on_close(true),
    )
    .unwrap()
    .with_echo_backend(backend.clone());
    let error = provider
        .create_session(&Probe(AtomicBool::new(false)))
        .unwrap_err();
    assert!(!error.retryable);
    assert!(backend.calls.lock().unwrap().is_empty());
    assert!(
        provider
            .echo_sessions
            .delete_acknowledged("malformed-v2")
            .unwrap()
    );
    assert!(captured.recv().unwrap().starts_with("GET "));
    assert!(captured.recv().unwrap().starts_with("POST "));
    assert!(
        captured
            .recv()
            .unwrap()
            .starts_with("DELETE /v2/agents/sessions/malformed-v2 HTTP/1.1")
    );
}

#[test]
fn ambiguous_v2_allocation_fences_next_create_on_same_adapter() {
    let (endpoint, captured) = serve(vec![
        ("200 OK", expressive_agent_body()),
        ("503 Service Unavailable", "{}".to_owned()),
        ("200 OK", expressive_agent_body()),
    ]);
    let provider = adapter(endpoint).with_echo_backend(Arc::new(MockEchoBackend::default()));
    let probe = Probe(AtomicBool::new(false));
    assert!(!provider.create_session(&probe).unwrap_err().retryable);
    assert!(!provider.create_session(&probe).unwrap_err().retryable);
    assert!(captured.recv().unwrap().starts_with("GET "));
    assert!(captured.recv().unwrap().starts_with("POST "));
    assert!(captured.recv().unwrap().starts_with("GET "));
    assert!(captured.try_recv().is_err());
}
