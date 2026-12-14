"""Hermetic contract for the opt-in real MuseTalk renderer composition root.

GPU inference and live A/V timing require a separately measured CUDA host.
No synthetic renderer is allowed to authorize production publication.
"""
import asyncio
from fractions import Fraction
import os
from pathlib import Path
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import rt1_musetalk_renderer as model


class MuseTalkFactoryTest(unittest.TestCase):
    def test_not_configured_never_creates_renderer(self):
        with patch.dict(os.environ, {}, clear=True):
            self.assertIsNone(model.renderer_from_environment())

    def test_unknown_renderer_never_falls_back_to_diagnostic(self):
        with patch.dict(os.environ, {"RT1_VIDEO_RENDERER": "unknown-model"}, clear=True):
            with self.assertRaisesRegex(ValueError, "unsupported"):
                model.renderer_from_environment()

    def test_misconfigured_model_requires_paths(self):
        with patch.dict(os.environ, {"RT1_VIDEO_RENDERER": "musetalk-v15"}, clear=True):
            with self.assertRaises(KeyError):
                model.renderer_from_environment()

    def test_opt_in_receives_explicit_model_asset_paths(self):
        with patch.dict(os.environ, {
            "RT1_VIDEO_RENDERER": "musetalk-v15",
            "RT1_MUSETALK_ROOT": "/srv/musetalk",
            "RT1_MUSETALK_AVATAR_DIR": "/srv/avatar/persona",
            "RT1_MUSETALK_PERSONA_ID": "persona-a",
            "RT1_MUSETALK_PERSONA_VERSION": "3",
            "RT1_MUSETALK_GPU_ID": "2",
        }, clear=True), patch.object(model, "MuseTalkRenderer") as renderer:
            result = model.renderer_from_environment()
            renderer.assert_called_once_with(
                "/srv/musetalk", "/srv/avatar/persona",
                persona_id="persona-a", persona_version=3, gpu_id=2
            )
            self.assertIs(result, renderer.return_value)

    def test_prepared_job_rejects_ambiguous_avatar_source(self):
        with patch.dict(os.environ, {
            "RT1_VIDEO_RENDERER": "musetalk-v15",
            "RT1_MUSETALK_ROOT": "/srv/musetalk",
            "RT1_MUSETALK_AVATAR_DIR": "/srv/avatar",
            "RT1_MUSETALK_PREPARATION_JOB": "a" * 32,
            "RT1_MUSETALK_PERSONA_ID": "persona-a",
            "RT1_MUSETALK_PERSONA_VERSION": "1",
        }, clear=True), patch.object(model, "MuseTalkRenderer") as renderer:
            with self.assertRaisesRegex(ValueError, "ambiguous"):
                model.renderer_from_environment()
            renderer.assert_not_called()

    def test_local_source_and_prepared_assets_required_before_importing_cuda(self):
        with tempfile.TemporaryDirectory() as temp:
            source = Path(temp) / "musetalk"
            avatar = Path(temp) / "avatar"
            source.mkdir()
            avatar.mkdir()
            with patch("pathlib.Path.cwd", return_value=source):
                with self.assertRaisesRegex(RuntimeError, "source tree unavailable"):
                    model.MuseTalkRenderer(
                        str(source), str(avatar), persona_id="persona-a",
                        persona_version=3,
                    )

    def test_bound_identity_validation_fails_before_gpu_loading(self):
        with tempfile.TemporaryDirectory() as base:
            for persona_id, version in (
                ("", 1), (" ", 1), ("Ж" * 257, 1),
                ("persona-a", 0), ("persona-a", True),
            ):
                with self.subTest(persona_id=persona_id, version=version):
                    with self.assertRaisesRegex(ValueError, "identity"):
                        model.MuseTalkRenderer(
                            base, base, persona_id=persona_id,
                            persona_version=version,
                        )

    def test_unicode_reviewed_persona_identity_is_accepted_before_asset_probe(self):
        with tempfile.TemporaryDirectory() as temp:
            source, avatar = Path(temp) / "musetalk", Path(temp) / "avatar"
            source.mkdir()
            avatar.mkdir()
            with patch("pathlib.Path.cwd", return_value=source):
                with self.assertRaisesRegex(RuntimeError, "source tree unavailable"):
                    model.MuseTalkRenderer(
                        str(source), str(avatar),
                        persona_id="Говорящая персона", persona_version=2,
                    )

    def test_track_uses_exact_authorized_pcm_window_size(self):
        self.assertEqual(model.SAMPLE_RATE, 16000)
        self.assertEqual(model.SAMPLES_PER_FRAME, 640)
        self.assertEqual(model.CHUNK_FRAMES, 10)
        self.assertEqual(model.CHUNK_FRAMES * model.SAMPLES_PER_FRAME, 6400)
        self.assertEqual(model.PCM_WINDOW_SAMPLES, 6400)
        self.assertEqual(model.PCM_WINDOW_BYTES, 12800)
        self.assertLessEqual(model.MAX_AUDIO_CHUNKS, 4)
        self.assertLessEqual(model.MAX_VIDEO_FRAMES, 25)


