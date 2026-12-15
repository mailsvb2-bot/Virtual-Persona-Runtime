"""Model-neutral track tests with a buffered session, no GPU claims."""
import sys
import threading
import unittest
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"scripts"))
from rt1_model_video_track import ModelVideoTrack,PCM_WINDOW_BYTES


class ModelTrackTest(unittest.TestCase):
    def test_buffered_model_releases_matching_pcm_only_after_frames(self):
        import numpy as np
        class Session:
            def __init__(self):
                self.calls=[]
                self.closed=False
            def push(self,pcm,intent,final,stop):
                self.calls.append((intent,final))
                if not final:
                    return []
                return [[np.zeros((16,16,3),np.uint8) for _ in range(10)] for _ in range(2)]
            def close(self):
                self.closed=True
        session=Session()
        class Renderer:
            _prepare_sample=np.zeros((16,16,3),np.uint8)
            _healthy=True
            def ready(self):
                return self._healthy
            def open_frame_session(self,*_):
                return session
        class Audio:
            def __init__(self):
                self.payloads=[]
                self.sent=threading.Event()
            def push_pcm(self,pcm):
                self.payloads.append(pcm)
                if len(self.payloads)==2:
                    self.sent.set()
        audio=Audio()
        track=ModelVideoTrack(Renderer(),"test",1)
        try:
            track.bind_audio_track(audio)
            a,b=bytes(PCM_WINDOW_BYTES),bytes([1])*PCM_WINDOW_BYTES
            track.push_pcm(a,intent="neutral")
            self.assertFalse(audio.sent.wait(.05))
            track.push_pcm(b,final=True,intent="joyful")
            self.assertTrue(audio.sent.wait(2))
            self.assertEqual(audio.payloads,[a,b])
            self.assertEqual(session.calls,[("neutral",False),("joyful",True)])
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(2))
        self.assertTrue(session.closed)


    def test_thread_start_failure_releases_model_session(self):
        import numpy as np
        from unittest.mock import Mock, patch
        renderer = Mock()
        renderer.window_frames = 10
        renderer._prepare_sample = np.zeros((16,16,3), np.uint8)
        session = renderer.open_frame_session.return_value
        with patch("rt1_model_video_track.threading.Thread.start",
                   side_effect=RuntimeError("thread unavailable")):
            with self.assertRaisesRegex(RuntimeError, "thread unavailable"):
                ModelVideoTrack(renderer, "test", 1)
        session.close.assert_called_once_with()

    def test_revocation_during_inference_does_not_release_audio(self):
        import numpy as np
        from unittest.mock import Mock
        renderer = Mock()
        renderer.window_frames = 10
        renderer._prepare_sample = np.zeros((16,16,3), np.uint8)
        renderer.ready.return_value = True
        session = renderer.open_frame_session.return_value
        def infer(*args):
            renderer.ready.return_value = False
            return [[np.zeros((16,16,3), np.uint8) for _ in range(10)]]
        session.push.side_effect = infer
        audio = Mock()
        track = ModelVideoTrack(renderer, "test", 1)
        try:
            track.bind_audio_track(audio)
            track.push_pcm(bytes(PCM_WINDOW_BYTES), final=True)
            self.assertTrue(track.wait_quiesced(2))
            audio.push_pcm.assert_not_called()
            self.assertTrue(track._frames.empty())
            with self.assertRaisesRegex(RuntimeError, "unavailable"):
                track.push_pcm(bytes(PCM_WINDOW_BYTES))
        finally:
            track.stop()
            self.assertTrue(track.wait_quiesced(2))
        session.close.assert_called_once_with()
