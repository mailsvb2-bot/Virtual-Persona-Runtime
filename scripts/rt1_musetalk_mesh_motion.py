"""Approved 3D motion transfer within the existing MuseTalk frame producer.

The explicit rig contains artist/model-approved displacement bases and
correspondences; neither FLAME nor NVIDIA channel ordering is guessed.
Projection is a bounded image-space warp, not a photorealistic 3D renderer.
"""
import io
import json
import os
from pathlib import Path
import numpy as np
from rt1_musetalk_flame import approved_bytes, fit_flame

INTENTS = ("neutral", "empathetic", "joyful", "serious", "reflective", "playful")


def transfer(vertices, basis, mapping, weights):
    vertices, basis, mapping, weights = map(np.asarray, (vertices, basis, mapping, weights))
    if (vertices.shape != (5023, 3) or basis.ndim != 3 or basis.shape[:2] != vertices.shape
            or not 1 <= basis.shape[2] <= 256 or mapping.ndim != 2
            or mapping.shape[0] != basis.shape[2] or weights.ndim != 2
            or weights.shape[1] != mapping.shape[1] or not 1 <= len(weights) <= 1500
            or not 1 <= mapping.shape[1] <= 256
            or not all(np.isfinite(a).all() for a in (vertices, basis, mapping, weights))
            or np.max(np.abs(mapping)) > 4 or np.max(np.abs(weights)) > 4):
        raise ValueError("invalid motion transfer contract")
    coefficients = np.clip(weights @ mapping.T, -1, 1)
    return vertices[None, :, :] + np.einsum("vck,fk->fvc", basis, coefficients)