class MuseTalkRtpTimingTest(unittest.IsolatedAsyncioTestCase):
    async def test_inferred_video_uses_25_fps_rtp_clock_not_aiortc_default(self):
        import numpy as np

        class PreparedAvatar:
            _prepare_sample = np.zeros((48, 64, 3), dtype=np.uint8)

            def ready(self):
                return True

            def _infer(self, samples, frame_index):
                self.fail("no inference is needed for idle track timestamps")

        avatar = PreparedAvatar()
        track = model._MuseTalkVideoTrack(avatar, "timing", 1)
        try:
            first = await track.recv()
            second = await track.recv()
            self.assertEqual((first.pts, second.pts), (0, 3600))
            self.assertEqual(first.time_base, Fraction(1, 90000))
            self.assertEqual(second.time_base, first.time_base)
            self.assertEqual(model.VIDEO_FPS, 25)
            self.assertEqual(model.VIDEO_FRAME_PTS, 3600)
            self.assertEqual(model.SAMPLES_PER_FRAME * model.VIDEO_FPS,
                             model.SAMPLE_RATE)
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(1.0))


    async def test_idle_uses_silence_frames_and_speech_takes_priority(self):
        import numpy as np

        class PreparedAvatar:
            _prepare_sample = np.zeros((48, 64, 3), dtype=np.uint8)
            _idle_frames = tuple(np.full((48, 64, 3), n, dtype=np.uint8)
                                 for n in (10, 20, 30))

            def ready(self):
                return True

        track = model._MuseTalkVideoTrack(PreparedAvatar(), "idle", 1)
        try:
            values = []
            for _ in range(5):
                frame = await track.recv()
                values.append(int(frame.to_ndarray(format="bgr24")[0, 0, 0]))
            self.assertEqual(values, [10, 20, 30, 20, 10])
            track._frames.put_nowait(np.full((48, 64, 3), 90, dtype=np.uint8))
            speech = await track.recv()
            self.assertEqual(int(speech.to_ndarray(format="bgr24")[0, 0, 0]), 90)
            idle = await track.recv()
            self.assertEqual(int(idle.to_ndarray(format="bgr24")[0, 0, 0]), 10)
            self.assertEqual(idle.pts - speech.pts, model.VIDEO_FRAME_PTS)
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(1.0))

    async def test_stop_during_frame_pacing_never_releases_late_video(self):
        import numpy as np
        from aiortc.mediastreams import MediaStreamError

        class PreparedAvatar:
            _prepare_sample = np.zeros((48, 64, 3), dtype=np.uint8)

            def ready(self):
                return True

        track = model._MuseTalkVideoTrack(PreparedAvatar(), "stop-race", 1)
        try:
            await track.recv()  # Establish the frame clock.
            pending = asyncio.create_task(track.recv())
            await asyncio.sleep(0.005)  # Second frame is paced for 40 ms.
            self.assertFalse(pending.done())
            track.stop()
            with self.assertRaises(MediaStreamError):
                await asyncio.wait_for(pending, timeout=1.0)
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(1.0))


