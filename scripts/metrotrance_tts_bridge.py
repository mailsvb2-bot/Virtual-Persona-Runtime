"""Opt-in loopback OpenAI speech-compatible endpoint for an installed MetroTrance.

This adapter imports MetroTrance from a *separate local checkout*. It never edits
that repository or copies its voice samples into the VPR worktree.
Do not expose this listener to a network or mistake it for production Echo.
"""
from __future__ import annotations

import hmac
import hashlib
import io
import json
import os
import sys
import tempfile
import wave
import threading
import re
import itertools
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

MAX_REQUEST = 8192
MAX_TEXT = 4096
MAX_WAV_BYTES = 8 * 1024 * 1024


def make_custom_voice_synthesizer():
    """Opt-in Qwen built-in voice: never loads a cloned/reference voice."""
    speaker = os.environ.get("VPR_QWEN_PRESET_SPEAKER", "Vivian")
    allowed = {"Ryan", "Aiden", "Vivian", "Serena", "Uncle_Fu",
               "Dylan", "Eric", "Ono_Anna", "Sohee"}
    if speaker not in allowed:
        raise ValueError("unsupported Qwen preset speaker")
    import soundfile as sf
    import torch
    from qwen_tts import Qwen3TTSModel

    device = "cuda:0" if torch.cuda.is_available() else "cpu"
    model = Qwen3TTSModel.from_pretrained(
        "Qwen/Qwen3-TTS-12Hz-0.6B-CustomVoice",
        device_map=device,
        dtype=torch.float16 if device.startswith("cuda") else torch.float32,
    )
    lock = threading.Lock()

    def synthesize(text: str) -> bytes:
        with lock:
            wavs, sample_rate = model.generate_custom_voice(
                text=text, language="Russian", speaker=speaker
            )
            if len(wavs) != 1:
                raise RuntimeError("Qwen preset returned unexpected output count")
            output = io.BytesIO()
            sf.write(output, wavs[0], sample_rate, format="WAV", subtype="PCM_16")
            data = output.getvalue()
            if not validate_echo_wav(data):
                raise RuntimeError("Qwen preset returned Echo-incompatible WAV")
            return data

    return synthesize


def make_synthesizer(checkout: Path, engine: str, *, reference_sha256=None):
    checkout = checkout.resolve(strict=True)
    if not (checkout / "metrotrance" / "providers" / "qwen_tts.py").is_file():
        raise ValueError("METROTRANCE_ROOT must point to the MetroTrance source checkout")
    sys.path.insert(0, str(checkout))
    from metrotrance.config import get_settings
    settings = get_settings(checkout)
    if engine == "qwen":
        from metrotrance.providers.qwen_tts import QwenTTSProvider
        provider = QwenTTSProvider(settings)
    elif engine == "chatterbox":
        from metrotrance.providers.chatterbox_tts import ChatterboxTTSProvider
        provider = ChatterboxTTSProvider(settings)
    else:
        raise ValueError("engine must be qwen or chatterbox")
    reference = settings.voice_audio.resolve()
    transcript = settings.voice_transcript.resolve()
    if not reference.is_file():
        raise ValueError("MetroTrance reference.wav is missing")
    if engine == "qwen" and not transcript.is_file():
        raise ValueError("MetroTrance voice transcript is missing")
    reference_text = transcript.read_text(encoding="utf-8") if transcript.is_file() else ""
    if engine == "qwen" and not reference_text.strip():
        raise ValueError("MetroTrance voice transcript is empty")
    if reference_sha256 is not None:
        read_bound_reference(reference, reference_sha256)
    lock = threading.Lock()

    def synthesize(text: str, *, expression=None, contour=None, intent=None) -> bytes:
        # The studio workflow is disk-oriented. Keep its temporary outputs
        # isolated, choose one take for latency, and never persist caller text.
        with lock, tempfile.TemporaryDirectory(prefix="vpr-metrotrance-") as temp:
            selected = reference
            if reference_sha256 is not None:
                # Consume the exact checked bytes, not a mutable source path.
                selected = Path(temp) / "reference.wav"
                selected.write_bytes(read_bound_reference(reference, reference_sha256))
            performance = {"takes_per_chunk": 1}
            if expression is not None:
                performance.update(expression_performance(expression, contour, intent))
            files = provider.synthesize_chunks(
                [text], Path(temp), selected, reference_text,
                performance=performance,
            )
            if len(files) != 1:
                raise RuntimeError("MetroTrance did not generate exactly one phrase")
            path = Path(files[0])
            if path.stat().st_size > MAX_WAV_BYTES:
                raise RuntimeError("generated audio exceeds size limit")
            data = path.read_bytes()
            if not validate_echo_wav(data):
                raise RuntimeError("MetroTrance returned Echo-incompatible WAV audio")
            return data

    if reference_sha256 is not None:
        # The authenticated preparation probe rechecks the same bytes used
        # by synthesis. It never uploads or returns the biometric sample.
        synthesize.reference_probe = lambda: read_bound_reference(reference, reference_sha256)
    return synthesize


