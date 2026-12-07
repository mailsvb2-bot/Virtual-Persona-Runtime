use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use tungstenite::client::IntoClientRequest;
use tungstenite::handshake::HandshakeError;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};
use vpr_integration::{
    CancellationProbe, MAX_PROVIDER_STREAM_LINE_BYTES, ProviderError, ProviderErrorKind,
    SttAudioStream, SttStreamEvent, SttStreamRequest, Transcript, UsageEvidence, UsageUnit,
};

use crate::{
    DeepgramSttConfig, cancelled, invalid_response, map_status, normalize_deepgram_language,
};

const IO_POLL_TIMEOUT: Duration = Duration::from_millis(100);
const IO_WRITE_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) fn open(
    config: &DeepgramSttConfig,
    request: &SttStreamRequest,
    cancellation: &dyn CancellationProbe,
) -> Result<Box<dyn SttAudioStream>, ProviderError> {
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    if !request.is_well_formed() {
        return Err(invalid_response());
    }

    let maximum_audio_millis = match cancellation.financial_dispatch_limit() {
        None => None,
        Some(vpr_integration::FinancialDispatchLimit::SttAudioMillis(maximum))
            if crate::fits_audio_limit(0, request.sample_rate_hz, request.channels, maximum) =>
        {
            Some(maximum)
        }
        Some(_) => return Err(invalid_response()),
    };
    let mut url = streaming_url(config, request)?;
    if let Some(operation_id) = cancellation.accounting_operation_id() {
        url.query_pairs_mut().append_pair("tag", operation_id);
    }
    let mut websocket_request = url
        .as_str()
        .into_client_request()
        .map_err(|_| invalid_response())?;
    websocket_request.headers_mut().insert(
        "Authorization",
        format!("Token {}", config.api_key)
            .parse()
            .map_err(|_| invalid_response())?,
    );

    // A provider handshake is not allowed to redirect the Authorization
    // header to a different endpoint. Bound frames before allocation too.
    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = Some(MAX_PROVIDER_STREAM_LINE_BYTES);
    ws_config.max_frame_size = Some(MAX_PROVIDER_STREAM_LINE_BYTES);
    let (mut socket, _response) =
        connect_live_bounded(websocket_request, ws_config, config.timeout, cancellation)?;
    set_io_timeouts(socket.get_mut(), config.timeout)?;
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }

    Ok(Box::new(DeepgramLiveStream {
        socket,
        request: request.clone(),
        response_timeout: config.timeout,
        input_bytes: 0,
        maximum_audio_millis,
        input_finished: false,
        completed: false,
    }))
}

/// The upstream tungstenite blocking connector has no TCP or WebSocket
/// handshake deadline. In particular a peer can accept TCP and never send
/// the HTTP 101 response, preventing owner revoke from completing.
fn connect_live_bounded(
    request: tungstenite::handshake::client::Request,
    ws_config: WebSocketConfig,
    timeout: Duration,
    cancellation: &dyn CancellationProbe,
) -> Result<
    (
        WebSocket<MaybeTlsStream<TcpStream>>,
        tungstenite::handshake::client::Response,
    ),
    ProviderError,
> {
    if timeout.is_zero() {
        return Err(invalid_response());
    }
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    let uri = request.uri();
    let host = uri.host().ok_or_else(invalid_response)?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
        Some("wss") => 443,
        Some("ws") => 80,
        _ => return Err(invalid_response()),
    });
    let deadline = Instant::now() + timeout;
    // Resolution is still OS-controlled; TCP and TLS/HTTP handshake are
    // bounded independently. Do not follow redirects with Authorization.
    let addresses = (host, port).to_socket_addrs().map_err(|_| unavailable())?;
    let mut tcp = None;
    for address in addresses {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(provider_timeout());
        }
        if let Ok(stream) = TcpStream::connect_timeout(&address, remaining) {
            tcp = Some(stream);
            break;
        }
    }
    let tcp = tcp.ok_or_else(|| {
        if deadline <= Instant::now() {
            provider_timeout()
        } else {
            unavailable()
        }
    })?;
    tcp.set_nodelay(true).map_err(|_| unavailable())?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(provider_timeout());
    }
    tcp.set_read_timeout(Some(remaining))
        .map_err(|_| unavailable())?;
    tcp.set_write_timeout(Some(remaining))
        .map_err(|_| unavailable())?;
    let watchdog_socket = tcp.try_clone().map_err(|_| unavailable())?;
    let done = AtomicBool::new(false);
    // 0 = still active, 1 = cancelled, 2 = timed out.
    let stopped = AtomicU8::new(0);
    let outcome = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if cancellation.is_cancelled() {
                    stopped.store(1, Ordering::Release);
                    let _ = watchdog_socket.shutdown(Shutdown::Both);
                    break;
                }
                if Instant::now() >= deadline {
                    stopped.store(2, Ordering::Release);
                    let _ = watchdog_socket.shutdown(Shutdown::Both);
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let result = tungstenite::client_tls_with_config(request, tcp, Some(ws_config), None);
        done.store(true, Ordering::Release);
        let _ = watcher.join();
        result
    });
    if cancellation.is_cancelled() || stopped.load(Ordering::Acquire) == 1 {
        return Err(cancelled());
    }
    if stopped.load(Ordering::Acquire) == 2 || Instant::now() >= deadline {
        return Err(provider_timeout());
    }
    outcome.map_err(|error| match error {
        HandshakeError::Failure(error) => map_websocket_error(error),
        HandshakeError::Interrupted(_) => unavailable(),
    })
}

