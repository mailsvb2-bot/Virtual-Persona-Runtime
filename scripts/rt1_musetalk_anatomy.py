"""Approved anatomical attachments for the existing FLAME surface.

Each attachment has explicit skinning weights and a shared expression basis.
No generic eye/teeth geometry is silently substituted for the owner's assets.
All parts are depth tested together by TexturedSurface.
"""
import io
import numpy as np

PARTS = ("left_eye", "right_eye", "left_lid", "right_lid", "upper_teeth",
         "lower_teeth", "tongue", "oral_cavity")


class Anatomy:
    def __init__(self, raw, expression_count, face_count):
        with np.load(io.BytesIO(raw), allow_pickle=False) as data:
            if set(data.files) != {"vertices", "triangles", "uv", "opacity", "part_ids",
                                   "anchors", "anchor_weights", "expression_basis"}:
                raise ValueError("unexpected anatomical asset fields")
            self.vertices = data["vertices"].astype(np.float64)
            self.triangles = data["triangles"]
            self.uv = data["uv"]
            self.opacity = data["opacity"]
            self.parts = data["part_ids"]
            self.anchors = data["anchors"]
            self.anchor_weights = data["anchor_weights"].astype(np.float64)
            self.basis = data["expression_basis"].astype(np.float64)
        n = len(self.vertices)
        f = len(self.triangles)
        if (self.vertices.shape != (n, 3) or not 1 <= n <= 14977
                or self.triangles.shape != (f, 3) or not 1 <= f <= 40000-face_count
                or self.triangles.dtype.kind not in "iu" or np.min(self.triangles) < 0
                or np.max(self.triangles) >= n or self.parts.shape != (f,)
                or self.parts.dtype.kind not in "iu"
                or set(self.parts.tolist()) != set(range(len(PARTS)))
                or self.uv.shape != (f,3,2) or self.opacity.shape != (f,)
                or self.anchors.shape != (n,4) or self.anchors.dtype.kind not in "iu"
                or np.min(self.anchors) < 0 or np.max(self.anchors) >= 5023
                or self.anchor_weights.shape != (n,4)
                or np.min(self.anchor_weights) < 0
                or not np.allclose(self.anchor_weights.sum(axis=1),1,atol=1e-6)
                or self.basis.shape != (n,3,expression_count)
                or not all(np.isfinite(a).all() for a in
                           (self.vertices,self.uv,self.opacity,self.anchor_weights,self.basis))
                or np.min(self.uv)<0 or np.max(self.uv)>1
                or np.min(self.opacity)<0 or np.max(self.opacity)>1):
            raise ValueError("invalid anatomical attachment contract")
        # A vertex cannot bridge disconnected anatomical parts.
        ownership = np.full(n,-1,dtype=int)
        for part in range(len(PARTS)):
            indices = np.unique(self.triangles[self.parts==part])
            if np.any(ownership[indices] != -1):
                raise ValueError("anatomical parts share vertices")
            ownership[indices] = part
        if np.any(ownership < 0):
            raise ValueError("unused anatomical vertices")

    def deform(self, neutral, animated, coefficients):
        displacement = animated-neutral
        inherited = np.sum(displacement[self.anchors]*self.anchor_weights[:,:,None],axis=1)
        local = np.einsum("vck,k->vc",self.basis,coefficients)
        result = self.vertices+inherited+local
        if not np.isfinite(result).all():
            raise ValueError("invalid anatomical deformation")
        return result