class SpatialGeometryTest(unittest.TestCase):
    def test_similarity_recovers_proper_spatial_transform(self):
        import numpy as np
        from rt1_musetalk_spatial_geometry import similarity
        points = np.array([[0, 0, 0], [1, 0, 0], [0, 1, 0], [0, 0, 1.]])
        rotation = np.array([[0., 1., 0.], [-1., 0., 0.], [0., 0., 1.]])
        target = 1.5 * points @ rotation + [2, 3, 4]
        scale, fitted_rotation, translation = similarity(points, target)
        np.testing.assert_allclose(scale * points @ fitted_rotation + translation, target)
        self.assertAlmostEqual(np.linalg.det(fitted_rotation), 1.0)

    def test_spatial_profile_aggregates_and_validates_geometry(self):
        import numpy as np
        from rt1_musetalk_spatial_geometry import SpatialCalibration, validate_shape
        points = np.random.default_rng(42).uniform(0.1, 0.7, (478, 3))
        calibration = SpatialCalibration()
        for _ in range(30):
            self.assertTrue(calibration.add(points, 1.0))
        result = validate_shape(calibration.finish())
        self.assertEqual(result.shape, (478, 3))
        self.assertAlmostEqual(np.linalg.norm(result[33] - result[263]), 1.0, places=5)

    def test_linear_mesh_fit_uses_real_correspondence_and_basis(self):
        import numpy as np
        from rt1_musetalk_spatial_geometry import retarget_mesh
        vertices = np.array([[0, 0, 0], [1, 0, 0], [0, 1, 0], [0, 0, 1.],
                             [1, 1, 1.]])
        basis = np.zeros((5, 3, 1))
        basis[4, 2, 0] = 0.2
        target = vertices + basis[:, :, 0]
        fitted, coefficients = retarget_mesh(vertices, np.arange(5), target, basis)
        self.assertGreater(coefficients[0], 0)
        self.assertLess(np.linalg.norm(fitted - target), np.linalg.norm(vertices - target))


class DenseMotionTest(unittest.TestCase):
    def test_channels_preserve_independent_observed_amplitude(self):
        import numpy as np
        from rt1_musetalk_dense_motion import CHANNELS, summarize
        rows = np.zeros((100, len(CHANNELS)))
        rows[:, 0] = 0.4 + 0.3 * np.sin(np.linspace(0, 12, 100))
        rows[:, 1] = 0.2 + 0.1 * np.sin(np.linspace(0, 12, 100))
        profile = summarize(rows)
        self.assertGreater(profile["eyeBlinkRight"]["gain"], profile["eyeBlinkLeft"]["gain"])
        with self.assertRaises(ValueError):
            summarize(rows[:10])


class MotionProfileTest(unittest.TestCase):
    def test_normalization_removes_translation_scale_and_roll(self):
        import numpy as np
        from rt1_musetalk_motion_profile import normalize
        points = np.array([(40, 35), (100, 37), (67, 58), (49, 80), (91, 83)])
        angle = 0.1
        rotation = np.array([[np.cos(angle), -np.sin(angle)],
                             [np.sin(angle), np.cos(angle)]])
        np.testing.assert_allclose(normalize(points),
                                   normalize(points @ rotation.T * 1.4 + 30),
                                   atol=1e-8)

    def test_estimation_retains_observed_bilateral_motion(self):
        import numpy as np
        from rt1_musetalk_motion_profile import estimate
        phases = np.linspace(0, 12, 100)
        profile = estimate(np.column_stack((0.05 * np.sin(phases),
                                            0.015 * np.sin(phases))))
        self.assertGreater(profile["gain"][0], profile["gain"][1])
        self.assertEqual(profile["observations"], 100)
        with self.assertRaises(ValueError):
            estimate(np.zeros((40, 2)))