fn provider_timeout() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::Timeout,
        retryable: true,
    }
}

struct DeepgramLiveStream {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    request: SttStreamRequest,
    response_timeout: Duration,
    input_bytes: u64,
    maximum_audio_millis: Option<u64>,
    input_finished: bool,
    completed: bool,
}

impl SttAudioStream for DeepgramLiveStream {
    fn push_audio(
        &mut self,
        pcm: &[u8],
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        self.ensure_active(cancellation)?;
        if self.input_finished || !self.request.is_well_formed_chunk(pcm) {
            return Err(invalid_response());
        }
        let prospective = self
            .input_bytes
            .checked_add(u64::try_from(pcm.len()).map_err(|_| invalid_response())?)
            .ok_or_else(invalid_response)?;
        if self.maximum_audio_millis.is_some_and(|maximum| {
            !crate::fits_audio_limit(
                prospective,
                self.request.sample_rate_hz,
                self.request.channels,
                maximum,
            )
        }) {
            return Err(invalid_response());
        }
        // Count attempted bytes before sending: an ambiguous write must
        // never allow the same reserved capacity to be reused.
        self.input_bytes = prospective;
        self.socket
            .send(Message::Binary(pcm.to_vec().into()))
            .map_err(map_websocket_error)?;
        self.ensure_active(cancellation)?;
        Ok(())
    }

    fn finish_input(&mut self, cancellation: &dyn CancellationProbe) -> Result<(), ProviderError> {
        self.ensure_active(cancellation)?;
        if self.input_finished {
            return Ok(());
        }
        self.socket
            .send(Message::Text(r#"{"type":"CloseStream"}"#.into()))
            .map_err(map_websocket_error)?;
        self.ensure_active(cancellation)?;
        self.input_finished = true;
        Ok(())
    }

    fn next_event(
        &mut self,
        cancellation: &dyn CancellationProbe,
    ) -> Result<Option<SttStreamEvent>, ProviderError> {
        let started = Instant::now();
        loop {
            self.ensure_active(cancellation)?;
            if started.elapsed() >= self.response_timeout {
                return Err(ProviderError {
                    kind: ProviderErrorKind::Timeout,
                    retryable: true,
                });
            }
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    self.ensure_active(cancellation)?;
                    if let Some(event) = parse_event(&text, self.request.locale_hint.as_deref())? {
                        self.ensure_active(cancellation)?;
                        return Ok(Some(event));
                    }
                }
                Ok(Message::Ping(payload)) => {
                    self.socket
                        .send(Message::Pong(payload))
                        .map_err(map_websocket_error)?;
                }
                Ok(Message::Pong(_) | Message::Binary(_) | Message::Frame(_)) => {}
                Ok(Message::Close(_)) => {
                    self.ensure_active(cancellation)?;
                    self.completed = true;
                    return Ok(None);
                }
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if cancellation.is_cancelled() {
                        return Err(cancelled());
                    }
                }
                Err(error) => return Err(map_websocket_error(error)),
            }
        }
    }

    fn usage(&self) -> UsageEvidence {
        UsageEvidence {
            input_units: input_duration_millis(&self.request, self.input_bytes),
            input_unit: Some(UsageUnit::AudioMillisecond),
            ..UsageEvidence::default()
        }
    }
}

