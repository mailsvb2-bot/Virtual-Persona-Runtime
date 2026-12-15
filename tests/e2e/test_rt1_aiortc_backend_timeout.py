"""Timeouts must cancel pending aiortc work, never claim confirmed STOP."""
import asyncio
import sys
import threading
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from rt1_aiortc_backend import AiortcSenderBackend


class SenderTimeoutTests(unittest.TestCase):
    def test_preassigned_sender_identity_matches_allocation_contract(self):
        self.assertEqual(
            AiortcSenderBackend.recovery_session_id("op-42", 7),
            "rt1-op-42-7",
        )

    def test_diagnostic_aiortc_video_track_never_claims_persona_renderer_ready(self):
        backend = AiortcSenderBackend(timeout=2.0)
        try:
            self.assertIs(
                backend.persona_video_ready(),
                False,
                "the default aiortc VideoStreamTrack is not a Persona renderer",
            )
        finally:
            backend.shutdown()

    def test_missing_or_unready_renderer_never_admits_public_media(self):
        class UnreadyRenderer:
            def ready(self):
                return False

            def create_video_track(self, operation_id, generation):
                self.fail("CREATE must not call an unready renderer")

        backend = AiortcSenderBackend(timeout=2.0, video_renderer=UnreadyRenderer())
        try:
            self.assertFalse(backend.persona_video_ready())
            with self.assertRaisesRegex(RuntimeError, "renderer unavailable"):
                backend.allocate("renderer-unready", 1)
            self.assertFalse(backend._sessions)
        finally:
            backend.shutdown()

    def test_renderer_probe_exception_fails_closed(self):
        class FailedRenderer:
            def ready(self):
                raise RuntimeError("model loading failed")

        backend = AiortcSenderBackend(timeout=2.0, video_renderer=FailedRenderer())
        try:
            self.assertFalse(backend.persona_video_ready())
            with self.assertRaisesRegex(RuntimeError, "renderer unavailable"):
                backend.allocate("renderer-failed", 1)
        finally:
            backend.shutdown()

    def test_renderer_cannot_disguise_default_diagnostic_track(self):
        from aiortc import VideoStreamTrack

        class MisconfiguredRenderer:
            def ready(self):
                return True

            def create_video_track(self, operation_id, generation):
                return VideoStreamTrack()

        backend = AiortcSenderBackend(timeout=2.0, video_renderer=MisconfiguredRenderer())
        try:
            with self.assertRaisesRegex(RuntimeError, "diagnostic video track"):
                backend.allocate("renderer-diagnostic", 1)
            self.assertFalse(backend._sessions)
        finally:
            backend.shutdown()

    def test_injected_renderer_track_uses_existing_rtp_sender_and_stop(self):
        from aiortc import VideoStreamTrack

        class RendererTrack(VideoStreamTrack):
            def __init__(self):
                super().__init__()
                self.received_pcm = []
                self.audio = None

            def bind_audio_track(self, audio):
                self.audio = audio

            def push_pcm(self, pcm):
                if self.readyState != "live":
                    raise RuntimeError("video sender stopped")
                self.received_pcm.append(pcm)
                self.audio.push_pcm(pcm)

        class Renderer:
            def __init__(self):
                self.created = []

            def ready(self):
                return True

            def create_video_track(self, operation_id, generation):
                track = RendererTrack()
                self.created.append((operation_id, generation, track))
                return track

        renderer = Renderer()
        backend = AiortcSenderBackend(timeout=4.0, video_renderer=renderer)
        try:
            self.assertTrue(backend.persona_video_ready())
            session = backend.allocate("renderer-allocated", 1)
            self.assertEqual(len(renderer.created), 1)
            self.assertEqual(renderer.created[0][:2], ("renderer-allocated", 1))
            with backend._lock:
                entry = backend._sessions[session]
            self.assertIs(entry.video, renderer.created[0][2])
            frame = bytes(640)
            backend.push_pcm("renderer-allocated", session, 1, frame)
            self.assertEqual(entry.video.received_pcm, [frame])
            receipt = backend.stop("renderer-allocated", session, 1)
            self.assertTrue(receipt.audio_stopped)
            self.assertTrue(receipt.video_stopped)
            self.assertEqual(renderer.created[0][2].readyState, "ended")
            self.assertFalse(backend._sessions)
        finally:
            backend.shutdown()

    def test_failed_create_waits_for_model_cleanup(self):
        from aiortc import VideoStreamTrack
        class Track(VideoStreamTrack):
            def __init__(self):
                super().__init__()
                self.cleanup = threading.Event()

            def bind_audio_track(self, audio):
                raise RuntimeError("bind failed")

            def push_pcm(self, pcm):
                raise AssertionError("failed CREATE cannot publish")

            def wait_quiesced(self, timeout):
                if self.readyState != "ended":
                    raise AssertionError("cleanup before STOP")
                self.cleanup.set()
                return True

        track = Track()

        class Renderer:
            def ready(self):
                return True

            def create_video_track(self, operation_id, generation):
                return track

        backend = AiortcSenderBackend(timeout=2, video_renderer=Renderer())
        try:
            with self.assertRaisesRegex(RuntimeError, "bind failed"):
                backend.allocate("failed-model-create", 1)
            self.assertTrue(track.cleanup.is_set())
            self.assertFalse(backend._sessions)
            self.assertFalse(backend._completed_stops)
        finally:
            backend.shutdown()

    def test_successful_loop_call(self):
        backend = AiortcSenderBackend(timeout=2.0)
        try:
            self.assertEqual(backend._call(asyncio.sleep(0, result="ok")), "ok")
        finally:
            backend.shutdown()

    def test_shutdown_closes_provider_loop_and_is_idempotent(self):
        backend = AiortcSenderBackend(timeout=0.2)
        loop = backend._loop
        thread = backend._thread
        backend.shutdown()
        self.assertTrue(loop.is_closed())
        self.assertFalse(thread.is_alive())
        backend.shutdown()
        self.assertTrue(loop.is_closed())

    def test_owner_cancellation_interrupts_provider_wait_before_backend_deadline(self):
        backend = AiortcSenderBackend(timeout=2.0)
        started = threading.Event()
        cancellation = threading.Event()
        failures = []

        async def pending_operation():
            started.set()
            await asyncio.sleep(5.0)

        def run():
            try:
                backend._call(
                    pending_operation(),
                    cancel_requested=cancellation,
                    cancel_identity=("cancelled-create", 1),
                    timeout=2.0,
                )
            except Exception as error:
                failures.append(error)

        task = threading.Thread(target=run, name="test-aiortc-cancel")
        try:
            task.start()
            self.assertTrue(started.wait(1), "provider coroutine did not start")
            cancellation.set()
            task.join(0.5)
            self.assertFalse(task.is_alive(), "provider transport ignored owner cancellation")
            self.assertEqual(len(failures), 1)
            self.assertRegex(str(failures[0]), "cancelled; STOP unconfirmed")
        finally:
            cancellation.set()
            task.join(1)
            backend.shutdown()

    def test_cancelled_worker_future_does_not_confirm_stop(self):
        from concurrent.futures import Future
        from unittest.mock import patch

        backend = AiortcSenderBackend(timeout=0.2)
        cancelled = Future()
        cancelled.cancel()

        def fake_submit(coroutine, loop):
            coroutine.close()
            return cancelled

        try:
            with patch(
                "rt1_aiortc_backend.asyncio.run_coroutine_threadsafe",
                side_effect=fake_submit,
            ):
                with self.assertRaisesRegex(RuntimeError, "cancelled; STOP unconfirmed"):
                    backend._call(asyncio.sleep(0))
        finally:
            backend.shutdown()

    def test_timed_out_operation_is_cancelled_without_false_stop(self):
        backend = AiortcSenderBackend(timeout=0.2)
        started = threading.Event()
        cancelled = threading.Event()
        late_effect = threading.Event()

        async def pending_operation():
            started.set()
            try:
                await asyncio.sleep(1.0)
                late_effect.set()
            finally:
                cancelled.set()

        try:
            with self.assertRaisesRegex(RuntimeError, "STOP unconfirmed"):
                backend._call(pending_operation())
            self.assertTrue(started.is_set(), "test did not exercise an in-flight operation")
            self.assertTrue(cancelled.wait(2.0), "timed-out operation was not cancelled")
            self.assertFalse(late_effect.is_set(), "timed-out operation completed late")
        finally:
            backend.shutdown()


    def test_provider_swallows_cancellation_but_late_create_cannot_publish_sender(self):
        # Simulated non-cooperative aiortc provider, NOT real D-ID evidence.
        # asyncio Future.cancel() alone is insufficient: the provider may
        # swallow CancelledError and complete CREATE after the HTTP deadline.
        from types import SimpleNamespace
        from unittest.mock import patch

        started = threading.Event()
        closed = threading.Event()
        created = []

        class Track:
            def __init__(self):
                self.readyState = "live"

            def stop(self):
                self.readyState = "ended"

        class Peer:
            def __init__(self, configuration):
                self.audio = None
                self.video = None
                self.connectionState = "new"
                created.append(self)

            def addTrack(self, track):
                if self.audio is None:
                    self.audio = track
                else:
                    self.video = track

            async def createOffer(self):
                return object()

            async def setLocalDescription(self, description):
                started.set()
                try:
                    await asyncio.sleep(5)
                except asyncio.CancelledError:
                    # Deliberately ignore cancellation, as an uncooperative
                    # provider implementation may do during network teardown.
                    await asyncio.sleep(0.05)

            async def close(self):
                self.connectionState = "closed"
                closed.set()

        fake_aiortc = SimpleNamespace(
            AudioStreamTrack=Track,
            VideoStreamTrack=Track,
            RTCPeerConnection=Peer,
            RTCConfiguration=lambda **kwargs: kwargs,
            RTCIceServer=lambda **kwargs: kwargs,
        )
        backend = AiortcSenderBackend(timeout=0.2)
        try:
            # The PCM track factory also imports aiortc.mediastreams and av;
            # keep this fake transport self-contained without real RTP.
            fake_streams = SimpleNamespace(MediaStreamError=RuntimeError)
            fake_av = SimpleNamespace(AudioFrame=object)
            with patch.dict(sys.modules, {
                "aiortc": fake_aiortc,
                "aiortc.mediastreams": fake_streams,
                "av": fake_av,
            }):
                with self.assertRaisesRegex(RuntimeError, "timed out; STOP unconfirmed"):
                    backend.allocate("late-create", 1)
                self.assertTrue(started.is_set(), "CREATE did not reach the provider")
                self.assertTrue(closed.wait(2), "late CREATE failed to close its peer")
                self.assertEqual(len(created), 1)
                self.assertEqual(created[0].audio.readyState, "ended")
                self.assertEqual(created[0].video.readyState, "ended")
                self.assertEqual(backend._sessions, {}, "revoked CREATE published a sender")
        finally:
            backend.shutdown()


    def test_timeout_after_sender_registration_stops_both_tracks_and_peer(self):
        # Regression for timeout landing after the provider's last cancellation
        # check but before its CREATE future is delivered to the caller.
        # This is a simulated peer, not evidence of D-ID remote RTP STOP.
        from rt1_aiortc_backend import _Session

        registered = threading.Event()
        peer_closed = threading.Event()
        cancel_requested = threading.Event()

        class Track:
            def __init__(self):
                self.readyState = "live"

            def stop(self):
                self.readyState = "ended"

        class Peer:
            connectionState = "connected"

            async def close(self):
                self.connectionState = "closed"
                peer_closed.set()

        backend = AiortcSenderBackend(timeout=0.2)
        audio, video, peer = Track(), Track(), Peer()
        session_id = backend.recovery_session_id("late-registered", 1)

        async def register_then_stall():
            with backend._lock:
                backend._sessions[session_id] = _Session(
                    peer, audio, video, "late-registered", 1
                )
            registered.set()
            await asyncio.sleep(30)

        try:
            with self.assertRaisesRegex(RuntimeError, "timed out; STOP unconfirmed"):
                backend._call(
                    register_then_stall(),
                    cancel_requested=cancel_requested,
                    cancel_identity=("late-registered", 1),
                )
            self.assertTrue(registered.is_set())
            self.assertTrue(cancel_requested.is_set())
            self.assertEqual(audio.readyState, "ended")
            self.assertEqual(video.readyState, "ended")
            self.assertTrue(peer_closed.wait(2), "timed-out CREATE peer was not closed")
            # peer.close() signals before _stop removes its registry entry.
            # Wait for the complete cleanup, not just the first close event.
            deadline = time.monotonic() + 2
            while time.monotonic() < deadline:
                with backend._lock:
                    if session_id not in backend._sessions:
                        break
                time.sleep(0.01)
            with backend._lock:
                self.assertNotIn(session_id, backend._sessions)
        finally:
            backend.shutdown()


    def test_stop_timeout_with_late_verified_close_is_reconcilable(self):
        # A non-cooperative peer may finish close() after the synchronous
        # STOP deadline. The first caller receives NO receipt, but a later
        # retry can recover the verified in-process audio/video shutdown.
        # This is a simulated peer, not remote D-ID evidence.
        from rt1_aiortc_backend import _Session

        closed = threading.Event()

        class Track:
            def __init__(self):
                self.readyState = "live"

            def stop(self):
                self.readyState = "ended"

        class Peer:
            connectionState = "connected"

            async def close(self):
                try:
                    await asyncio.sleep(10)
                except asyncio.CancelledError:
                    await asyncio.sleep(0.05)
                self.connectionState = "closed"
                closed.set()

        backend = AiortcSenderBackend(timeout=0.15)
        session_id = backend.recovery_session_id("late-stop", 1)
        audio, video = Track(), Track()
        with backend._lock:
            backend._sessions[session_id] = _Session(
                Peer(), audio, video, "late-stop", 1
            )
        try:
            with self.assertRaisesRegex(RuntimeError, "timed out; STOP unconfirmed"):
                backend.stop("late-stop", session_id, 1)
            self.assertEqual(audio.readyState, "ended")
            self.assertEqual(video.readyState, "ended")
            self.assertTrue(closed.wait(2), "late peer close did not complete")
            deadline = time.monotonic() + 2
            while time.monotonic() < deadline:
                with backend._lock:
                    if session_id in backend._completed_stops:
                        break
                time.sleep(0.01)
            receipt = backend.stop("late-stop", session_id, 1)
            self.assertTrue(receipt.audio_stopped and receipt.video_stopped)
            self.assertNotIn(session_id, backend._sessions)
        finally:
            backend.shutdown()


    def test_pre_cancelled_create_never_calls_provider(self):
        # A queued CREATE whose deadline expired before scheduling must not
        # even import/construct the remote transport.
        cancel_requested = threading.Event()
        cancel_requested.set()
        backend = AiortcSenderBackend(timeout=0.2)
        try:
            with self.assertRaises(asyncio.CancelledError):
                asyncio.run(backend._allocate("never-start", 1, cancel_requested))
            self.assertEqual(backend._sessions, {})
        finally:
            backend.shutdown()



