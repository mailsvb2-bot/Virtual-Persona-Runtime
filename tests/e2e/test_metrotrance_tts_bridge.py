"""Hermetic security/contract tests for the optional MetroTrance local speech bridge."""
import http.client
import importlib.util
import json
import io
import wave
import threading
import unittest
from http.server import ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("metrotrance_tts_bridge", ROOT / "scripts" / "metrotrance_tts_bridge.py")
module = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(module)

TOKEN = "local-secret-for-contract-testing-only"
DEFAULT_PAYLOAD = object()
def fixture_wav(channels=1, sample_rate=16000, frames=160):
    output = io.BytesIO()
    with wave.open(output, "wb") as wav:
        wav.setnchannels(channels)
        wav.setsampwidth(2)
        wav.setframerate(sample_rate)
        wav.writeframes(b"\x00\x00" * channels * frames)
    return output.getvalue()


WAV = fixture_wav()


class SpeechBridgeContract(unittest.TestCase):
    def setUp(self):
        self.phrases = []
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), module.make_handler(TOKEN, lambda text: self._voice(text)))
        self.worker = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.worker.join(timeout=2)

    def _voice(self, text):
        self.phrases.append(text)
        return WAV

    def post(self, path="/v1/audio/speech", payload=DEFAULT_PAYLOAD, token=TOKEN):
        connection = http.client.HTTPConnection("127.0.0.1", self.server.server_port, timeout=3)
        data = json.dumps(payload if payload is not DEFAULT_PAYLOAD else {"input": "Привет", "response_format": "wav"}).encode()
        connection.request("POST", path, data, {"Content-Type": "application/json", "Authorization": "Bearer " + token})
        response = connection.getresponse()
        result = (response.status, response.read(), response.getheader("Content-Type"))
        connection.close()
        return result

    def test_authorized_speech_returns_wav(self):
        status, wav, mime = self.post()
        self.assertEqual(status, 200)
        self.assertEqual(wav, WAV)
        self.assertEqual(mime, "audio/wav")
        self.assertEqual(self.phrases, ["Привет"])

    def test_authentication_fails_closed(self):
        status, _, _ = self.post(token="wrong")
        self.assertEqual(status, 401)
        self.assertEqual(self.phrases, [])

    def test_unexpected_route_does_not_synthesize(self):
        self.assertEqual(self.post(path="/admin")[0], 404)
        self.assertEqual(self.phrases, [])

    def test_invalid_requests_do_not_synthesize(self):
        self.assertEqual(self.post(payload={"input": ""})[0], 400)
        self.assertEqual(self.post(payload={"input": "x" * 4100})[0], 400)
        self.assertEqual(self.post(payload={"input": "x", "response_format": "mp3"})[0], 400)
        self.assertEqual(self.phrases, [])

    def test_non_object_json_is_client_error_not_provider_failure(self):
        for payload in (None, [], "hello", 5):
            status, _, _ = self.post(payload=payload)
            self.assertEqual(status, 400)
        self.assertEqual(self.phrases, [])

    def test_parallel_speech_rejected_without_queuing(self):
        entered = threading.Event()
        release = threading.Event()

        def slow_synthesis(text):
            entered.set()
            if not release.wait(timeout=3):
                raise RuntimeError("test timed out")
            return WAV

        self.server.shutdown()
        self.server.server_close()
        self.worker.join(timeout=2)
        self.server = ThreadingHTTPServer(
            ("127.0.0.1", 0), module.make_handler(TOKEN, slow_synthesis)
        )
        self.worker = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()
        first = []

        def request_first():
            first.append(self.post())

        sender = threading.Thread(target=request_first)
        sender.start()
        try:
            self.assertTrue(entered.wait(timeout=2))
            status, _, _ = self.post()
            self.assertEqual(status, 429)
        finally:
            release.set()
            sender.join(timeout=3)
        self.assertEqual(first[0][0], 200)

    def test_model_selection_is_server_owned(self):
        # A client cannot silently switch engines inside an authorized turn.
        self.assertEqual(
            self.post(payload={"input": "Привет", "model": "metrotrance-chatterbox"})[0],
            400,
        )
        self.assertEqual(self.phrases, [])
        self.assertEqual(
            self.post(payload={"input": "Привет", "model": "metrotrance-qwen"})[0],
            200,
        )

    def test_clone_voice_identity_is_not_silently_substituted(self):
        for voice in ("foreign-voice", "vpr-0123456789abcdef0123456789abcdef", "", None):
            self.assertEqual(self.post(payload={"input": "Привет", "voice": voice})[0], 400)
        self.assertEqual(self.phrases, [])
        self.assertEqual(self.post(payload={"input": "Привет", "voice": "local"})[0], 200)

    def test_reverse_model_selection_requires_new_provider_configuration(self):
        self.server.shutdown()
        self.server.server_close()
        self.worker.join(timeout=2)
        self.server = ThreadingHTTPServer(
            ("127.0.0.1", 0),
            module.make_handler(TOKEN, self._voice, "metrotrance-chatterbox"),
        )
        self.worker = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()
        self.assertEqual(
            self.post(payload={"input": "Привет", "model": "metrotrance-qwen"})[0],
            400,
        )
        self.assertEqual(
            self.post(payload={"input": "Привет", "model": "metrotrance-chatterbox"})[0],
            200,
        )

    def test_echo_audio_format_rejected_at_source(self):
        self.assertFalse(module.validate_echo_wav(b"RIFF" + bytes(16)))
        self.assertFalse(module.validate_echo_wav(fixture_wav(channels=3)))
        self.assertFalse(module.validate_echo_wav(fixture_wav(sample_rate=7000)))
        self.assertFalse(module.validate_echo_wav(fixture_wav(frames=16000 * 61)))
        self.assertTrue(module.validate_echo_wav(WAV))
        self.assertEqual(module.MAX_WAV_BYTES, 8 * 1024 * 1024)

    def test_qwen_preset_without_reference_or_cloning(self):
        import os
        import sys
        import types
        from unittest.mock import patch
        calls = []

        class FakeModel:
            @classmethod
            def from_pretrained(cls, name, **kwargs):
                calls.append(("load", name, kwargs))
                return cls()

            def generate_custom_voice(self, **kwargs):
                calls.append(("generate", kwargs))
                return ([object()], 16000)

        fake_torch = types.SimpleNamespace(
            cuda=types.SimpleNamespace(is_available=lambda: False),
            float32="float32", float16="float16",
        )
        fake_sf = types.SimpleNamespace(
            write=lambda out, data, rate, **kwargs: out.write(WAV)
        )
        with patch.dict(sys.modules, {
            "torch": fake_torch,
            "soundfile": fake_sf,
            "qwen_tts": types.SimpleNamespace(Qwen3TTSModel=FakeModel),
        }), patch.dict(os.environ, {"VPR_QWEN_PRESET_SPEAKER": "Vivian"}):
            synth = module.make_custom_voice_synthesizer()
            self.assertEqual(synth("Привет"), WAV)
        self.assertIn("CustomVoice", calls[0][1])
        self.assertEqual(calls[1], (
            "generate",
            {"text": "Привет", "language": "Russian", "speaker": "Vivian"},
        ))

    def test_qwen_preset_unknown_speaker_fails_before_loading_model(self):
        import os
        from unittest.mock import patch
        with patch.dict(os.environ, {"VPR_QWEN_PRESET_SPEAKER": "../../injected"}):
            with self.assertRaisesRegex(ValueError, "unsupported"):
                module.make_custom_voice_synthesizer()

    def test_preset_model_cannot_be_selected_on_clone_handler(self):
        self.assertEqual(
            self.post(payload={"input": "Привет", "model": "metrotrance-qwen-preset"})[0],
            400,
        )
        self.assertEqual(self.phrases, [])

    def test_explicit_preset_handler_rejects_clone_model(self):
        self.server.shutdown()
        self.server.server_close()
        self.worker.join(timeout=2)
        self.server = ThreadingHTTPServer(
            ("127.0.0.1", 0),
            module.make_handler(TOKEN, self._voice, "metrotrance-qwen-preset"),
        )
        self.worker = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()
        self.assertEqual(self.post(payload={"input": "Привет", "model": "metrotrance-qwen"})[0], 400)
        # Exact preset identity is required by the bridge: an unspecified voice
        # must never silently use a different speaker than the bound profile.
        self.assertEqual(self.post(payload={"input": "Привет", "model": "metrotrance-qwen-preset"})[0], 400)
        self.assertEqual(self.post(payload={"input": "Привет", "model": "metrotrance-qwen-preset", "voice": "Ryan"})[0], 400)
        self.assertEqual(self.post(payload={"input": "Привет", "model": "metrotrance-qwen-preset", "voice": "Vivian"})[0], 200)

    def test_piper_chunked_pcm_uses_http11_and_decodes_exact_pcm(self):
        from unittest.mock import patch

        self.server.shutdown()
        self.server.server_close()
        self.worker.join(timeout=2)
        self.server = ThreadingHTTPServer(
            ("127.0.0.1", 0),
            module.make_handler(TOKEN, self._voice, "piper"),
        )
        self.worker = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()
        pcm = bytes([1, 0]) * 160
        with patch.object(module, "piper_pcm_parts", return_value=iter([(16000, pcm)])):
            connection = http.client.HTTPConnection("127.0.0.1", self.server.server_port, timeout=3)
            body = json.dumps({"input": "Привет", "model": "piper", "voice": "local",
                               "response_format": "pcm"}).encode()
            try:
                connection.request("POST", "/v1/audio/speech", body, {
                    "Content-Type": "application/json", "Authorization": "Bearer " + TOKEN,
                })
                response = connection.getresponse()
                self.assertEqual(response.version, 11)
                self.assertEqual(response.status, 200)
                self.assertEqual(response.getheader("Transfer-Encoding"), "chunked")
                self.assertEqual(response.read(), pcm)
            finally:
                connection.close()

    def test_piper_aborted_client_does_not_attempt_secondary_502(self):
        from unittest.mock import Mock

        handler_type = module.make_handler(TOKEN, lambda _: WAV, "piper")
        handler = handler_type.__new__(handler_type)
        handler.send_response = Mock()
        handler.send_header = Mock()
        handler.end_headers = Mock()
        handler.wfile = Mock()
        handler.wfile.write.side_effect = ConnectionAbortedError(10053, "client aborted")
        handler.close_connection = False

        handler.send_piper_pcm("Привет", lambda _: WAV)

        handler.send_response.assert_called_once_with(200)
        self.assertTrue(handler.close_connection)

    def test_pinned_clone_routes_reject_wrong_reference_before_synthesis(self):
        import hashlib
        digest = hashlib.sha256(WAV).hexdigest()
        for provider in ("metrotrance-qwen", "metrotrance-chatterbox"):
            self.server.shutdown()
            self.server.server_close()
            self.worker.join(timeout=2)
            self.server = ThreadingHTTPServer(
                ("127.0.0.1", 0), module.make_handler(
                    TOKEN, self._voice, provider, reference_sha256=digest
                ),
            )
            self.worker = threading.Thread(target=self.server.serve_forever, daemon=True)
            self.worker.start()
            self.phrases.clear()
            for voice in (None, "local", "a" * 64):
                self.assertEqual(self.post(payload={
                    "input": "Привет", "model": provider, "voice": voice
                })[0], 400)
            self.assertEqual(self.phrases, [])
            self.assertEqual(self.post(payload={
                "input": "Привет", "model": provider, "voice": digest
            })[0], 200)
            self.assertEqual(self.phrases, ["Привет"])

    def test_pinned_reference_rejects_replaced_or_invalid_audio(self):
        import hashlib
        import tempfile
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "reference.wav"
            path.write_bytes(WAV)
            digest = hashlib.sha256(WAV).hexdigest()
            self.assertEqual(module.read_bound_reference(path, digest), WAV)
            path.write_bytes(fixture_wav(frames=320))
            with self.assertRaises(ValueError):
                module.read_bound_reference(path, digest)
            path.write_bytes(b"not audio")
            with self.assertRaises(ValueError):
                module.read_bound_reference(path, hashlib.sha256(b"not audio").hexdigest())

    def test_authenticated_clone_reference_probe_checks_current_bytes(self):
        import hashlib
        digest = hashlib.sha256(WAV).hexdigest()
        current = [WAV]
        self.server.shutdown()
        self.server.server_close()
        self.worker.join(timeout=2)
        self.server = ThreadingHTTPServer(
            ("127.0.0.1", 0), module.make_handler(
                TOKEN, self._voice, "metrotrance-chatterbox",
                reference_sha256=digest, reference_probe=lambda: current[0],
            ),
        )
        self.worker = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.worker.start()

        def probe(token):
            connection = http.client.HTTPConnection("127.0.0.1", self.server.server_port, timeout=3)
            try:
                connection.request("GET", "/v1/audio/reference", headers={"Authorization": "Bearer " + token})
                response = connection.getresponse()
                return response.status, json.loads(response.read())
            finally:
                connection.close()

        self.assertEqual(probe("wrong")[0], 401)
        self.assertEqual(probe(TOKEN), (200, {"provider": "metrotrance-chatterbox", "reference_sha256": digest}))
        current[0] = fixture_wav(frames=320)
        self.assertEqual(probe(TOKEN)[0], 409)
        self.assertEqual(self.phrases, [])

    def test_short_token_cannot_start_listener(self):
        with self.assertRaises(ValueError):
            module.make_handler("abc", lambda _: WAV)


if __name__ == "__main__":
    unittest.main()