impl DeepgramLiveStream {
    fn ensure_active(&self, cancellation: &dyn CancellationProbe) -> Result<(), ProviderError> {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        if self.completed {
            return Err(ProviderError {
                kind: ProviderErrorKind::Unavailable,
                retryable: false,
            });
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct LiveMessage {
    #[serde(rename = "type")]
    message_type: Option<String>,
    #[serde(default)]
    is_final: bool,
    channel: Option<LiveChannel>,
}

#[derive(Deserialize)]
struct LiveChannel {
    alternatives: Vec<LiveAlternative>,
}

#[derive(Deserialize)]
struct LiveAlternative {
    transcript: String,
}

fn parse_event(
    text: &str,
    locale_hint: Option<&str>,
) -> Result<Option<SttStreamEvent>, ProviderError> {
    let message: LiveMessage = serde_json::from_str(text).map_err(|_| invalid_response())?;
    match message.message_type.as_deref() {
        Some("Results") | None => {}

        Some("Error") => return Err(invalid_response()),
        Some(_) => return Ok(None),
    }
    let Some(channel) = message.channel else {
        return Ok(None);
    };
    let Some(alternative) = channel.alternatives.first() else {
        return Ok(None);
    };
    if alternative.transcript.trim().is_empty() {
        return Ok(None);
    }
    let transcript = Transcript {
        text: alternative.transcript.clone(),
        locale: locale_hint
            .map_or("und", normalize_deepgram_language)
            .to_owned(),
    };
    Ok(Some(if message.is_final {
        SttStreamEvent::Final(transcript)
    } else {
        SttStreamEvent::Interim(transcript)
    }))
}

fn streaming_url(
    config: &DeepgramSttConfig,
    request: &SttStreamRequest,
) -> Result<reqwest::Url, ProviderError> {
    let mut url = reqwest::Url::parse(&config.endpoint).map_err(|_| invalid_response())?;
    match url.scheme() {
        "https" => {
            url.set_scheme("wss").map_err(|()| invalid_response())?;
        }
        "http" if is_loopback(&url) => {
            url.set_scheme("ws").map_err(|()| invalid_response())?;
        }
        "wss" => {}
        "ws" if is_loopback(&url) => {}
        _ => {
            return Err(ProviderError {
                kind: ProviderErrorKind::PolicyDenied,
                retryable: false,
            });
        }
    }
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("model", &config.model);
        query.append_pair("encoding", "linear16");
        query.append_pair("sample_rate", &request.sample_rate_hz.to_string());
        query.append_pair("channels", &request.channels.to_string());
        query.append_pair("interim_results", "true");
        query.append_pair(
            "smart_format",
            if config.smart_format { "true" } else { "false" },
        );
        if let Some(locale) = request
            .locale_hint
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            query.append_pair("language", normalize_deepgram_language(locale));
        }
    }
    Ok(url)
}

fn is_loopback(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

fn set_io_timeouts(
    stream: &mut MaybeTlsStream<TcpStream>,
    overall_timeout: Duration,
) -> Result<(), ProviderError> {
    let poll = IO_POLL_TIMEOUT.min(overall_timeout);
    let write_timeout = IO_WRITE_TIMEOUT.min(overall_timeout);
    if poll.is_zero() {
        return Err(invalid_response());
    }
    match stream {
        MaybeTlsStream::Plain(stream) => {
            stream
                .set_read_timeout(Some(poll))
                .map_err(|_| unavailable())?;
            stream
                .set_write_timeout(Some(write_timeout))
                .map_err(|_| unavailable())?;
        }
        MaybeTlsStream::Rustls(stream) => {
            let tcp = stream.get_mut();
            tcp.set_read_timeout(Some(poll))
                .map_err(|_| unavailable())?;
            tcp.set_write_timeout(Some(write_timeout))
                .map_err(|_| unavailable())?;
        }
        _ => return Err(unavailable()),
    }
    Ok(())
}

fn input_duration_millis(request: &SttStreamRequest, bytes: u64) -> Option<u64> {
    let frame_bytes = u64::from(request.channels)
        .checked_mul(u64::try_from(request.sample_format.bytes_per_sample()).ok()?)?;
    let bytes_per_second = u64::from(request.sample_rate_hz).checked_mul(frame_bytes)?;
    bytes.checked_mul(1_000)?.checked_div(bytes_per_second)
}

fn map_websocket_error(error: tungstenite::Error) -> ProviderError {
    match error {
        tungstenite::Error::Http(response) if response.status().is_redirection() => ProviderError {
            kind: ProviderErrorKind::PolicyDenied,
            retryable: false,
        },
        tungstenite::Error::Http(response) => {
            let status = response.status().as_u16();
            eprintln!("VPR Deepgram STT WebSocket rejected: HTTP {status}");
            map_status(status)
        }
        tungstenite::Error::Capacity(_) => invalid_response(),
        tungstenite::Error::Io(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            ProviderError {
                kind: ProviderErrorKind::Timeout,
                retryable: true,
            }
        }
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => ProviderError {
            kind: ProviderErrorKind::Unavailable,
            retryable: true,
        },
        _ => unavailable(),
    }
}

fn unavailable() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::Unavailable,
        retryable: true,
    }
}
