"""Offline integration of approved FLAME Open assets and original NVIDIA SDK.

No automatic download, pickle execution or alternative RTP owner. Model
conversion is performed by the asset operator in a trusted environment.
"""
import argparse
import hashlib
import hmac
import io
import json
from pathlib import Path
import re
import subprocess
import numpy as np
from rt1_musetalk_spatial_geometry import retarget_mesh, validate_shape


def approved_bytes(path, pin, maximum):
    path = Path(path)
    if (not re.fullmatch(r"[0-9a-f]{64}", pin) or path.is_symlink()
            or not path.is_file() or not 1 <= path.stat().st_size <= maximum):
        raise ValueError("invalid approved asset")
    raw = path.read_bytes()
    if len(raw) > maximum or not hmac.compare_digest(hashlib.sha256(raw).hexdigest(), pin):
        raise ValueError("approved asset digest mismatch")
    return raw


def fit_flame(profile, raw):
    """Use operator-converted real FLAME 2023 Open arrays, not guessed indices."""
    points = validate_shape(profile["spatial_geometry"])
    with np.load(io.BytesIO(raw), allow_pickle=False) as data:
        if set(data.files) != {"v_template", "faces", "shape_basis", "flame_indices", "mediapipe_indices"}:
            raise ValueError("invalid FLAME asset fields")
        vertices, faces, basis = data["v_template"], data["faces"], data["shape_basis"]
        source, target = data["flame_indices"], data["mediapipe_indices"]
        if (vertices.shape != (5023, 3) or faces.ndim != 2 or faces.shape[1] != 3
                or faces.dtype.kind not in "iu" or not 1 <= len(faces) <= 20000
                or np.min(faces) < 0 or np.max(faces) >= len(vertices)
                or target.ndim != 1 or target.dtype.kind not in "iu"
                or len(target) != len(source) or not len(target)
                or np.min(target) < 0 or np.max(target) >= len(points)
                or len(np.unique(target)) != len(target)):
            raise ValueError("invalid FLAME topology or correspondence")
        fitted, coeff = retarget_mesh(vertices, source, points[target], basis)
        return fitted, faces, coeff


def execute_sdk(executable, executable_pin, model, pcm, width, *, emotions=None, timeout=120):
    """Call native SDK adapter for authorized offline calibration audio."""
    approved_bytes(executable, executable_pin, 128 * 1024 * 1024)
    if not 0 < len(pcm) <= 1920000 or len(pcm) % 2 or not 1 <= width <= 256:
        raise ValueError("invalid PCM or blendshape mapping")
    emotions = emotions or {}
    if len(emotions) > 32 or any(not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", name)
                                or type(value) not in (int, float)
                                or not np.isfinite(value) or not 0 <= value <= 1
                                for name, value in emotions.items()):
        raise ValueError("invalid named emotion weights")
    result = subprocess.run([str(Path(executable).resolve()), str(Path(model).resolve()),
                             *[f"{name}={value}" for name, value in sorted(emotions.items())]],
                            input=pcm, capture_output=True, check=True, timeout=timeout)
    if len(result.stdout) > 16 * 1024 * 1024:
        raise ValueError("SDK result exceeded bounds")
    rows = result.stdout.decode("ascii").splitlines()
    if not 1 <= len(rows) <= 1500:
        raise ValueError("invalid SDK frame count")
    timestamps, weights = [], []
    for row in rows:
        fields = row.split()
        if len(fields) != width + 1:
            raise ValueError("SDK weight mapping mismatch")
        timestamps.append(int(fields[0]))
        weights.append([float(value) for value in fields[1:]])
    weights = np.asarray(weights)
    if not np.isfinite(weights).all() or any(b <= a for a, b in zip(timestamps, timestamps[1:])):
        raise ValueError("invalid SDK frames")
    return timestamps, weights


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("profile", "profile-sha256", "flame", "flame-sha256", "output"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--authorized-owner-recording", action="store_true", required=True)
    args = parser.parse_args()
    profile = json.loads(approved_bytes(args.profile, args.profile_sha256, 65536))
    fitted, faces, coeff = fit_flame(profile, approved_bytes(args.flame, args.flame_sha256, 128 * 1024 * 1024))
    with open(args.output, "xb") as file:
        np.savez_compressed(file, vertices=fitted, faces=faces, coefficients=coeff,
                            profile_sha256=args.profile_sha256, flame_sha256=args.flame_sha256)


if __name__ == "__main__":
    main()
