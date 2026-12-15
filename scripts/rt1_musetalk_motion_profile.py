"""Offline, consent-gated mouth-corner dynamics calibration for MuseTalk.

Five landmarks can estimate bilateral mouth-corner excursions and timing,
not eyelid motion, muscle activation, emotional state or identity. No training
video or landmark sequence is persisted. An operator must approve the exact
profile digest separately from the approved avatar and detector.
"""
import argparse
import hashlib
import hmac
import json
import math
import os
from pathlib import Path
import re

from rt1_musetalk_landmark_motion import approved_detector, geometry

MAX_VIDEO_BYTES = 64 * 1024 * 1024
MAX_SAMPLES = 750
SAMPLE_HZ = 10


def digest(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def normalize(points):
    """Eye-centered, roll- and scale-normalized corner heights."""
    import numpy as np
    left, right, nose, ml, mr = np.asarray(points, dtype=np.float64)
    axis = right - left
    scale = float(np.linalg.norm(axis))
    if scale < 20:
        raise ValueError("invalid eye geometry")
    vertical = np.array([-axis[1], axis[0]]) / scale
    return tuple(float(np.dot(m - nose, vertical) / scale) for m in (ml, mr))


def estimate(samples):
    """Samples must be consecutive, uniformly spaced 100ms observations."""
    import numpy as np
    values = np.asarray(samples, dtype=np.float64)
    if values.ndim != 2 or values.shape[1] != 2 or len(values) < 30:
        raise ValueError("insufficient consecutive facial observations")
    if not np.isfinite(values).all() or np.max(np.abs(values)) > 2:
        raise ValueError("invalid normalized facial observations")
    amplitude = np.quantile(values, 0.9, axis=0) - np.quantile(values, 0.1, axis=0)
    if float(np.max(amplitude)) < 0.015:
        raise ValueError("insufficient observed motion")
    speed = np.quantile(np.abs(np.diff(values, axis=0)), 0.75, axis=0)
    # Bounded relative gains and response rates, not inferred emotions.
    gain = np.clip(amplitude / 0.08, 0.45, 1.6)
    response = np.clip(speed / np.maximum(amplitude, 0.02) * 0.4, 0.06, 0.28)
    return {"gain": gain.tolist(), "response": response.tolist(),
            "observations": len(values)}


def extract(video, expected_digest, *, dense_model=None, dense_pin=None):
    import cv2
    from tempfile import TemporaryDirectory

    source = Path(video)
    if source.is_symlink() or not source.is_file() or source.stat().st_size > MAX_VIDEO_BYTES:
        raise ValueError("invalid authorized video")
    raw = source.read_bytes()
    if len(raw) > MAX_VIDEO_BYTES or not hmac.compare_digest(hashlib.sha256(raw).hexdigest(), expected_digest):
        raise ValueError("authorized video digest mismatch")
    detector = approved_detector()
    if detector is None:
        raise ValueError("approved landmark model required")
    dense = None
    if dense_model:
        from rt1_musetalk_dense_motion import DenseDetector
        dense = DenseDetector(dense_model, dense_pin or "")
    # Decode the exact authorized bytes; temporary data remains private.
    with TemporaryDirectory(prefix="vpr-face-motion-") as tmp:
        snapshot = Path(tmp) / "reference.video"
        snapshot.write_bytes(raw)
        cap = cv2.VideoCapture(str(snapshot))
        try:
            fps = cap.get(cv2.CAP_PROP_FPS)
            count = cap.get(cv2.CAP_PROP_FRAME_COUNT)
            if not math.isfinite(fps) or not 10 <= fps <= 60 or not 30 <= count <= 4500:
                raise ValueError("unsupported video duration or frame rate")
            best, run = [], []
            best_dense, run_dense = [], []
            next_sample = 0.0
            for index in range(int(count)):
                ok, frame = cap.read()
                if not ok:
                    break
                if index / fps + 1e-6 < next_sample:
                    continue
                next_sample += 1 / SAMPLE_HZ
                if next_sample > MAX_SAMPLES / SAMPLE_HZ:
                    break
                height, width = frame.shape[:2]
                if max(width, height) > 4096 or width * height > 8_388_608:
                    raise ValueError("unsupported video dimensions")
                detector.setInputSize((width, height))
                _, faces = detector.detect(frame)
                points = geometry(faces[0][4:14].reshape(5, 2), width, height) if faces is not None and len(faces) == 1 else None
                observation = dense.observe(frame, round(index * 1000 / fps)) if dense else None
                if points is None or (dense is not None and observation is None):
                    if len(run) > len(best):
                        best, best_dense = run, run_dense
                    run, run_dense = [], []
                    continue
                run.append(normalize(points))
                if observation is not None:
                    run_dense.append(observation)
            if len(run) > len(best):
                best, best_dense = run, run_dense
            profile = estimate(best)
            if dense is not None:
                from rt1_musetalk_dense_motion import summarize
                profile["dense_channels"] = summarize(best_dense)
                profile["dense_model_sha256"] = dense_pin
                profile["spatial_geometry"] = dense.spatial_profile()
            return profile
        finally:
            cap.release()
            if dense is not None:
                dense.close()


def load_approved(persona, version, avatar_digest):
    path = os.environ.get("RT1_FACE_MOTION_PROFILE", "")
    pin = os.environ.get("RT1_FACE_MOTION_PROFILE_SHA256", "")
    if not path and not pin:
        return None
    file = Path(path)
    if not digest(pin) or file.is_symlink() or not file.is_file() or file.stat().st_size > 65536:
        raise RuntimeError("approved facial dynamics profile required")
    raw = file.read_bytes()
    if len(raw) > 65536 or not hmac.compare_digest(hashlib.sha256(raw).hexdigest(), pin):
        raise RuntimeError("facial dynamics profile digest mismatch")
    profile = json.loads(raw)
    if (profile.get("schema") != 1 or profile.get("persona_id") != persona
            or profile.get("persona_version") != version
            or profile.get("avatar_sha256") != avatar_digest
            or not digest(profile.get("reference_sha256"))
            or not digest(profile.get("detector_sha256"))
            or profile["detector_sha256"] != os.environ.get("RT1_FACE_LANDMARK_SHA256")):
        raise RuntimeError("facial dynamics profile identity or model mismatch")
    for key, low, high in (("gain", 0.45, 1.6), ("response", 0.06, 0.28)):
        values = profile.get(key)
        if not isinstance(values, list) or len(values) != 2 or any(
            type(v) not in (int, float) or not math.isfinite(v) or not low <= v <= high
            for v in values
        ):
            raise RuntimeError("invalid facial dynamics coefficients")
    if "dense_channels" in profile:
        from rt1_musetalk_dense_motion import CHANNELS
        channels = profile["dense_channels"]
        if (not digest(profile.get("dense_model_sha256"))
                or not isinstance(channels, dict) or set(channels) != set(CHANNELS)):
            raise RuntimeError("invalid dense facial motion profile")
        for entry in channels.values():
            if not isinstance(entry, dict) or set(entry) != {"gain", "response"}:
                raise RuntimeError("invalid dense facial motion channel")
            for key, low, high in (("gain", 0.45, 1.6), ("response", 0.06, 0.28)):
                value = entry[key]
                if type(value) not in (int, float) or not math.isfinite(value) or not low <= value <= high:
                    raise RuntimeError("invalid dense facial motion coefficient")
    if "spatial_geometry" in profile:
        from rt1_musetalk_spatial_geometry import validate_shape
        validate_shape(profile["spatial_geometry"])
        if "dense_channels" not in profile:
            raise RuntimeError("spatial calibration requires dense observations")
    if type(profile.get("observations")) is not int or not 30 <= profile["observations"] <= MAX_SAMPLES:
        raise RuntimeError("insufficient facial dynamics evidence")
    return profile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("video", "reference-sha256", "persona-id", "avatar-sha256", "output"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--persona-version", type=int, required=True)
    parser.add_argument("--authorized-owner-recording", action="store_true", required=True)
    parser.add_argument("--dense-model")
    parser.add_argument("--dense-model-sha256")
    args = parser.parse_args()
    if bool(args.dense_model) != bool(args.dense_model_sha256):
        parser.error("dense model and approved digest must be supplied together")
    if (not digest(args.reference_sha256) or not digest(args.avatar_sha256)
            or not args.persona_id.strip() or len(args.persona_id) > 256 or args.persona_version < 1):
        parser.error("invalid approved Persona binding")
    profile = extract(args.video, args.reference_sha256,
                      dense_model=args.dense_model, dense_pin=args.dense_model_sha256)
    profile.update(schema=1, persona_id=args.persona_id, persona_version=args.persona_version,
                   avatar_sha256=args.avatar_sha256, reference_sha256=args.reference_sha256,
                   detector_sha256=os.environ["RT1_FACE_LANDMARK_SHA256"])
    raw = json.dumps(profile, sort_keys=True, allow_nan=False).encode()
    fd = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as stream:
        stream.write(raw)
    print(json.dumps({"profile_sha256": hashlib.sha256(raw).hexdigest(),
                      "approved": False, "observations": profile["observations"]}))


if __name__ == "__main__":
    main()
