"""CPU contracts for anatomical attachments and bounded neural residual."""
import io
import sys
import unittest
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"scripts"))


class AnatomyAppearanceTest(unittest.TestCase):
    def test_attachment_inherits_skin_motion_and_local_expression(self):
        import numpy as np
        from rt1_musetalk_anatomy import Anatomy, PARTS
        n = len(PARTS)*3
        buf = io.BytesIO()
        basis = np.zeros((n,3,1))
        basis[0,1,0] = 2
        np.savez(buf,vertices=np.zeros((n,3)),triangles=np.arange(n).reshape(-1,3),
                 uv=np.zeros((len(PARTS),3,2)),opacity=np.ones(len(PARTS)),
                 part_ids=np.arange(len(PARTS)),anchors=np.zeros((n,4),int),
                 anchor_weights=np.full((n,4),.25),expression_basis=basis)
        anatomy = Anatomy(buf.getvalue(),1,1)
        neutral = np.zeros((5023,3))
        animated = neutral.copy()
        animated[0,0] = 1
        result = anatomy.deform(neutral,animated,[.5])
        np.testing.assert_array_equal(result[0],[1,1,0])
        np.testing.assert_array_equal(result[1],[1,0,0])

    def test_restoration_protects_unmasked_pixels_and_limits_residual(self):
        import numpy as np
        from rt1_musetalk_appearance import blend_residual
        frame = np.full((4,4,3),100,np.uint8)
        alpha = np.zeros((4,4))
        alpha[1,1] = 1
        alpha[1,2] = .5
        result = blend_residual(frame,np.full((4,4,3),250),alpha,(0,0,4,4),20)
        self.assertEqual(result[1,1,0],120)
        self.assertEqual(result[1,2,0],110)
        self.assertEqual(result[2,2,0],100)
