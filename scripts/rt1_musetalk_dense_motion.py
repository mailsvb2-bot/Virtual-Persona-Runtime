"""MediaPipe Tasks adapter for the canonical offline facial motion profile.

No downloads, no independent identity store and no live inference. Install
MediaPipe in the isolated calibration environment, not the pinned CUDA
environment. The operator supplies an independently approved task model.
"""
import hashlib
import hmac
from pathlib import Path
import re

# MediaPipe anatomical left/right are reversed relative to image-space sides.
CHANNELS = (
    "eyeBlinkRight", "eyeBlinkLeft",
    "browOuterUpRight", "browOuterUpLeft",
    "eyeLookInRight", "eyeLookInLeft",
    "eyeLookOutRight", "eyeLookOutLeft",
    "eyeLookUpRight", "eyeLookUpLeft",
    "eyeLookDownRight", "eyeLookDownLeft",
    "cheekSquintRight", "cheekSquintLeft",
    "mouthSmileRight", "mouthSmileLeft",
)
# These measured channels are not emotion labels or direct muscle measurements.


def scores(categories):
    import math
    values = {category.category_name: float(category.score) for category in categories}
    if any(name not in values or not math.isfinite(values[name])
           or not 0 <= values[name] <= 1 for name in CHANNELS):
        return None
    return tuple(values[name] for name in CHANNELS)


def summarize(rows):
    import numpy as np
    values = np.asarray(rows, dtype=np.float64)
    if (values.ndim != 2 or values.shape[1] != len(CHANNELS)
            or not 30 <= len(values) <= 750 or not np.isfinite(values).all()
            or np.min(values) < 0 or np.max(values) > 1):
        raise ValueError("invalid dense facial motion observations")
    amplitude = np.quantile(values, 0.95, axis=0) - np.quantile(values, 0.05, axis=0)
    if np.max(amplitude) < 0.03:
        raise ValueError("insufficient observed dense facial motion")
    speed = np.quantile(np.abs(np.diff(values, axis=0)), 0.75, axis=0)
    return {
        name: {"gain": float(np.clip(amplitude[i] / 0.35, 0.45, 1.6)),
               "response": float(np.clip(speed[i] / max(amplitude[i], 0.04) * 0.4, 0.06, 0.28))}
        for i, name in enumerate(CHANNELS)
    }


class DenseDetector:
    def __init__(self, path, pin):
        path = Path(path)
        if (not re.fullmatch(r"[0-9a-f]{64}", pin) or path.is_symlink()
                or not path.is_file() or not 1 <= path.stat().st_size <= 64 * 1024 * 1024):
            raise ValueError("approved MediaPipe task required")
        raw = path.read_bytes()
        if not hmac.compare_digest(hashlib.sha256(raw).hexdigest(), pin):
            raise ValueError("MediaPipe task digest mismatch")
        import mediapipe as mp
        from mediapipe.tasks.python import vision
        from mediapipe.tasks.python import BaseOptions
        self._mp = mp
        from rt1_musetalk_spatial_geometry import SpatialCalibration
        self._spatial = SpatialCalibration()
        self._detector = vision.FaceLandmarker.create_from_options(
            vision.FaceLandmarkerOptions(
                base_options=BaseOptions(model_asset_buffer=raw),
                running_mode=vision.RunningMode.VIDEO,
                num_faces=2, output_face_blendshapes=True,
                output_facial_transformation_matrixes=True,
                min_face_detection_confidence=0.8,
                min_face_presence_confidence=0.8,
                min_tracking_confidence=0.8,
            )
        )

    def detect(self, frame, timestamp_ms):
        import cv2
        image = self._mp.Image(image_format=self._mp.ImageFormat.SRGB,
                               data=cv2.cvtColor(frame, cv2.COLOR_BGR2RGB))
        result = self._detector.detect_for_video(image, timestamp_ms)
        if (len(result.face_landmarks) != 1
                or len(result.face_landmarks[0]) != 478
                or len(result.face_blendshapes) != 1):
            return None
        observation = scores(result.face_blendshapes[0])
        if observation is None:
            return None
        landmarks = [(point.x, point.y, point.z) for point in result.face_landmarks[0]]
        return landmarks, observation

    def observe(self, frame, timestamp_ms):
        detected = self.detect(frame, timestamp_ms)
        if detected is None:
            return None
        landmarks, observation = detected
        self._spatial.add(landmarks, frame.shape[1] / frame.shape[0])
        return observation

    def spatial_profile(self):
        return self._spatial.finish()

    def close(self):
        self._detector.close()
