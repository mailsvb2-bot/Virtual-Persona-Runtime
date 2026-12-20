use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use vpr_integration::{GeneratedAudioBuffer, ProviderErrorKind, TtsRequest, UsageUnit};

struct Probe(AtomicBool);
impl CancellationProbe for Probe {
    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4_096];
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
            let content_length = headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            });
            total = content_length.map(|length| header_end + 4 + length);
        }
        if total.is_some_and(|expected| request.len() >= expected) {
            break;
        }
    }
    request
}

fn wav(pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let data_len = u32::try_from(pcm.len()).unwrap();
    let block_align = channels * 2;
    let mut output = Vec::new();
    output.extend_from_slice(b"RIFF");
    output.extend_from_slice(&(36 + data_len).to_le_bytes());
    output.extend_from_slice(b"WAVEfmt ");
    output.extend_from_slice(&16_u32.to_le_bytes());
    output.extend_from_slice(&1_u16.to_le_bytes());
    output.extend_from_slice(&channels.to_le_bytes());
    output.extend_from_slice(&sample_rate.to_le_bytes());
    output.extend_from_slice(&(sample_rate * u32::from(block_align)).to_le_bytes());
    output.extend_from_slice(&block_align.to_le_bytes());
    output.extend_from_slice(&16_u16.to_le_bytes());
    output.extend_from_slice(b"data");
    output.extend_from_slice(&data_len.to_le_bytes());
    output.extend_from_slice(pcm);
    output
}

fn serve_once(status: &str, content_type: &str, body: Vec<u8>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let status = status.to_owned();
    let content_type = content_type.to_owned();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let _ = tx.send(String::from_utf8_lossy(&request).into_owned());
        let headers = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(headers.as_bytes()).unwrap();
        stream.write_all(&body).unwrap();
    });
    (format!("http://{address}/v1/audio/speech"), rx)
}

fn adapter(endpoint: String) -> OpenAiSpeechTts {
    OpenAiSpeechTts::new(OpenAiSpeechConfig::new(
        endpoint,
        "secret",
        "tts-model",
        "voice-x",
    ))
    .unwrap()
}

fn request() -> TtsRequest {
    TtsRequest {
        text: "Привет".to_owned(),
        locale_hint: Some("ru-RU".to_owned()),
    }
}

#[test]
fn synthesizes_wav_and_preserves_audio_contract() {
    let pcm = vec![0_u8; 480];
    let (endpoint, captured) = serve_once("200 OK", "audio/wav", wav(&pcm, 24_000, 1));
    let provider = adapter(endpoint);
    let mut sink = GeneratedAudioBuffer::default();
    let usage = provider
        .synthesize(&request(), &Probe(AtomicBool::new(false)), &mut sink)
        .unwrap();
    assert_eq!(sink.pcm(), pcm);
    assert_eq!(sink.sample_rate_hz(), Some(24_000));
    assert_eq!(sink.channels(), Some(1));
    assert_eq!(sink.sample_format(), Some(PcmSampleFormat::S16Le));
    assert_eq!(sink.duration_millis(), Some(10));
    assert_eq!(usage.input_units, Some(6));
    assert_eq!(usage.input_unit, Some(UsageUnit::TextCharacter));
    assert_eq!(usage.output_units, Some(10));
    assert_eq!(usage.output_unit, Some(UsageUnit::AudioMillisecond));
    let http = captured.recv().unwrap().to_ascii_lowercase();
    assert!(http.contains("authorization: bearer secret"));
    assert!(http.contains("\"model\":\"tts-model\""));
    assert!(http.contains("\"voice\":\"voice-x\""));
    assert!(http.contains("\"response_format\":\"wav\""));
}

