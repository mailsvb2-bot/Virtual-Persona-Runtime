//! H3 delivery uses the existing session revocation gate and TCP relay.
use super::{AppState, Ordering, relay_revocable_response, rewrite_request, write_error};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use vpr_runtime::CancellableTcpWriter;

const H3_RESPONSE_TIMEOUT: Duration = Duration::from_secs(420);

pub(super) fn relay(mut stream: TcpStream, upstream: SocketAddr, raw: &[u8], state: &AppState) {
    let Some(sequence) = request_sequence(raw) else {
        write_error(&mut stream, 400, "INVALID_INPUT");
        return;
    };
    let Ok(forwarded) = rewrite_request(raw, None) else {
        write_error(&mut stream, 400, "BAD_REQUEST");
        return;
    };
    let registered = state.session_revocation.lock();
    if state.active_session_sequence.load(Ordering::Acquire) != sequence
        || state.session_end_requested.load(Ordering::Acquire)
    {
        write_error(&mut stream, 409, "INVALID_STATE_TRANSITION");
        return;
    }
    let Some(revoker) = registered.as_ref() else {
        write_error(&mut stream, 409, "INVALID_STATE_TRANSITION");
        return;
    };
    let Ok((mut writer, cancellation)) = CancellableTcpWriter::new(stream, H3_RESPONSE_TIMEOUT)
    else {
        return;
    };
    let Ok(_registration) = revoker.register_tcp_response_writer(cancellation.clone()) else {
        cancellation.revoke();
        return;
    };
    drop(registered);
    if relay_revocable_response(
        upstream,
        &forwarded,
        &mut writer,
        &cancellation,
        H3_RESPONSE_TIMEOUT,
        vpr_integration::MAX_NATIVE_CLIP_BYTES,
    )
    .is_err()
    {
        cancellation.revoke();
    }
}

fn request_sequence(raw: &[u8]) -> Option<u64> {
    let end = raw.windows(4).position(|bytes| bytes == b"\r\n\r\n")?;
    let header = std::str::from_utf8(&raw[..end]).ok()?;
    let mut values = header.lines().filter_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case("X-VPR-Session-Sequence")
            .then_some(value.trim())
    });
    let sequence = values.next()?.parse::<u64>().ok()?;
    (sequence > 0 && values.next().is_none()).then_some(sequence)
}

#[cfg(test)]
mod tests {
    use super::request_sequence;

    #[test]
    fn native_delivery_requires_exact_unambiguous_session_generation() {
        let request = b"POST /api/h3/preview HTTP/1.1\r\nX-VPR-Session-Sequence: 4\r\n\r\n{}";
        assert_eq!(request_sequence(request), Some(4));
        for invalid in [
            b"POST / HTTP/1.1\r\n\r\nX-VPR-Session-Sequence: 4".as_slice(),
            b"POST / HTTP/1.1\r\nX-VPR-Session-Sequence: 0\r\n\r\n".as_slice(),
            b"POST / HTTP/1.1\r\nX-VPR-Session-Sequence: 4\r\nx-vpr-session-sequence: 5\r\n\r\n"
                .as_slice(),
        ] {
            assert_eq!(request_sequence(invalid), None);
        }
    }
}
