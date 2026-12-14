"""CPU camera and UV visibility regression tests."""
import sys
import unittest
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"scripts"))


class AtlasExtractTest(unittest.TestCase):
    def test_camera_fit(self):
        import numpy as np
        from rt1_musetalk_atlas_extract import camera_fit
        x=np.random.default_rng(42).normal(size=(20,3))
        y=x[:,:2]*40+[120,100]
        camera=camera_fit(x,y)
        np.testing.assert_allclose(x@camera[:2,:3].T+camera[:2,3],y,atol=1e-6)

    def test_occluded_triangle_not_sampled(self):
        import numpy as np
        from rt1_musetalk_atlas_extract import sample_atlas
        vertices=np.array([[1,1,1],[9,1,1],[1,9,1],[1,1,2],[9,1,2],[1,9,2]],float)
        faces=np.array([[0,1,2],[3,4,5]])
        uv=np.array([[[0,0],[.5,0],[0,1]],[[.5,0],[1,0],[.5,1]]])
        frame=np.full((12,12,3),150,np.uint8)
        atlas,confidence=sample_atlas(frame,vertices,faces,uv,np.column_stack((np.eye(3),np.zeros(3))),(12,12))
        self.assertGreater(np.count_nonzero(confidence[:,:6]),0)
        self.assertEqual(np.count_nonzero(confidence[:,6:]),0)
