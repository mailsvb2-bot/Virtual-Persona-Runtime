"""Individual landmark-based action channels for the existing MuseTalk renderer.

Five-point YuNet geometry is not a dense 3D muscle model. All coordinates
are derived from the approved portrait; no inferred personality or fabricated
landmarks. Runtime never downloads weights or persists biometric data.
"""
import hashlib
import hmac
import os
from pathlib import Path
import re


def approved_detector():
    """Use a locally approved ONNX face detector; never fetch weights."""
    path = os.environ.get("RT1_FACE_LANDMARK_MODEL", "")
    pin = os.environ.get("RT1_FACE_LANDMARK_SHA256", "")
    if not path and not pin:
        return None
    model = Path(path)
    if (not re.fullmatch(r"[0-9a-f]{64}", pin) or model.is_symlink()
            or not model.is_file() or not 1 <= model.stat().st_size <= 16 * 1024 * 1024):
        raise RuntimeError("approved face landmark model required")
    raw = model.read_bytes()
    if not hmac.compare_digest(hashlib.sha256(raw).hexdigest(), pin):
        raise RuntimeError("face landmark model digest mismatch")
    import cv2
    import numpy as np

    # Load verified bytes, not a second read of a mutable filesystem path.
    return cv2.FaceDetectorYN.create(
        "onnx", np.frombuffer(raw, dtype=np.uint8), np.empty(0, dtype=np.uint8),
        (320, 320), 0.90, 0.3, 10
    )



def calibrate(images):
    detector = approved_detector()
    if detector is None:
        return ()
    regions = []
    for frame in images:
        height, width = frame.shape[:2]
        detector.setInputSize((width, height))
        _, faces = detector.detect(frame)
        if faces is None or len(faces) != 1:
            regions.append(None)
            continue
        regions.append(geometry(faces[0][4:14].reshape(5, 2), width, height))
    return tuple(regions)


def geometry(points, width, height):
    """YuNet order: two eyes, nose, two mouth corners. Image-space sides."""
    import numpy as np

    pts = np.asarray(points, dtype=np.float32)
    if pts.shape != (5, 2) or not np.isfinite(pts).all():
        return None
    if (pts < 0).any() or (pts[:, 0] >= width).any() or (pts[:, 1] >= height).any():
        return None
    eyes = sorted(pts[:2], key=lambda point: point[0])
    corners = sorted(pts[3:], key=lambda point: point[0])
    nose = pts[2]
    distance = float(eyes[1][0] - eyes[0][0])
    mouth_width = float(corners[1][0] - corners[0][0])
    if distance < 20 or not 0.3 * distance <= mouth_width <= 1.5 * distance:
        return None
    if not (eyes[0][0] < nose[0] < eyes[1][0]
            and max(eye[1] for eye in eyes) < nose[1] < min(corner[1] for corner in corners)):
        return None
    return tuple(tuple(float(v) for v in point) for point in (*eyes, nose, *corners))


class LandmarkMotion:
    """Independent left/right cheek and peri-oral action channels.

    Apply smooth local displacements outside a protected central lip region.
    Static geometry preserves measured asymmetry; no claim that a photograph
    reveals the individual's habitual muscle activation.
    """
    TARGETS = {
        "neutral": (0.0, 0.0),
        "empathetic": (0.02, 0.01),
        "joyful": (0.11, 0.055),
        "serious": (-0.025, -0.02),
        "reflective": (0.0, 0.0),
        "playful": (0.08, 0.04),
    }

    def __init__(self, regions, profile=None):
        self._regions = regions
        self._profile = profile
        self._cheek = [0.0, 0.0]
        self._corner = [0.0, 0.0]

    @staticmethod
    def _patch(frame, cx, cy, rx, ry, lift, protected):
        import cv2
        import numpy as np

        h, w = frame.shape[:2]
        x1, x2 = max(0, int(cx - rx)), min(w, int(cx + rx) + 1)
        y1, y2 = max(0, int(cy - ry)), min(h, int(cy + ry) + 1)
        if x2 - x1 < 4 or y2 - y1 < 4 or abs(lift) < 0.01:
            return
        yy, xx = np.mgrid[y1:y2, x1:x2].astype(np.float32)
        weight = np.maximum(0, 1 - ((xx - cx) / rx)**2 - ((yy - cy) / ry)**2)**2
        # Central mouth pixels and their sampling locations are untouched.
        pl, pt, pr, pb = protected
        mask = (xx >= pl) & (xx <= pr) & (yy >= pt) & (yy <= pb)
        source_y = np.clip(yy + lift * weight, y1, y2 - 1)
        source_protected = (xx >= pl) & (xx <= pr) & (source_y >= pt - 1) & (source_y <= pb + 1)
        source_y[mask | source_protected] = yy[mask | source_protected]
        frame[y1:y2, x1:x2] = cv2.remap(
            frame, xx, source_y, cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE
        )

    def apply(self, frames, start, intent):
        if not self._regions:
            return frames
        cheek, corner = self.TARGETS.get(intent, (0.0, 0.0))
        result = []
        for index, frame in enumerate(frames):
            for side in range(2):
                gain = self._profile["gain"][side] if self._profile else 1.0
                alpha = self._profile["response"][side] if self._profile else 0.15
                channels = self._profile.get("dense_channels", {}) if self._profile else {}
                suffix = ("Right", "Left")[side]
                cheek_channel = channels.get("cheekSquint" + suffix, {"gain": gain, "response": alpha})
                corner_channel = channels.get("mouthSmile" + suffix, {"gain": gain, "response": alpha})
                self._cheek[side] += cheek_channel["response"] * (cheek * cheek_channel["gain"] - self._cheek[side])
                self._corner[side] += corner_channel["response"] * (corner * corner_channel["gain"] - self._corner[side])
            points = self._regions[(start + index) % len(self._regions)]
            if points is None:
                result.append(frame)
                continue
            left_eye, right_eye, nose, left_corner, right_corner = points
            distance = right_eye[0] - left_eye[0]
            mouth_width = right_corner[0] - left_corner[0]
            protected = (left_corner[0] + 0.12 * mouth_width,
                         min(left_corner[1], right_corner[1]) - 0.24 * mouth_width,
                         right_corner[0] - 0.12 * mouth_width,
                         max(left_corner[1], right_corner[1]) + 0.24 * mouth_width)
            moved = frame.copy()
            for side, (eye, mouth) in enumerate(((left_eye, left_corner), (right_eye, right_corner))):
                # Separate anatomical scales rather than forcing mirror symmetry.
                span = max(0.2 * distance, abs(eye[0] - nose[0]))
                cx = 0.65 * eye[0] + 0.35 * mouth[0]
                cy = 0.45 * eye[1] + 0.55 * mouth[1]
                self._patch(moved, cx, cy, 0.36 * span, 0.18 * distance,
                            self._cheek[side] * span, protected)
                self._patch(moved, mouth[0], mouth[1], 0.13 * mouth_width,
                            0.15 * mouth_width, self._corner[side] * span, protected)
            result.append(moved)
        return result
