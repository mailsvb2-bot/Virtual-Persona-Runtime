use super::OperationWorkerAvatar;
use crate::operation_client::RemoteOperationClient;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use vpr_integration::{CancellationProbe, RealtimeAvatarPort};

struct ActiveTurn;
impl CancellationProbe for ActiveTurn {
    fn is_cancelled(&self) -> bool {
        false
    }
}

fn read_request_line(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set bounded test socket timeout");
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        let count = stream.read(&mut chunk).expect("read test HTTP request");
        assert_ne!(count, 0, "HTTP request ended before headers");
        bytes.extend_from_slice(&chunk[..count]);
        if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        assert!(bytes.len() <= 16_384, "test request headers exceeded bound");
    }
    String::from_utf8(bytes)
        .expect("HTTP request is ASCII")
        .lines()
        .next()
        .expect("HTTP request line")
        .to_owned()
}

fn write_response(stream: &mut TcpStream, status: &str, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("write test HTTP response");
}

#[test]
fn unavailable_persona_renderer_blocks_worker_create_for_existing_invites() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback test worker");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let address = listener.local_addr().expect("test worker address");
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(2);
        let (mut first, _) = loop {
            match listener.accept() {
                Ok(accepted) => break accepted,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "worker readiness request not received"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept readiness request: {error}"),
            }
        };
        let mut requests = vec![read_request_line(&mut first)];
        write_response(
            &mut first,
            "503 Service Unavailable",
            r#"{"ready":false,"persona_video_ready":false}"#,
        );
        drop(first);

        // Observe briefly for a forbidden follow-up PUT. A correct client
        // stops after the renderer-readiness denial and never allocates.
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    requests.push(read_request_line(&mut stream));
                    write_response(&mut stream, "409 Conflict", r#"{"error":"denied"}"#);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept follow-up request: {error}"),
            }
        }
        requests
    });

    let client = RemoteOperationClient::new(
        &format!("http://{address}"),
        "test-secret",
        Duration::from_secs(2),
    )
    .expect("build loopback worker client");
    let avatar = OperationWorkerAvatar::new(client, "existing-invite".to_owned(), 1)
        .expect("build canonical worker avatar");
    assert!(
        avatar.create_session(&ActiveTurn).is_err(),
        "renderer-unready worker must deny visitor CREATE",
    );
    assert_eq!(
        server.join().expect("worker test thread"),
        vec!["GET /v1/avatar/readiness HTTP/1.1"],
        "renderer denial must prevent the follow-up media CREATE",
    );
}

#[test]
fn close_session_delegates_to_the_registered_remote_stop_owner() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use vpr_integration::{
        RealtimeAvatarSession, RealtimeAvatarTransport, WebRtcSessionDescription,
    };

    let calls = Arc::new(AtomicUsize::new(0));
    let stop_calls = Arc::clone(&calls);
    let client = RemoteOperationClient::new(
        "http://127.0.0.1:1",
        "worker-secret",
        Duration::from_millis(100),
    )
    .unwrap();
    let avatar = OperationWorkerAvatar::with_remote_owner(
        client,
        "operation-1".to_owned(),
        1,
        |session_id| {
            assert_eq!(session_id, "media-1");
            Ok(())
        },
        move || {
            stop_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    )
    .unwrap();
    *avatar.created_session.lock().unwrap() = Some("media-1".to_owned());
    let session = RealtimeAvatarSession {
        provider_resource_id: "operation-1".to_owned(),
        provider_session_id: "media-1".to_owned(),
        transport: RealtimeAvatarTransport::WebRtc {
            offer: WebRtcSessionDescription {
                kind: "offer".to_owned(),
                sdp: "offer-sdp".to_owned(),
            },
            ice_servers: Vec::new(),
        },
    };

    avatar.close_session(&session).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn canonical_tts_pcm_resamples_to_bounded_worker_frames() {
    let samples: Vec<u8> = (0..24_000)
        .flat_map(|index| {
            i16::try_from(index)
                .expect("test sample fits i16")
                .to_le_bytes()
        })
        .collect();
    let result = OperationWorkerAvatar::normalize_pcm(&samples, 24_000, 1).unwrap();
    assert_eq!(result.len(), 32_000);
    assert!(result.iter().any(|byte| *byte != 0));
    assert!(OperationWorkerAvatar::normalize_pcm(&samples, 24_000, 2).is_err());
}