class VerifiedStopReconciliationTests(unittest.IsolatedAsyncioTestCase):
    async def test_late_verified_stop_can_be_replayed_only_in_same_worker(self):
        # Simulated aiortc peer. A caller may lose the STOP response after
        # close() succeeds; replay must not leave the durable ledger stuck.
        # This is NOT evidence of a remote D-ID RTP shutdown.
        from rt1_aiortc_backend import _Session

        class Track:
            def __init__(self):
                self.readyState = "live"

            def stop(self):
                self.readyState = "ended"

        class Peer:
            def __init__(self):
                self.connectionState = "connected"
                self.closes = 0

            async def close(self):
                self.closes += 1
                self.connectionState = "closed"

        backend = AiortcSenderBackend(timeout=2)
        session_id = backend.recovery_session_id("op", 1)
        peer = Peer()
        backend._sessions[session_id] = _Session(
            peer, Track(), Track(), "op", 1
        )
        try:
            first = await backend._stop("op", session_id, 1)
            self.assertTrue(first.audio_stopped and first.video_stopped)
            self.assertNotIn(session_id, backend._sessions)
            self.assertEqual(
                await backend._stop("op", session_id, 1), first,
                "verified STOP must survive a lost response in the same worker",
            )
            self.assertEqual(peer.closes, 1)
            with self.assertRaisesRegex(RuntimeError, "STOP unconfirmed"):
                await backend._stop("other", session_id, 1)
            with self.assertRaisesRegex(RuntimeError, "STOP unconfirmed"):
                await backend._stop("op", session_id, 2)
            with self.assertRaisesRegex(RuntimeError, "STOP unconfirmed"):
                await backend._stop("op", "never-allocated", 1)
        finally:
            backend.shutdown()

        # The receipt is deliberately NOT recreated in another process:
        # an absent local peer is not proof of remote sender shutdown.
        restarted = AiortcSenderBackend(timeout=2)
        try:
            with self.assertRaisesRegex(RuntimeError, "STOP unconfirmed"):
                await restarted._stop("op", session_id, 1)
        finally:
            restarted.shutdown()


