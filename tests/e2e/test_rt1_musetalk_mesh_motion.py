"""CPU contract tests; no claim of native SDK or GPU acceptance."""
import sys
import unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))


class MeshMotionTest(unittest.TestCase):
    def test_explicit_mapping_moves_only_selected_vertices(self):
        import numpy as np
        from rt1_musetalk_mesh_motion import transfer
        vertices = np.zeros((5023, 3))
        basis = np.zeros((5023, 3, 2))
        basis[33, 1, 0] = 2
        basis[263, 0, 1] = 3
        result = transfer(vertices, basis, np.eye(2), [[.5, .25]])
        self.assertAlmostEqual(result[0, 33, 1], 1)
        self.assertAlmostEqual(result[0, 263, 0], .75)
        self.assertEqual(np.count_nonzero(result), 2)
        with self.assertRaises(ValueError):
            transfer(vertices, basis, np.eye(2), [[float("nan"), 0]])
