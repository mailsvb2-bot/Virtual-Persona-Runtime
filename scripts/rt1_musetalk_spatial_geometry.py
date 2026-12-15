"""CPU spatial calibration for the existing approved Persona motion profile.

MediaPipe normalized xyz are relative model-space coordinates, not metric
anatomical ground truth. This module does not claim FLAME or NVIDIA inference.
It provides a deterministic, bounded 3D fitting primitive for approved assets.
"""
import numpy as np

LANDMARK_COUNT = 478
# Stable upper-nose and outer-eye anchors, excluding lips, iris and jaw.
ANCHORS = (6, 168, 197, 195, 33, 263, 133, 362)


def similarity(source, target):
    """Least-squares proper 3D similarity (row-vector convention)."""
    source = np.asarray(source, dtype=np.float64)
    target = np.asarray(target, dtype=np.float64)
    if (source.shape != target.shape or source.ndim != 2 or source.shape[1] != 3
            or len(source) < 4 or not np.isfinite(source).all()
            or not np.isfinite(target).all()):
        raise ValueError("invalid spatial correspondences")
    a = source - source.mean(axis=0)
    b = target - target.mean(axis=0)
    variance = float(np.sum(a * a))
    if variance < 1e-10 or np.linalg.matrix_rank(a) < 2:
        raise ValueError("degenerate spatial correspondences")
    u, singular, vt = np.linalg.svd(a.T @ b)
    signs = np.ones(3)
    if np.linalg.det(u @ vt) < 0:
        signs[-1] = -1
    rotation = (u * signs) @ vt
    scale = float(np.dot(singular, signs) / variance)
    if not np.isfinite(scale) or not 0.1 <= scale <= 10:
        raise ValueError("invalid spatial scale")
    translation = target.mean(axis=0) - scale * source.mean(axis=0) @ rotation
    return scale, rotation, translation


class SpatialCalibration:
    """Aggregate pose-normalized shape; never persist the video sequence."""
    def __init__(self):
        self._reference = None
        self._sum = None
        self.count = 0

    def add(self, landmarks, aspect):
        points = np.asarray(landmarks, dtype=np.float64)
        if (points.shape != (LANDMARK_COUNT, 3) or not np.isfinite(points).all()
                or np.max(np.abs(points)) > 4 or not 0.1 <= aspect <= 10
                or self.count >= 750):
            return False
        # MediaPipe z scales with normalized x, y uses image height.
        points = points.copy()
        points[:, 1] /= aspect
        anchors = points[list(ANCHORS)]
        if np.linalg.matrix_rank(anchors - anchors.mean(axis=0)) < 2:
            return False
        if self._reference is None:
            self._reference = anchors.copy()
            self._sum = np.zeros_like(points)
        try:
            scale, rotation, translation = similarity(anchors, self._reference)
        except ValueError:
            return False
        aligned = scale * points @ rotation + translation
        residual = np.sqrt(np.mean(np.sum((aligned[list(ANCHORS)] - self._reference)**2, axis=1)))
        eye_span = np.linalg.norm(self._reference[4] - self._reference[5])
        if eye_span < 0.01 or residual > 0.08 * eye_span:
            return False
        self._sum += aligned
        self.count += 1
        return True

    def finish(self):
        if self.count < 30:
            raise ValueError("insufficient spatial observations")
        shape = self._sum / self.count
        center = (shape[33] + shape[263]) / 2
        scale = np.linalg.norm(shape[33] - shape[263])
        if scale < 0.01:
            raise ValueError("invalid individual geometry")
        return {"schema": 1, "coordinates": np.round((shape - center) / scale, 6).tolist(),
                "observations": self.count}


def validate_shape(shape):
    if not isinstance(shape, dict) or shape.get("schema") != 1:
        raise ValueError("invalid spatial calibration schema")
    count = shape.get("observations")
    points = np.asarray(shape.get("coordinates"), dtype=np.float64)
    if (type(count) is not int or not 30 <= count <= 750
            or points.shape != (LANDMARK_COUNT, 3) or not np.isfinite(points).all()
            or np.max(np.abs(points)) > 10
            or not 0.95 <= np.linalg.norm(points[33] - points[263]) <= 1.05):
        raise ValueError("invalid individual spatial geometry")
    return points


def retarget_mesh(vertices, landmark_indices, target_points, basis):
    """Fit an approved linear shape basis to 3D correspondences.

    The caller supplies real licensed template/basis assets and explicit
    topology mapping. No guessed FLAME vertex indices or model weights.
    Returns fitted vertices and regularized shape coefficients.
    """
    vertices = np.asarray(vertices, dtype=np.float64)
    indices = np.asarray(landmark_indices)
    target = np.asarray(target_points, dtype=np.float64)
    basis = np.asarray(basis, dtype=np.float64)
    if (vertices.ndim != 2 or vertices.shape[1] != 3 or len(vertices) > 100000
            or indices.ndim != 1 or indices.dtype.kind not in "iu"
            or len(indices) < 4 or len(indices) > 478
            or len(np.unique(indices)) != len(indices)
            or np.min(indices) < 0 or np.max(indices) >= len(vertices)
            or target.shape != (len(indices), 3)
            or basis.ndim != 3 or basis.shape[:2] != vertices.shape
            or not 1 <= basis.shape[2] <= 300
            or not all(np.isfinite(a).all() for a in (vertices, target, basis))):
        raise ValueError("invalid approved mesh correspondence")
    scale, rotation, translation = similarity(target, vertices[indices])
    aligned = scale * target @ rotation + translation
    design = basis[indices].reshape(-1, basis.shape[2])
    delta = (aligned - vertices[indices]).reshape(-1)
    # Ridge regularization keeps poorly observed shape dimensions bounded.
    system = design.T @ design + 1e-3 * np.eye(basis.shape[2])
    coefficients = np.clip(np.linalg.solve(system, design.T @ delta), -3, 3)
    fitted = vertices + np.einsum("vck,k->vc", basis, coefficients)
    if not np.isfinite(fitted).all():
        raise ValueError("nonfinite fitted geometry")
    return fitted, coefficients