class SenderStopGateTests(unittest.IsolatedAsyncioTestCase):
    async def test_remote_answer_must_complete_before_confirmed_stop(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        from rt1_aiortc_backend import _Session

        answer_started = asyncio.Event()
        release_answer = asyncio.Event()
        events = []

        class Track:
            readyState = "live"

            def stop(self):
                self.readyState = "ended"
                events.append("track-stop")

        class Peer:
            connectionState = "connected"
            # Supply a valid offer so the post-STOP denial cannot pass merely
            # because the fake peer has no SDP to offer.
            localDescription = SimpleNamespace(type="offer", sdp="v=0\r\n")
            remoteDescription = None

            async def setRemoteDescription(self, description):
                answer_started.set()
                await release_answer.wait()
                self.remoteDescription = description
                events.append("answer")

            async def close(self):
                self.connectionState = "closed"
                events.append("peer-stop")

        backend = AiortcSenderBackend(timeout=2)
        peer = Peer()
        session = _Session(peer, Track(), Track(), "op", 1)
        backend._sessions["session"] = session
        try:
            self.assertEqual(
                (await backend._offer("op", "session", 1))["type"], "offer",
                "test must start with an offerable, authorized session",
            )
            with patch.dict(
                sys.modules,
                {"aiortc": SimpleNamespace(RTCSessionDescription=lambda **values: values)},
            ):
                answer = asyncio.create_task(backend._answer("op", "session", 1, "sdp"))
                await asyncio.wait_for(answer_started.wait(), 1)
                stop = asyncio.create_task(backend._stop("op", "session", 1))
                await asyncio.sleep(0.01)
                self.assertFalse(stop.done(), "STOP raced unfinished SDP answer")
                self.assertTrue(session.closed, "STOP must fence the in-flight answer immediately")
                self.assertEqual(session.audio.readyState, "ended", "audio must stop before stalled SDP releases")
                self.assertEqual(session.video.readyState, "ended", "video must stop before stalled SDP releases")
                self.assertNotIn("peer-stop", events, "peer closure must await in-flight SDP")
                with self.assertRaisesRegex(RuntimeError, "offer not available"):
                    await backend._offer("op", "session", 1)
                release_answer.set()
                with self.assertRaisesRegex(RuntimeError, "revoked during answer"):
                    await asyncio.wait_for(answer, 1)
                receipt = await asyncio.wait_for(stop, 1)
                self.assertTrue(receipt.audio_stopped)
                self.assertTrue(receipt.video_stopped)
                self.assertLess(events.index("answer"), events.index("peer-stop"))
                with self.assertRaises(RuntimeError):
                    await backend._answer("op", "session", 1, "late-sdp")
        finally:
            backend.shutdown()

if __name__ == "__main__":
    unittest.main()
