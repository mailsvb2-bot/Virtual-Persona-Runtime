"""Multi-view atlas and rigid geometry CPU tests."""
import sys
import unittest
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"scripts"))


class MultiviewTest(unittest.TestCase):
    def test_fusion_retains_unseen_texels(self):
        import numpy as np
        from rt1_musetalk_multiview import fuse_atlas
        base=np.full((2,2,3),100,np.uint8)
        views=np.full((2,2,2,3),180,np.uint8)
        confidence=np.zeros((2,2,2))
        confidence[:,0,0]=1
        result=fuse_atlas(base,views,confidence)
        np.testing.assert_array_equal(result[0,0],[180]*3)
        np.testing.assert_array_equal(result[1,1],[100]*3)

    def test_pose_preserves_distances(self):
        import numpy as np
        from rt1_musetalk_multiview import HeadPose,rotate_mesh
        pose=HeadPose()
        matrix=pose.advance("reflective",.3)
        points=np.array([[0,0,0],[1,2,3]],float)
        moved=rotate_mesh(points,matrix,np.zeros(3))
        self.assertAlmostEqual(np.linalg.norm(moved[1]-moved[0]),np.linalg.norm(points[1]-points[0]))
        self.assertFalse(np.allclose(matrix,np.eye(3)))
