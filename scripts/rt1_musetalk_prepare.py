#!/usr/bin/env python3
"""Offline candidate preparation using the pinned upstream MuseTalk entry point.

Only an operator-authorized isolated host may run this. A candidate is not
approval, publication authority, or proof of GPU/live quality.
"""
import argparse
import hashlib
import hmac
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import uuid

from rt1_musetalk_renderer import (
    approved_model_digest, prepared_avatar_digest, verify_upstream_source,
)
from rt1_musetalk_environment import verify_approved_environment


def prepare(root, reference, destination, *, reference_sha256, revision,
            models_sha256, environment_sha256, persona_id, persona_version,
            gpu_id=0, timeout=600, operation_id=None, worker_lease_fd=None):
    root = Path(root).resolve(strict=True)
    reference = Path(reference)
    destination = Path(destination)
    if (reference.is_symlink() or not reference.is_file()
            or reference.stat().st_size > 2 * 1024 * 1024):
        raise ValueError("invalid private reference file")
    if not persona_id.strip() or len(persona_id) > 256 or persona_version < 1:
        raise ValueError("invalid Persona identity")
    if not 1 <= timeout <= 1800 or gpu_id < 0:
        raise ValueError("invalid preparation limits")
    if destination.exists() or destination.is_symlink():
        raise ValueError("candidate destination already exists")
    parent = destination.parent.resolve(strict=True)
    if parent == root or root in parent.parents:
        raise ValueError("candidate must be outside upstream source")
    raw = reference.read_bytes()
    if not hmac.compare_digest(hashlib.sha256(raw).hexdigest(), reference_sha256):
        raise ValueError("reference digest mismatch")
    verify_upstream_source(root, revision)
    if not hmac.compare_digest(approved_model_digest(root), models_sha256):
        raise ValueError("approved runtime model digest mismatch")
    verify_approved_environment(environment_sha256)
    # Upstream accepts a directory of PNG frames; it treats a single file as
    # video. Decode the exact pinned bytes, never a later reread of the path.
    from PIL import Image, ImageOps
    import io
    with Image.open(io.BytesIO(raw)) as image:
        if image.format not in ("PNG", "JPEG"):
            raise ValueError("unsupported reference image")
        if min(image.size) < 128 or max(image.size) > 4096 or (
            image.width * image.height > 8_388_608
        ):
            raise ValueError("invalid reference dimensions")
        image = ImageOps.exif_transpose(image)
        if "A" in image.getbands() and image.getchannel("A").getextrema() != (255, 255):
            raise ValueError("transparent reference unsupported")
        image = image.convert("RGB")
        image.thumbnail((1536, 1536))
    # A unique upstream output ID prevents interactive overwrite prompts.
    # No existing renderer directory is reused or promoted.
    job = "vpr-" + (operation_id or uuid.uuid4().hex)
    if len(job) != 36 or any(ch not in "0123456789abcdef" for ch in job[4:]):
        raise ValueError("invalid operation identity")
    output = root / "results" / "v15" / "avatars" / job
    for folder in (output.parent.parent.parent, output.parent.parent, output.parent):
        if folder.is_symlink():
            raise ValueError("symlinked upstream result directory")
    if output.exists():
        raise ValueError("upstream candidate collision")
    old_umask = os.umask(0o077)
    try:
        with tempfile.TemporaryDirectory(prefix=".vpr-preparation-", dir=parent) as tmp:
            staging = Path(tmp)
            frames = staging / "frames"
            frames.mkdir()
            image.save(frames / "00000000.png", format="PNG")
            config = staging / "job.json"
            config.write_text(json.dumps({job: {
                "preparation": True, "video_path": str(frames), "audio_clips": {},
            }}), encoding="utf-8")
            # JSON is a YAML subset accepted by OmegaConf. Empty audio_clips
            # invokes only the existing upstream avatar preparation.
            command = [
                sys.executable, "-m", "scripts.realtime_inference",
                "--version", "v15", "--gpu_id", str(gpu_id),
                "--unet_config", "./models/musetalkV15/musetalk.json",
                "--unet_model_path", "./models/musetalkV15/unet.pth",
                "--inference_config", str(config),
            ]
            subprocess.run(command, cwd=root, stdin=subprocess.DEVNULL,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                           timeout=timeout, check=True,
                           pass_fds=(() if worker_lease_fd is None else (worker_lease_fd,)))
            digest = prepared_avatar_digest(output)
            candidate = staging / "candidate"
            candidate.mkdir()
            for name in ("latents.pt", "coords.pkl", "mask_coords.pkl"):
                source = output / name
                if source.stat().st_size == 0:
                    raise ValueError("empty prepared asset")
                shutil.copyfile(source, candidate / name)
            for name in ("full_imgs", "mask"):
                target = candidate / name
                target.mkdir()
                for source in sorted((output / name).glob("*.png")):
                    shutil.copyfile(source, target / source.name)
            if prepared_avatar_digest(candidate) != digest:
                raise ValueError("candidate changed during copy")
            from rt1_musetalk_candidate_appearance import prepare_appearance
            appearance = prepare_appearance(candidate, raw, digest, persona_id, persona_version)
            digest = prepared_avatar_digest(candidate)
            report = {
                "persona_id": persona_id, "persona_version": persona_version,
                "reference_sha256": reference_sha256, "avatar_sha256": digest,
                "source_revision": revision, "models_sha256": models_sha256,
                "environment_sha256": environment_sha256,
                "approved": False, "gpu_acceptance": False,
            }
            if appearance is not None:
                report["appearance_candidate"] = appearance
            (candidate / "candidate.json").write_text(json.dumps(report), encoding="utf-8")
            # Reserve the destination atomically. Never replace existing data.
            destination.mkdir(mode=0o700)
            try:
                for item in candidate.iterdir():
                    item.rename(destination / item.name)
            except BaseException:
                shutil.rmtree(destination)
                raise
            return report
    finally:
        if output.is_dir() and not output.is_symlink():
            shutil.rmtree(output)
        os.umask(old_umask)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("root", "reference", "destination", "reference-sha256",
                 "revision", "models-sha256", "environment-sha256", "persona-id"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--persona-version", type=int, required=True)
    parser.add_argument("--operation-id")
    parser.add_argument("--worker-lease-fd", type=int)
    parser.add_argument("--gpu-id", type=int, default=0)
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--execute", action="store_true", required=True)
    args = vars(parser.parse_args(argv))
    args.pop("execute")
    try:
        report = prepare(**args)
        if args["worker_lease_fd"] is not None:
            # The worker lease remains inherited until this process exits.
            # Persist completion only after upstream preparation and cleanup.
            folder = Path(args["destination"]).parent
            temporary = folder / "completed.tmp"
            with temporary.open("x", encoding="utf-8") as handle:
                json.dump(report, handle)
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary, folder / "completed.json")
            directory_fd = os.open(folder, os.O_DIRECTORY)
            try:
                os.fsync(directory_fd)
            finally:
                os.close(directory_fd)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError):
        print("MuseTalk candidate preparation failed", file=sys.stderr)
        return 1
    print(json.dumps(report))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