class LandmarkMotionTest(unittest.TestCase):
    def test_geometry_rejects_invalid_and_preserves_asymmetry(self):
        from rt1_musetalk_landmark_motion import geometry
        points = [(40, 35), (100, 37), (67, 58), (49, 80), (91, 83)]
        self.assertEqual(geometry(points, 140, 120), tuple(points))
        self.assertIsNone(geometry(points, 60, 120))

    def test_corner_motion_protects_central_lips(self):
        try:
            __import__("cv2")
        except ImportError:
            self.skipTest("OpenCV is required for landmark motion")
        import numpy as np
        from rt1_musetalk_landmark_motion import LandmarkMotion, geometry
        points = geometry([(40, 35), (100, 37), (67, 58), (49, 80), (91, 83)], 140, 120)
        frame = np.random.default_rng(42).integers(0, 256, (120, 140, 3), dtype=np.uint8)
        motion = LandmarkMotion((points,))
        output = motion.apply([frame] * 25, 0, "joyful")
        self.assertFalse(np.array_equal(output[-1], frame))
        self.assertTrue(np.array_equal(output[-1][72:91, 55:85], frame[72:91, 55:85]))
        self.assertTrue(np.array_equal(output[-1][95:], frame[95:]))
        self.assertIs(LandmarkMotion(()).apply([frame], 0, "joyful")[0], frame)


class UpperFaceMotionTest(unittest.TestCase):
    def test_missing_calibration_does_not_change_frames(self):
        import numpy as np
        frame = np.zeros((64, 64, 3), dtype=np.uint8)
        motion = model._UpperFaceMotion(())
        frames = [frame]
        self.assertIs(motion.apply(frames, 0, "joyful"), frames)

    def test_gaze_and_cheek_preserve_lower_face(self):
        try:
            __import__("cv2")
        except ImportError:
            self.skipTest("OpenCV is required for image-space motion")
        import numpy as np
        rng = np.random.default_rng(42)
        frame = rng.integers(0, 256, (120, 160, 3), dtype=np.uint8)
        eyes = ((50, 40, 24, 20, 66), (110, 40, 24, 20, 66))
        motion = model._UpperFaceMotion((eyes,))
        output = motion.apply([frame] * 25, 0, "playful")
        self.assertTrue(any(not np.array_equal(item, frame) for item in output))
        self.assertTrue(all(np.array_equal(item[66:], frame[66:]) for item in output))
        self.assertGreater(motion._gaze_x, 0)
        self.assertGreater(motion._cheek, 0)
        previous = motion._cheek
        motion.apply([frame] * 25, 0, "neutral")
        self.assertLess(motion._cheek, previous)

    def test_semantic_targets_are_independent_and_bounded(self):
        targets = model._UpperFaceMotion.TARGETS
        self.assertNotEqual(targets["joyful"], targets["serious"])
        self.assertNotEqual(targets["empathetic"], targets["playful"])
        for closure, brow in targets.values():
            self.assertTrue(0 <= closure <= 0.2)
            self.assertTrue(-0.15 <= brow <= 0.15)


class AcousticHeadMotionTest(unittest.TestCase):
    def test_silence_preserves_frames_and_speech_motion_is_bounded(self):
        import numpy as np

        motion = model._AcousticHeadMotion()
        frame = np.repeat(np.arange(480, dtype=np.uint16)[:, None, None] % 256,
                          64, axis=1).astype(np.uint8)
        frame = np.repeat(frame, 3, axis=2)
        frames = [frame.copy() for _ in range(model.CHUNK_FRAMES)]
        silence = np.zeros(model.PCM_WINDOW_SAMPLES, dtype=np.int16)
        silent = motion.apply(frames, silence)
        self.assertTrue(all(np.array_equal(item, frame) for item in silent))
        speech = np.full(model.PCM_WINDOW_SAMPLES, 28000, dtype=np.int16)
        moving = motion.apply(frames, speech)
        self.assertTrue(any(not np.array_equal(item, frame) for item in moving))
        for item in moving:
            self.assertEqual(item.shape, frame.shape)
            self.assertTrue(any(np.array_equal(item[shift:], frame[:480-shift])
                                for shift in range(4)))
        motion.reset()
        self.assertTrue(all(np.array_equal(item, frame)
                            for item in motion.apply(frames, silence)))