#[test]
fn piper_streams_raw_pcm_into_canonical_sink() {
    let pcm = vec![0_u8; 480];
    let (endpoint, captured) = serve_once("200 OK", "application/octet-stream", pcm.clone());
    // The generic fixture doesn't advertise the sample rate; rejecting it is
    // mandatory rather than guessing a release-evidence audio clock.
    let provider = OpenAiSpeechTts::new(
        OpenAiSpeechConfig::new(endpoint, "secret", "piper", "local")
            .with_provider_name("piper")
            .with_stream_pcm(true),
    )
    .unwrap();
    let error = provider
        .synthesize(
            &request(),
            &Probe(AtomicBool::new(false)),
            &mut GeneratedAudioBuffer::default(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
    let sent = captured.recv().unwrap();
    assert!(sent.contains(r#""response_format":"pcm""#));
}

#[test]
fn piper_pcm_stream_delivers_audio_and_measured_duration() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nX-VPR-Sample-Rate: 16000\r\nContent-Length: 320\r\nConnection: close\r\n\r\n").unwrap();
        stream.write_all(&[0_u8; 320]).unwrap();
    });
    let config = OpenAiSpeechConfig::new(
        format!("http://{address}/v1/audio/speech"),
        "secret",
        "piper",
        "local",
    )
    .with_provider_name("piper")
    .with_stream_pcm(true);
    let provider = OpenAiSpeechTts::new(config).unwrap();
    let mut sink = GeneratedAudioBuffer::default();
    let usage = provider
        .synthesize(&request(), &Probe(AtomicBool::new(false)), &mut sink)
        .unwrap();
    assert_eq!(sink.pcm(), vec![0_u8; 320]);
    assert_eq!(sink.sample_rate_hz(), Some(16000));
    assert_eq!(usage.output_units, Some(10));
    server.join().unwrap();
}

#[test]
fn external_provider_cannot_enable_private_pcm_wire() {
    let config = OpenAiSpeechConfig::new(
        "https://example.test/v1/audio/speech",
        "secret",
        "model",
        "voice",
    )
    .with_stream_pcm(true);
    let err = OpenAiSpeechTts::new(config)
        .err()
        .expect("external PCM mode must fail");
    assert_eq!(err.kind, ProviderErrorKind::InvalidResponse);
}

#[test]
fn rejects_official_realtime_model_on_speech_without_breaking_compatible_bridges() {
    let model = "gpt-realtime-2.1-mini";
    let official = OpenAiSpeechConfig::new(
        "https://api.openai.com/v1/audio/speech",
        "fixture",
        model,
        "marin",
    );
    let err = OpenAiSpeechTts::new(official).err().unwrap();
    assert_eq!(err.kind, ProviderErrorKind::InvalidResponse);
    let local = OpenAiSpeechConfig::new(
        "http://127.0.0.1:1/v1/audio/speech",
        "fixture",
        model,
        "marin",
    );
    assert!(OpenAiSpeechTts::new(local).is_ok());
}

#[test]
fn official_speech_route_classification_matches_the_parsed_destination() {
    for endpoint in [
        "https://API.OPENAI.COM:443/v1/audio/speech",
        "https://api.openai.com/v1/audio/../audio/speech",
    ] {
        let config = |model| OpenAiSpeechConfig::new(endpoint, "fixture", model, "marin");
        let reason = speech_transport_error("openai-speech", endpoint, "gpt-realtime-2.1-mini");
        assert!(
            reason.is_some_and(|text| text.contains("Realtime API")),
            "{endpoint}"
        );
        assert!(OpenAiSpeechTts::new(config("gpt-realtime-2.1-mini")).is_err());
        assert!(OpenAiSpeechTts::new(config("gpt-4o-mini-tts").with_stream_pcm(true)).is_ok());
    }
    for endpoint in [
        "https://api.openai.com/v1/realtime",
        "https://api.openai.com:8443/v1/audio/speech",
        "https://api.openai.com/v1/audio/speech?preview=1",
        "https://api.openai.com/v1/audio/speech#preview",
    ] {
        let config = OpenAiSpeechConfig::new(endpoint, "fixture", "gpt-4o-mini-tts", "marin");
        assert!(OpenAiSpeechTts::new(config).is_err(), "{endpoint}");
    }
}

#[test]
fn pre_cancelled_request_never_starts_network_work() {
    let provider = adapter("http://127.0.0.1:1/v1/audio/speech".to_owned());
    let error = provider
        .synthesize(
            &request(),
            &Probe(AtomicBool::new(true)),
            &mut GeneratedAudioBuffer::default(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Cancelled);
}

#[test]
fn revoked_wav_request_returns_before_the_provider_releases_audio() {
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v1/audio/speech", listener.local_addr().unwrap());
    let (started_tx, started_rx) = mpsc::channel();
    let (finish_tx, finish_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        let body = wav(&[0_u8; 480], 24_000, 1);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        // Begin a valid response, but withhold the remaining samples.
        stream.write_all(&body[..44]).unwrap();
        started_tx.send(()).unwrap();
        if finish_rx.recv_timeout(Duration::from_secs(8)).is_ok() {
            let _ = stream.write_all(&body[44..]);
        }
    });
    let revoked = std::sync::Arc::new(Probe(AtomicBool::new(false)));
    let probe = revoked.clone();
    let (result_tx, result_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut sink = GeneratedAudioBuffer::default();
        let result = adapter(endpoint).synthesize(&request(), probe.as_ref(), &mut sink);
        result_tx.send((result, sink.pcm().is_empty())).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    revoked.0.store(true, Ordering::SeqCst);
    let result = result_rx.recv_timeout(Duration::from_secs(2));
    let _ = finish_tx.send(());
    worker.join().unwrap();
    server.join().unwrap();
    let (result, no_audio) = result.expect("revocation waited for the stalled audio response");
    assert_eq!(result.unwrap_err().kind, ProviderErrorKind::Cancelled);
    assert!(no_audio, "a revoked utterance reached the playback sink");
}

#[test]
fn rejects_empty_text_before_network() {
    let provider = adapter("http://127.0.0.1:1/v1/audio/speech".to_owned());
    let error = provider
        .synthesize(
            &TtsRequest {
                text: "   ".into(),
                locale_hint: None,
            },
            &Probe(AtomicBool::new(false)),
            &mut GeneratedAudioBuffer::default(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
}

#[test]
fn maps_rate_limit_to_retryable_error() {
    let (endpoint, _) = serve_once("429 Too Many Requests", "text/plain", b"limited".to_vec());
    let error = adapter(endpoint)
        .synthesize(
            &request(),
            &Probe(AtomicBool::new(false)),
            &mut GeneratedAudioBuffer::default(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::RateLimited);
    assert!(error.retryable);
}

#[test]
fn rejects_invalid_wav_payload() {
    let (endpoint, _) = serve_once("200 OK", "audio/wav", b"not-a-wav".to_vec());
    let error = adapter(endpoint)
        .synthesize(
            &request(),
            &Probe(AtomicBool::new(false)),
            &mut GeneratedAudioBuffer::default(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
}

#[test]
fn rejects_external_plain_http() {
    let error = OpenAiSpeechTts::new(OpenAiSpeechConfig::new(
        "http://example.com/v1/audio/speech",
        "secret",
        "tts-model",
        "voice",
    ))
    .err()
    .expect("external plaintext must fail");
    assert_eq!(error.kind, ProviderErrorKind::PolicyDenied);
}

#[test]
fn descriptor_does_not_expose_secret() {
    let descriptor = OpenAiSpeechConfig::new(
        "https://example.invalid/v1/audio/speech",
        "super-secret",
        "model-x",
        "voice-x",
    )
    .descriptor();
    assert_eq!(descriptor.provider, "openai-speech");
    assert_eq!(descriptor.model, "model-x");
    assert_eq!(descriptor.representation.as_deref(), Some("voice-x"));
}

#[test]
fn configured_wire_compatible_tts_reports_its_actual_provider_identity() {
    let config = OpenAiSpeechConfig::new(
        "http://127.0.0.1:8897/v1/audio/speech",
        "secret",
        "metrotrance-qwen",
        "local",
    )
    .with_provider_name("metrotrance-qwen");
    assert_eq!(config.descriptor().provider, "metrotrance-qwen");
    assert_eq!(
        OpenAiSpeechTts::new(config).unwrap().descriptor().provider,
        "metrotrance-qwen"
    );
}

#[test]
fn explicit_intent_is_preserved_without_owner_expression() {
    let provider = OpenAiSpeechTts::new(OpenAiSpeechConfig::new(
        "https://api.openai.com/v1/audio/speech",
        "secret",
        "gpt-4o-mini-tts",
        "coral",
    ))
    .unwrap();
    let request = request();
    let performance = vpr_integration::SpeechPerformance::default();
    let intent = vpr_integration::SpeechIntent::Empathetic;
    let body = provider.speech_request(&request, performance, Some(intent));
    assert_eq!(body.response_format, "wav");
    assert!(body.instructions.unwrap().contains(intent.instruction()));
    let body = provider.speech_request(&request, performance, None);
    assert!(body.instructions.is_none());
}

#[test]
fn supported_dated_speech_models_keep_intonation_but_legacy_models_do_not() {
    for (model, expected) in [
        ("gpt-4o-mini-tts-2025-03-20", true),
        ("gpt-4o-mini-tts-2025-12-15", true),
        ("gpt-4o-mini-tts-2026-09-30", true),
        ("gpt-4o-mini-tts-preview", false),
        ("tts-1", false),
        ("tts-1-hd", false),
    ] {
        let provider = OpenAiSpeechTts::new(OpenAiSpeechConfig::new(
            "https://api.openai.com/v1/audio/speech",
            "fixture",
            model,
            "coral",
        ))
        .unwrap();
        let request = request();
        let body = provider.speech_request(
            &request,
            vpr_integration::SpeechPerformance::default(),
            Some(vpr_integration::SpeechIntent::Empathetic),
        );
        assert_eq!(body.instructions.is_some(), expected, "{model}");
        assert_eq!(body.input, request.text);
        assert_eq!(body.response_format, "wav");
    }
}

#[test]
fn compatible_endpoint_does_not_receive_openai_delivery_instructions() {
    let provider = OpenAiSpeechTts::new(OpenAiSpeechConfig::new(
        "https://example.test/v1/audio/speech",
        "secret",
        "gpt-4o-mini-tts",
        "coral",
    ))
    .unwrap();
    let request = request();
    let body = provider.speech_request(
        &request,
        vpr_integration::SpeechPerformance::default(),
        Some(vpr_integration::SpeechIntent::Empathetic),
    );
    assert!(body.instructions.is_none());
}

#[test]
fn official_speech_pcm_uses_fixed_audio_clock_and_preserves_paid_usage() {
    let pcm = vec![1_u8; 480];
    let (endpoint, _) = serve_once("200 OK", "audio/pcm", pcm.clone());
    let client = CancellableProviderHttp::new(DEFAULT_TIMEOUT).unwrap();
    let probe = Probe(AtomicBool::new(false));
    let response = client
        .send(client.post(&endpoint).body("fixture"), &probe)
        .unwrap();
    let mut sink = GeneratedAudioBuffer::default();
    let usage = stream_pcm_body(&client, response, &probe, &mut sink, 6, true).unwrap();
    assert_eq!(sink.pcm(), pcm);
    assert_eq!(sink.sample_rate_hz(), Some(24_000));
    assert_eq!(sink.channels(), Some(1));
    assert_eq!(sink.sample_format(), Some(PcmSampleFormat::S16Le));
    assert_eq!(usage.output_units, Some(10));
    assert_eq!(usage.provider_charge_microunits, None);
}

#[test]
fn official_pcm_mode_is_bound_to_exact_endpoint_and_provider() {
    let config = |endpoint: &str, provider: &str| {
        OpenAiSpeechConfig::new(endpoint, "secret", "gpt-4o-mini-tts", "coral")
            .with_provider_name(provider)
            .with_stream_pcm(true)
    };
    let endpoint = "https://api.openai.com/v1/audio/speech";
    let provider = OpenAiSpeechTts::new(config(endpoint, "openai-speech")).unwrap();
    let request = request();
    let body = provider.speech_request(
        &request,
        vpr_integration::SpeechPerformance::default(),
        None,
    );
    assert_eq!(body.response_format, "pcm");
    assert!(OpenAiSpeechTts::new(config(endpoint, "metrotrance-qwen")).is_err());
    assert!(
        OpenAiSpeechTts::new(config(
            "https://example.test/v1/audio/speech",
            "openai-speech"
        ))
        .is_err()
    );
}

#[test]
fn complete_pcm_does_not_make_an_incomplete_wav_successful() {
    let mut body = wav(&[0_u8; 480], 24_000, 1);
    // HTTP is complete, but WAV promises another 8 bytes of its container.
    body[4..8].copy_from_slice(&524_u32.to_le_bytes());
    let (endpoint, _) = serve_once("200 OK", "audio/wav", body);
    let mut audio = GeneratedAudioBuffer::default();
    let result =
        adapter(endpoint).synthesize(&request(), &Probe(AtomicBool::new(false)), &mut audio);
    assert!(matches!(result, Err(error) if error.kind == ProviderErrorKind::InvalidResponse));
    assert!(audio.pcm().is_empty());
}

#[test]
fn accepts_padded_metadata_but_not_multiple_audio_chunks() {
    let pcm = vec![0_u8; 480];
    for (chunk, valid) in [
        (b"JUNK\x01\x00\x00\x00\xff\x00".as_slice(), true),
        (b"data\x02\x00\x00\x00\xff\x00".as_slice(), false),
    ] {
        let mut body = wav(&pcm, 24_000, 1);
        body.extend_from_slice(chunk);
        let riff_size = u32::try_from(body.len() - 8).unwrap();
        body[4..8].copy_from_slice(&riff_size.to_le_bytes());
        let (endpoint, _) = serve_once("200 OK", "audio/wav", body);
        let mut audio = GeneratedAudioBuffer::default();
        let result =
            adapter(endpoint).synthesize(&request(), &Probe(AtomicBool::new(false)), &mut audio);
        if valid {
            assert_eq!(audio.pcm(), pcm);
            assert_eq!(result.unwrap().output_units, Some(10));
        } else {
            assert!(
                matches!(result, Err(error) if error.kind == ProviderErrorKind::InvalidResponse)
            );
            assert!(audio.pcm().is_empty());
        }
    }
}

#[test]
fn rejects_wav_with_an_inconsistent_playback_clock_or_frame_size() {
    for (field, bad) in [(28, 1_u8), (32, 4_u8)] {
        let mut body = wav(&[0_u8; 480], 24_000, 1);
        body[field] = bad;
        let (endpoint, _) = serve_once("200 OK", "audio/wav", body);
        let mut audio = GeneratedAudioBuffer::default();
        let result =
            adapter(endpoint).synthesize(&request(), &Probe(AtomicBool::new(false)), &mut audio);
        assert!(matches!(result, Err(error) if error.kind == ProviderErrorKind::InvalidResponse));
        assert!(audio.pcm().is_empty());
    }
}

#[test]
fn wav_sample_rate_must_be_a_plausible_playback_clock() {
    let pcm = [0_u8; 480];
    // A bogus header clock would rescale the duration recorded as billing
    // evidence (1 Hz inflates it, a multi-GHz value collapses it to zero).
    for rate in [0_u32, 1, 7_999, 48_001, 2_000_000_000] {
        assert!(
            decode_pcm_wav(&wav(&pcm, rate, 1)).is_err(),
            "rate {rate} must be rejected"
        );
    }
    // Real provider clocks: telephony, Piper, OpenAI Speech, 44.1/48 kHz.
    for rate in [8_000_u32, 16_000, 22_050, 24_000, 44_100, 48_000] {
        let audio = decode_pcm_wav(&wav(&pcm, rate, 1)).unwrap();
        assert_eq!(audio.sample_rate_hz, rate);
    }
}

#[test]
fn wav_and_pcm_paths_share_one_clock_range() {
    assert_eq!(SPEECH_SAMPLE_RATE_RANGE_HZ, 8_000..=48_000);
}

#[test]
fn official_wav_must_carry_the_official_24khz_mono_clock() {
    let pcm = [0_u8; 480];
    // Official endpoint: only the known clock is accepted, whatever the header says.
    assert!(decode_provider_wav(&wav(&pcm, 24_000, 1), true).is_ok());
    for (rate, channels) in [(16_000, 1), (44_100, 1), (48_000, 1), (24_000, 2)] {
        assert!(
            decode_provider_wav(&wav(&pcm, rate, channels), true).is_err(),
            "official WAV {rate} Hz x{channels} must be rejected"
        );
    }
    // Compatible/local bridges keep their own (bounded) clock.
    assert!(decode_provider_wav(&wav(&pcm, 22_050, 1), false).is_ok());
    assert!(decode_provider_wav(&wav(&pcm, 22_050, 2), false).is_ok());
    assert!(decode_provider_wav(&wav(&pcm, 1, 1), false).is_err());
}

#[test]
fn delivery_instructions_follow_the_model_family_not_a_snapshot_list() {
    for model in [
        "gpt-4o-mini-tts",
        "gpt-4o-mini-tts-2025-03-20",
        "gpt-4o-mini-tts-2025-12-15",
        // A snapshot released after this code was written must keep working.
        "gpt-4o-mini-tts-2026-09-30",
    ] {
        assert!(supports_delivery_instructions(model), "{model}");
    }
    for model in [
        "tts-1",
        "tts-1-hd",
        "gpt-4o-mini-transcribe",
        "gpt-4o-mini-tts-preview",
        "gpt-4o-mini-tts-2025-3-20",
        "gpt-4o-mini-tts-2025-03-20-x",
        "gpt-4o-mini-tts-20250320",
        "gpt-4o-mini-tts2",
        "gpt-4o-mini-tts-",
        "GPT-4O-MINI-TTS",
        "",
    ] {
        assert!(!supports_delivery_instructions(model), "{model:?}");
    }
}