def expression_performance(expression, contour=None, intent=None):
    """Map reviewed modes to the existing MetroTrance provider contract."""
    profiles = {
        "restrained": ("neutral", 25),
        "warm": ("warm_natural", 55),
        "expressive": ("studio_melodic", 80),
    }
    profile, expressiveness = profiles[expression]
    if intent in (None, "neutral") and (contour in (None, "statement") or expression == "restrained"):
        return {"profile": profile, "expressiveness": expressiveness}
    # Existing studio_melodic cue contract is consumed by both providers.
    # Bounded variation: never change the selected reference voice or words.
    accents = {
        "question": (0.56, 0.36, 0.64),
        "emphasis": (0.68, 0.30, 0.70),
        "continuation": (0.50, 0.42, 0.60),
    }
    intentions = {
        "empathetic": (0.46, 0.48, 0.54),
        "joyful": (0.66, 0.32, 0.69),
        "serious": (0.42, 0.50, 0.51),
        "reflective": (0.44, 0.46, 0.55),
        "playful": (0.62, 0.35, 0.66),
    }
    exaggeration, cfg_weight, temperature = intentions.get(
        intent, accents.get(contour, (0.54, 0.40, 0.60)))
    if expression == "restrained":
        exaggeration = min(exaggeration, 0.46)
        cfg_weight = max(cfg_weight, 0.45)
        temperature = min(temperature, 0.56)
    elif expression == "warm":
        exaggeration = min(exaggeration, 0.60)
        temperature = min(temperature, 0.66)
    return {
        "profile": "studio_melodic",
        "expressiveness": expressiveness,
        "cues": [{
            "expressiveness": expressiveness,
            "exaggeration": exaggeration,
            "cfg_weight": cfg_weight,
            "temperature": temperature,
        }],
    }


def read_bound_reference(path: Path, expected: str) -> bytes:
    """Read the exact operator-pinned WAV, bounded before inference."""
    if not isinstance(expected, str) or re.fullmatch(r"[0-9a-f]{64}", expected) is None:
        raise ValueError("invalid reference digest")
    with path.open("rb") as source:
        data = source.read(2 * 1024 * 1024 + 1)
    if (len(data) > 2 * 1024 * 1024 or not validate_echo_wav(data)
            or not hmac.compare_digest(hashlib.sha256(data).hexdigest(), expected)):
        raise ValueError("voice reference mismatch")
    return data


def validate_echo_wav(data: bytes) -> bool:
    """Match the actual Echo receiver contract before reporting TTS success."""
    if not isinstance(data, bytes) or not 0 < len(data) <= MAX_WAV_BYTES:
        return False
    if not data.startswith(b"RIFF") or data[8:12] != b"WAVE":
        return False
    try:
        with wave.open(io.BytesIO(data), "rb") as audio:
            return (
                audio.getcomptype() == "NONE"
                and audio.getsampwidth() == 2
                and audio.getnchannels() in (1, 2)
                and audio.getframerate() >= 8000
                and 0 < audio.getnframes() <= audio.getframerate() * 60
            )
    except (wave.Error, EOFError, ValueError):
        return False



def apply_speech_speed(wav: bytes, speed: float) -> bytes:
    """Bounded, pitch-preserving tempo adjustment before canonical PCM delivery."""
    if speed == 1.0:
        return wav
    import subprocess
    result = subprocess.run(
        ["ffmpeg", "-nostdin", "-v", "error", "-f", "wav", "-i", "pipe:0",
         "-af", f"atempo={speed:.1f}", "-c:a", "pcm_s16le", "-f", "wav",
         "pipe:1"],
        input=wav, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        timeout=30, check=True,
    )
    # ffmpeg's non-seekable WAV header has unknown sizes. Rebuild the
    # finite PCM WAV container before the existing strict Rust decoder.
    import wave
    with wave.open(io.BytesIO(result.stdout), "rb") as source:
        pcm = source.readframes(source.getnframes())
        output = io.BytesIO()
        with wave.open(output, "wb") as target:
            target.setnchannels(source.getnchannels())
            target.setsampwidth(source.getsampwidth())
            target.setframerate(source.getframerate())
            target.writeframes(pcm)
    data = output.getvalue()
    if len(data) > MAX_WAV_BYTES or not validate_echo_wav(data):
        raise RuntimeError("tempo transform returned invalid WAV")
    return data


