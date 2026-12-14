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