class MeshMotion:
    def __init__(self, profile, config, rig, flame, *, candidate_surface=None):
        if profile is None or config["persona_id"] != profile["persona_id"] or config["persona_version"] != profile["persona_version"] or config["avatar_sha256"] != profile["avatar_sha256"]:
            raise ValueError("motion rig identity mismatch")
        if config["profile_sha256"] != os.environ.get("RT1_FACE_MOTION_PROFILE_SHA256"):
            raise ValueError("motion rig profile mismatch")
        self.config = config
        self.vertices, self.faces, _ = fit_flame(profile, flame)
        self.surface = None
        if candidate_surface is not None:
            if config.get("surface") or config.get("surface_sha256"):
                raise ValueError("ambiguous candidate appearance surface")
            from rt1_musetalk_textured_surface import TexturedSurface
            self.surface = TexturedSurface(candidate_surface, self.faces)
        elif config.get("surface") or config.get("surface_sha256"):
            from rt1_musetalk_textured_surface import TexturedSurface
            self.surface = TexturedSurface(
                approved_bytes(config["surface"], config["surface_sha256"], 128 * 1024**2),
                self.faces,
            )
        with np.load(io.BytesIO(rig), allow_pickle=False) as data:
            self.basis = data["expression_basis"]
            self.mapping = data["sdk_mapping"]
            self.indices = data["projection_indices"]
            self.projection = data["projection"]
        if (self.indices.ndim != 1 or self.indices.dtype.kind not in "iu"
                or not 8 <= len(self.indices) <= 478 or len(np.unique(self.indices)) != len(self.indices)
                or np.min(self.indices) < 0 or np.max(self.indices) >= 5023
                or self.projection.shape != (2, 3) or not np.isfinite(self.projection).all()
                or np.max(np.abs(self.projection)) > 10000):
            raise ValueError("invalid approved projection rig")
        if set(config["emotions"]) != set(INTENTS):
            raise ValueError("complete approved intent mapping required")
        transfer(self.vertices, self.basis, self.mapping, np.zeros((1, self.mapping.shape[1])))
        self.anatomy = self.restorer = None
        if config.get("anatomy") or config.get("anatomy_sha256"):
            if self.surface is None:
                raise ValueError("anatomy requires approved textured surface")
            from rt1_musetalk_anatomy import Anatomy
            self.anatomy = Anatomy(
                approved_bytes(config["anatomy"], config["anatomy_sha256"],128*1024**2),
                self.basis.shape[2],len(self.faces))
        if config.get("restoration") or config.get("restoration_sha256"):
            if self.surface is None:
                raise ValueError("restoration requires approved textured surface")
            from rt1_musetalk_appearance import AppearanceRestorer
            self.restorer = AppearanceRestorer(
                approved_bytes(config["restoration"],config["restoration_sha256"],256*1024**2),
                config["restoration_size"],config["restoration_maximum_delta"])

    @classmethod
    def from_environment(cls, profile, *, candidate_surface=None):
        path = os.environ.get("RT1_MESH_MOTION_CONFIG", "")
        pin = os.environ.get("RT1_MESH_MOTION_CONFIG_SHA256", "")
        if not path and not pin:
            return None
        config = json.loads(approved_bytes(path, pin, 65536))
        # The entire model directory must be independently approved and immutable.
        # Manifest covers all files, including the SDK JSON and referenced weights.
        root = Path(config["model_root"]).resolve(strict=True)
        manifest = config["model_files"]
        if not isinstance(manifest, dict) or not 1 <= len(manifest) <= 256:
            raise ValueError("invalid SDK model manifest")
        actual = set()
        for file in root.rglob("*"):
            if file.is_symlink():
                raise ValueError("symlink in SDK model bundle")
            if file.is_file():
                relative = file.relative_to(root).as_posix()
                actual.add(relative)
                approved_bytes(file, manifest.get(relative, ""), 2 * 1024**3)
        if actual != set(manifest) or config["model_json"] not in actual:
            raise ValueError("SDK model manifest mismatch")
        config["model"] = str(root / config["model_json"])
        return cls(profile, config,
                   approved_bytes(config["rig"], config["rig_sha256"], 128 * 1024**2),
                   approved_bytes(config["flame"], config["flame_sha256"], 128 * 1024**2),
                   candidate_surface=candidate_surface)

    def apply(self, frames, pcm, intent, regions, start, stop, *, weights=None, head_pose=None):
        import cv2
        if stop.is_set():
            return frames
        if weights is None:
            raise RuntimeError("canonical native stream weights required")
        if stop.is_set():
            return frames
        if len(weights) != len(frames):
            raise RuntimeError("SDK frame count differs from canonical PCM window")
        animated = transfer(self.vertices, self.basis, self.mapping, weights)
        coefficients = np.clip(np.asarray(weights) @ self.mapping.T,-1,1)
        neutral = self.vertices[self.indices]
        delta = (animated[:, self.indices] - neutral) @ self.projection.T
        result = []
        for i, frame in enumerate(frames):
            if stop.is_set():
                return frames
            points = regions[(start + i) % len(regions)] if regions else None
            if points is None:
                raise RuntimeError("missing approved face geometry")
            left, right, _, ml, mr = points
            # Protect the MuseTalk articulation area completely.
            h, w = frame.shape[:2]
            if self.surface is not None:
                protected = min(ml[1], mr[1]) - .35 * (right[0] - left[0])
                attachment = self.anatomy.deform(self.vertices,animated[i],coefficients[i]) if self.anatomy is not None else None
                vertices = animated[i]
                if head_pose is not None and self.config.get("head_pose_enabled") is True:
                    from rt1_musetalk_multiview import rotate_mesh
                    energy = np.sqrt(np.mean(pcm[i*640:(i+1)*640].astype(float)**2))/32768
                    matrix = head_pose.advance(intent,energy)
                    pivot = self.vertices.mean(axis=0)
                    vertices = rotate_mesh(vertices,matrix,pivot)
                    if attachment is not None:
                        attachment = rotate_mesh(attachment,matrix,pivot)
                result.append(self.surface.apply(frame, vertices, protected, stop,
                                                 anatomy=self.anatomy, attachment_vertices=attachment,
                                                 restorer=self.restorer))
                continue
            base = neutral @ self.projection.T
            base += np.asarray(left) - base.min(axis=0)
            yy, xx = np.mgrid[:h, :w].astype(np.float32)
            dx, dy, total = np.zeros_like(xx), np.zeros_like(yy), np.zeros_like(xx)
            radius = max(4., (right[0] - left[0]) * .18)
            for point, displacement in zip(base, delta[i]):
                weight = np.maximum(0, 1 - ((xx-point[0])**2+(yy-point[1])**2)/radius**2)**2
                dx += weight * np.clip(displacement[0], -3, 3)
                dy += weight * np.clip(displacement[1], -3, 3)
                total += weight
            # Upper face only: never overwrite mouth / jaw articulation.
            upper = min(ml[1], mr[1]) - .35 * (right[0] - left[0])
            mask = yy >= upper - 4
            dx[mask] = dy[mask] = 0
            result.append(cv2.remap(frame, xx-dx/np.maximum(total, 1),
                                    yy-dy/np.maximum(total, 1), cv2.INTER_LINEAR,
                                    borderMode=cv2.BORDER_REPLICATE))
        return result
