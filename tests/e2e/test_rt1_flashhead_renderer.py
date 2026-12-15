import sys
import unittest
import threading
from pathlib import Path
from unittest.mock import patch
sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"scripts"))
from rt1_flashhead_renderer import FlashHeadSession,require_pin
import rt1_video_model_connector as connector


class FlashHeadContractTest(unittest.TestCase):
    def test_selects_original_factory(self):
        with patch.dict("os.environ",{"RT1_VIDEO_RENDERER":"soulx-flashhead-lite"},clear=True), \
                patch("rt1_flashhead_renderer.create_flashhead_renderer") as create:
            self.assertIs(connector.renderer_from_environment(),create.return_value)

    def test_native_cache_persists_and_resets_per_session(self):
        import numpy as np
        class Renderer:
            cache_samples=640*200
            window_frames=24
            resets=0
            released=0
            def reset(self): self.resets+=1
            def generate(self,cache): return list(cache)
            def release_session(self): self.released+=1
        r=Renderer()
        session=FlashHeadSession(r)
        stop=threading.Event()
        a=session.push(np.ones(24*640,dtype=np.int16)*16384,None,False,stop)[0]
        b=session.push(np.ones(24*640,dtype=np.int16)*8192,None,True,stop)[0]
        self.assertEqual(a[-1],.5)
        self.assertEqual(b[-24*640-1],.5)
        self.assertEqual(b[-1],.25)
        self.assertEqual(r.resets,1)
        stop.set()
        self.assertEqual(session.push(np.zeros(24*640,dtype=np.int16),None,True,stop),[])
        session.close()
        session.close()
        self.assertEqual(r.released,1)

    def test_pin_mismatch(self):
        with self.assertRaises(ValueError): require_pin("a"*64,"b"*64)