class MuseTalkPcmWindowTest(unittest.TestCase):
    def _track(self):
        import numpy as np

        class FakeGpu:
            _prepare_sample = np.zeros((48, 64, 3), dtype=np.uint8)

            def __init__(self):
                self.sample_lengths = []

            def ready(self):
                return True

            def _infer(self, samples, start_frame):
                self.sample_lengths.append(len(samples))
                if len(samples) != model.PCM_WINDOW_SAMPLES:
                    raise ValueError("incorrect PCM window")
                return [self._prepare_sample.copy() for _ in range(model.CHUNK_FRAMES)]

        class Audio:
            def __init__(self):
                self.received = []
                self.sent = threading.Event()

            def push_pcm(self, pcm):
                self.received.append(pcm)
                self.sent.set()

        gpu = FakeGpu()
        audio = Audio()
        track = model._MuseTalkVideoTrack(gpu, "pcm-window", 1)
        track.bind_audio_track(audio)
        return gpu, audio, track

    def test_400ms_window_is_12800_bytes_not_6400(self):
        gpu, audio, track = self._track()
        try:
            pcm = bytes([1, 0]) * model.PCM_WINDOW_SAMPLES
            self.assertEqual(len(pcm), 12_800)
            track.push_pcm(pcm)
            self.assertTrue(audio.sent.wait(2.0))
            self.assertEqual(gpu.sample_lengths, [6400])
            self.assertEqual(audio.received, [pcm])
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(2.0))

    def test_final_short_fragment_is_padded_only_at_utterance_end(self):
        gpu, audio, track = self._track()
        try:
            first = bytes([1, 0]) * 3200  # 200ms, not a full MuseTalk window
            last = bytes([2, 0]) * 320     # 20ms: canonical final marker
            track.push_pcm(first)
            self.assertFalse(audio.sent.wait(0.05))
            track.push_pcm(last, final=True)
            self.assertTrue(audio.sent.wait(2.0))
            self.assertEqual(gpu.sample_lengths, [6400])
            expected = first + last
            self.assertEqual(audio.received, [
                expected + bytes(model.PCM_WINDOW_BYTES - len(expected))
            ])
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(2.0))


    def test_one_rtp_audio_failure_does_not_poison_shared_cuda_model(self):
        gpu, audio, track = self._track()
        gpu._healthy = True
        def reject_pcm(_pcm):
            raise RuntimeError("remote audio sender backpressure")
        audio.push_pcm = reject_pcm
        try:
            track.push_pcm(bytes(12800))
            for _ in range(100):
                if track.render_failed():
                    break
                time.sleep(0.01)
            self.assertTrue(track.render_failed())
            self.assertTrue(gpu._healthy)
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(2.0))

    def test_missing_session_audio_binding_does_not_poison_shared_gpu(self):
        gpu, audio, track = self._track()
        gpu._healthy = True
        # Deliberately undo the session binding. A malformed allocation must
        # fail this track only, never disable other visitors' shared model.
        track._audio_track = None
        try:
            track.push_pcm(bytes(12800))
            for _ in range(100):
                if track.render_failed():
                    break
                time.sleep(0.01)
            self.assertTrue(track.render_failed())
            self.assertTrue(gpu._healthy)
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(2.0))

    def test_non_runtime_audio_sender_failure_is_session_local(self):
        gpu, audio, track = self._track()
        gpu._healthy = True
        def reject_pcm(_pcm):
            raise ValueError("session-local RTP encoder error")
        audio.push_pcm = reject_pcm
        try:
            track.push_pcm(bytes(12800))
            for _ in range(100):
                if track.render_failed():
                    break
                time.sleep(0.01)
            self.assertTrue(track.render_failed())
            self.assertTrue(gpu._healthy)
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(2.0))

    def test_actual_inference_exception_poison_shared_model(self):
        gpu, audio, track = self._track()
        gpu._healthy = True
        def broken_model(_samples, _frame):
            raise RuntimeError("CUDA inference failed")
        gpu._infer = broken_model
        try:
            track.push_pcm(bytes(12800))
            for _ in range(100):
                if track.render_failed():
                    break
                time.sleep(0.01)
            self.assertTrue(track.render_failed())
            self.assertFalse(gpu._healthy)
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(2.0))


if __name__ == "__main__":
    unittest.main()
