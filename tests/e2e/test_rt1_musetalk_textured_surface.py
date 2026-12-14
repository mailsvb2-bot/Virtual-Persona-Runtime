"""CPU reference surface regression tests, no GPU or neural model claims."""
import sys
import unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))


class TexturedSurfaceTest(unittest.TestCase):
    def test_depth_occlusion_and_texture(self):
        import numpy as np
        from rt1_musetalk_textured_surface import rasterize
        vertices = np.array([[1,1,2],[6,1,2],[1,6,2],[1,1,1],[6,1,1],[1,6,1]], float)
        faces = np.array([[0,1,2],[3,4,5]])
        uv = np.array([[[0,0]]*3,[[1,1]]*3],float)
        texture = np.zeros((2,2,3),np.uint8)
        texture[1,0] = [255,0,0]
        texture[0,1] = [0,255,0]
        camera = np.column_stack((np.eye(3),np.zeros(3)))
        rgb, alpha, depth = rasterize(vertices,faces,uv,texture,camera,(8,8),[0,0,1],[1,1])
        np.testing.assert_array_equal(rgb[2,2],[0,255,0])
        self.assertEqual(depth[2,2],1)
        self.assertEqual(alpha[7,7],0)

    def test_cancelled_surface_never_produces_frame(self):
        import threading
        import numpy as np
        from rt1_musetalk_textured_surface import rasterize
        stop = threading.Event()
        stop.set()
        with self.assertRaises(InterruptedError):
            rasterize(np.array([[0,0,1],[2,0,1],[0,2,1]]),np.array([[0,1,2]]),
                      np.zeros((1,3,2)),np.zeros((2,2,3),np.uint8),
                      np.column_stack((np.eye(3),np.zeros(3))),(4,4),[0,0,1],[1],stop=stop)