def piper_pcm_parts(phrase, synthesizer):
    """Yield validated sentence PCM, without buffering the full utterance."""
    sentences = re.findall(r"[^.!?…]+[.!?…]*", phrase)
    for sentence in sentences:
        if not sentence.strip():
            continue
        data = synthesizer(sentence.strip())
        if not validate_echo_wav(data):
            raise RuntimeError("Piper returned invalid WAV")
        with wave.open(io.BytesIO(data), "rb") as source:
            if source.getnchannels() != 1 or source.getsampwidth() != 2:
                raise RuntimeError("Piper requires mono 16-bit PCM")
            yield source.getframerate(), source.readframes(source.getnframes())


def make_handler(token: str, synthesizer, provider_id: str = "metrotrance-qwen", health_status=None, *, reference_sha256=None, reference_probe=None):
    if not token or len(token) < 24:
        raise ValueError("VPR_METROTRANCE_TTS_TOKEN must contain at least 24 characters")
    if provider_id not in ("metrotrance-qwen", "metrotrance-chatterbox", "metrotrance-qwen-preset", "piper", "windows-sapi"):
        raise ValueError("unsupported local TTS provider")

    if reference_sha256 is not None and (
        provider_id not in ("metrotrance-qwen", "metrotrance-chatterbox")
        or not isinstance(reference_sha256, str)
        or re.fullmatch(r"[0-9a-f]{64}", reference_sha256) is None
    ):
        raise ValueError("invalid clone reference binding")

    inference_slot = threading.BoundedSemaphore(value=1)

    class Handler(BaseHTTPRequestHandler):
        # Piper streams with Transfer-Encoding: chunked; HTTP/1.0 cannot
        # negotiate chunked message framing reliably with real HTTP clients.
        protocol_version = "HTTP/1.1"

        def log_message(self, _format, *_args):
            # No phrases or credentials in HTTP logs.
            return

        def send_error_code(self, status: int, message: str):
            data = json.dumps({"error": message}).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            if self.path == "/v1/audio/reference":
                if not hmac.compare_digest(self.headers.get("Authorization", ""), "Bearer " + token):
                    return self.send_error_code(401, "unauthorized")
                if reference_sha256 is None or reference_probe is None:
                    return self.send_error_code(404, "reference_unavailable")
                try:
                    data = reference_probe()
                    if (not validate_echo_wav(data)
                            or not hmac.compare_digest(hashlib.sha256(data).hexdigest(), reference_sha256)):
                        return self.send_error_code(409, "reference_mismatch")
                except Exception:
                    return self.send_error_code(409, "reference_mismatch")
                body = json.dumps({"provider": provider_id, "reference_sha256": reference_sha256}).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            if self.path != "/health" or health_status is None:
                return self.send_error_code(404, "not_found")
            # Only non-secret readiness and measured synthesis performance.
            data = json.dumps(health_status).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def send_piper_pcm(self, phrase, synthesizer):
            parts = piper_pcm_parts(phrase, synthesizer)
            try:
                first_rate, first_pcm = next(parts)
            except (StopIteration, RuntimeError, wave.Error):
                return self.send_error_code(502, "synthesis_failed")
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("X-VPR-Sample-Rate", str(first_rate))
            self.send_header("Transfer-Encoding", "chunked")
            self.send_header("Connection", "close")
            self.end_headers()
            try:
                for rate, pcm in itertools.chain(((first_rate, first_pcm),), parts):
                    if rate != first_rate or len(pcm) % 2:
                        raise RuntimeError("Piper PCM format changed during stream")
                    if pcm:
                        self.wfile.write(("%x\r\n" % len(pcm)).encode("ascii"))
                        self.wfile.write(pcm)
                        self.wfile.write(b"\r\n")
                        self.wfile.flush()
                self.wfile.write(b"0\r\n\r\n")
                self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError, RuntimeError):
                # Streaming headers have already been sent. A cancelled client cannot receive a 502.
                self.close_connection = True

        def do_POST(self):
            if self.path != "/v1/audio/speech":
                return self.send_error_code(404, "not_found")
            supplied = self.headers.get("Authorization", "")
            if not hmac.compare_digest(supplied, "Bearer " + token):
                return self.send_error_code(401, "unauthorized")
            size = self.headers.get("Content-Length", "")
            if not size.isdecimal() or not 0 < int(size) <= MAX_REQUEST:
                return self.send_error_code(413, "invalid_request_size")
            try:
                payload = json.loads(self.rfile.read(int(size)))
                if not isinstance(payload, dict):
                    return self.send_error_code(400, "invalid_request")
                phrase = payload.get("input")
                if not isinstance(phrase, str) or not phrase.strip() or len(phrase.encode("utf-8")) > MAX_TEXT:
                    return self.send_error_code(400, "invalid_input")
                if payload.get("model") not in (None, provider_id):
                    return self.send_error_code(400, "provider_mismatch")
                if provider_id in ("metrotrance-qwen", "metrotrance-chatterbox"):
                    if reference_sha256 is None:
                        # Legacy single-reference mode accepts only its local alias.
                        if payload.get("voice", "local") != "local":
                            return self.send_error_code(400, "clone_voice_mismatch")
                    elif (payload.get("model") != provider_id
                          or payload.get("voice") != reference_sha256):
                        return self.send_error_code(400, "clone_reference_mismatch")
                if provider_id == "metrotrance-qwen-preset":
                    configured = os.environ.get("VPR_QWEN_PRESET_SPEAKER", "Vivian")
                    # "local" remains a non-release legacy route. A versioned
                    # profile always names a concrete preset speaker and cannot
                    # silently render with a different voice.
                    if payload.get("voice") not in ("local", configured):
                        return self.send_error_code(400, "preset_voice_mismatch")
                expression = payload.get("expression")
                if expression is not None and (
                    not isinstance(expression, str)
                    or expression not in ("restrained", "warm", "expressive")
                    or provider_id not in ("metrotrance-qwen", "metrotrance-chatterbox")
                ):
                    return self.send_error_code(400, "invalid_expression")
                contour = payload.get("contour")
                if contour is not None and (
                    expression is None or not isinstance(contour, str)
                    or contour not in ("statement", "question", "emphasis", "continuation")
                ):
                    return self.send_error_code(400, "invalid_contour")
                intent = payload.get("intent")
                if intent is not None and (
                    expression is None or not isinstance(intent, str)
                    or intent not in ("neutral", "empathetic", "joyful", "serious", "reflective", "playful")
                ):
                    return self.send_error_code(400, "invalid_intent")
                speed = payload.get("speed", 1.0)
                if (type(speed) not in (int, float)
                        or speed not in (0.9, 1.0, 1.1)):
                    return self.send_error_code(400, "invalid_speed")
                if speed != 1.0 and provider_id not in (
                    "metrotrance-qwen", "metrotrance-chatterbox", "metrotrance-qwen-preset"
                ):
                    return self.send_error_code(400, "unsupported_speed")
                stream_pcm = provider_id == "piper" and payload.get("response_format") == "pcm"
                if not stream_pcm and payload.get("response_format", "wav") != "wav":
                    return self.send_error_code(400, "wav_required")
                # Never queue unbounded callers behind a slow GPU/CPU inference.
                # Busy requests fail immediately; callers may retry under runtime policy.
                if not inference_slot.acquire(blocking=False):
                    return self.send_error_code(429, "synthesizer_busy")
                try:
                    if stream_pcm:
                        return self.send_piper_pcm(phrase, synthesizer)
                    if intent is not None:
                        wav = synthesizer(phrase, expression=expression, contour=contour, intent=intent)
                    elif contour is not None:
                        wav = synthesizer(phrase, expression=expression, contour=contour)
                    elif expression is not None:
                        wav = synthesizer(phrase, expression=expression)
                    else:
                        wav = synthesizer(phrase)
                    if speed != 1.0:
                        if not validate_echo_wav(wav):
                            return self.send_error_code(502, "invalid_audio")
                        wav = apply_speech_speed(wav, speed)
                finally:
                    inference_slot.release()
                if not validate_echo_wav(wav):
                    return self.send_error_code(502, "invalid_audio")
            except (ValueError, TypeError, UnicodeDecodeError):
                return self.send_error_code(400, "invalid_request")
            except Exception:
                return self.send_error_code(502, "synthesis_failed")
            self.send_response(200)
            self.send_header("Content-Type", "audio/wav")
            self.send_header("Content-Length", str(len(wav)))
            self.end_headers()
            self.wfile.write(wav)

    return Handler


def main():
    root = os.environ.get("METROTRANCE_ROOT")
    token = os.environ.get("VPR_METROTRANCE_TTS_TOKEN", "")
    engine = os.environ.get("VPR_METROTRANCE_ENGINE", "qwen")
    port = int(os.environ.get("VPR_METROTRANCE_TTS_PORT", "8897"))
    reference_sha256 = os.environ.get("VPR_METROTRANCE_REFERENCE_SHA256")
    if engine == "qwen-preset":
        if reference_sha256 is not None:
            raise ValueError("preset cannot use a cloned reference")
        synth = make_custom_voice_synthesizer()
    else:
        if not root:
            raise SystemExit("METROTRANCE_ROOT is required for clone mode")
        synth = make_synthesizer(Path(root), engine, reference_sha256=reference_sha256)
    server = ThreadingHTTPServer(
        ("127.0.0.1", port),
        make_handler(token, synth, provider_id="metrotrance-" + engine,
                     reference_sha256=reference_sha256,
                     reference_probe=getattr(synth, "reference_probe", None)),
    )
    print(f"MetroTrance local TTS listening at http://127.0.0.1:{port}/v1/audio/speech", flush=True)
    try:
        server.serve_forever()
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
