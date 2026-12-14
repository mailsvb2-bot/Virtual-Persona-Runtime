"""Original SoulX FlashHead Lite inference, in the existing RT1 sender.

Upstream: Soul-AILab/SoulX-FlashHead, Apache-2.0 code,
revision 8ca0f753181ec972eb6eff8455638f0878a74317.
Streaming algorithm follows upstream gradio_app_streaming.py:
eight-second audio cache, native motion-frame overlap and latent continuity.
No Gradio, disk video, network API, second sender or synthesized face fallback.
"""
from __future__ import annotations

from collections import deque
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading

from rt1_model_video_track import ModelVideoTrack, validate_frame_batch
from rt1_video_model_connector import validate_adapter

REVISION = "8ca0f753181ec972eb6eff8455638f0878a74317"


def digest_tree(root):
    """Pin all actual model files, not just filenames or HF metadata."""
    root = Path(root)
    if root.is_symlink() or not root.is_dir():
        raise ValueError("invalid FlashHead model directory")
    digest = hashlib.sha256(b"VPR-FlashHead-model-tree-v1\0")
    count = 0
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            raise ValueError("symlinked FlashHead model input")
        if path.is_dir():
            continue
        if not path.is_file():
            raise ValueError("invalid FlashHead model input")
        key = path.relative_to(root).as_posix().encode()
        digest.update(len(key).to_bytes(4,"big"))
        digest.update(key)
        digest.update(path.stat().st_size.to_bytes(8,"big"))
        with path.open("rb") as file:
            for chunk in iter(lambda: file.read(1024*1024),b""):
                digest.update(chunk)
        count += 1
    if not count:
        raise ValueError("empty FlashHead model directory")
    return digest.hexdigest()


def require_pin(actual, expected):
    if not isinstance(expected,str) or not re.fullmatch(r"[0-9a-f]{64}",expected) or not hmac.compare_digest(actual,expected):
        raise ValueError("FlashHead approval digest mismatch")


class FlashHeadSession:
    """One exclusive mutable upstream pipeline, never shared across sessions."""
    def __init__(self, renderer):
        self.renderer = renderer
        self.initialized = False
        self.closed = False

    def push(self, pcm, intent, final, stop):
        import numpy as np
        r = self.renderer
        if stop.is_set():
            return []
        if not self.initialized:
            # Reset upstream reference, RNG and motion latent before first use.
            r.reset()
            self.cache = deque([0.0] * r.cache_samples, maxlen=r.cache_samples)
            self.initialized = True
        if len(pcm) != r.window_frames * 640:
            raise ValueError("FlashHead requires its native PCM window")
        self.cache.extend((pcm.astype(np.float32)/32768.0).tolist())
        frames = r.generate(self.cache)
        if stop.is_set():
            return []
        # The original model is audio-driven. No fabricated emotion control.
        return [frames]

    def close(self):
        if not self.closed:
            self.closed = True
            self.renderer.release_session()


class FlashHeadRenderer:
    def __init__(self, api, pipeline, reference, persona_id, version, digest):
        self.api = api
        self.pipeline = pipeline
        self.reference = reference
        self.identity = (persona_id,version)
        self.digest = digest
        self._healthy = False
        self._lock = threading.Lock()
        params = api.get_infer_params()
        if (params["sample_rate"],params["tgt_fps"]) != (16000,25):
            raise ValueError("FlashHead PCM/RTP rate mismatch")
        self.motion_frames = int(params["motion_frames_num"])
        self.frame_num = int(params["frame_num"])
        self.window_frames = self.frame_num-self.motion_frames
        self.cache_samples = int(params["cached_audio_duration"])*16000
        self.audio_end = self.cache_samples//640
        self.audio_start = self.audio_end-self.frame_num
        if not 1 <= self.window_frames <= 32 or self.audio_start < 0 or self.cache_samples > 160000:
            raise ValueError("unsupported FlashHead native window")
        self.reset()
        frames = self.generate([0.0]*self.cache_samples)
        self._prepare_sample = frames[0].copy()
        self._idle_frames = tuple(frames)
        self._healthy = True

    def reset(self):
        self.api.get_base_data(self.pipeline,str(self.reference),9999,False)

    def generate(self, cache):
        import numpy as np
        import torch
        with torch.inference_mode():
            audio = np.asarray(cache,dtype=np.float32)
            embedding = self.api.get_audio_embedding(self.pipeline,audio,self.audio_start,self.audio_end)
            rgb = self.api.run_pipeline(self.pipeline,embedding)[self.motion_frames:]
            torch.cuda.synchronize()
            array = rgb.detach().cpu().numpy()
        if (array.shape != (self.window_frames,512,512,3)
                or not np.isfinite(array).all() or array.min()<0 or array.max()>255):
            raise RuntimeError("invalid original FlashHead output")
        frames = [np.ascontiguousarray(frame[:,:,::-1],dtype=np.uint8) for frame in array]
        validate_frame_batch(frames,(512,512,3),frame_count=self.window_frames)
        return frames

    def ready(self):
        return self._healthy and not self._candidate_revocation.exists()

    def persona_identity(self):
        return self.identity

    def avatar_sha256(self):
        return self.digest

    def open_frame_session(self, operation_id, generation):
        if not self.ready() or not self._lock.acquire(blocking=False):
            raise RuntimeError("FlashHead unavailable or exclusive session occupied")
        return FlashHeadSession(self)

    def release_session(self):
        self._lock.release()

    def create_video_track(self, operation_id, generation):
        return ModelVideoTrack(self,operation_id,generation)


def create_flashhead_renderer():
    """Explicit deployment-only setup. No downloads or automatic approval."""
    import fcntl
    from rt1_musetalk_environment import environment_snapshot
    env = os.environ
    root = Path(env["RT1_FLASHHEAD_ROOT"]).resolve(strict=True)
    # Upstream inference.py opens its configuration relative to cwd.
    # This dedicated worker process must be launched from the pinned checkout.
    if Path.cwd() != root:
        raise ValueError("launch FlashHead worker from its approved checkout")
    revision = subprocess.check_output(["git","-C",str(root),"rev-parse","HEAD"],text=True,timeout=10).strip()
    if revision != REVISION or subprocess.check_output(
        ["git","-C",str(root),"status","--porcelain","--untracked-files=all"],text=True,timeout=10
    ).strip():
        raise ValueError("FlashHead source revision or cleanliness mismatch")
    if sys.version_info[:2] != (3,10):
        raise ValueError("FlashHead requires its separate Python 3.10 environment")
    require_pin(environment_snapshot()["sha256"],env["RT1_FLASHHEAD_ENVIRONMENT_SHA256"])
    subprocess.run([sys.executable,"-m","pip","check"],check=True,capture_output=True,timeout=30)
    models = Path(env["RT1_FLASHHEAD_MODELS"]).resolve(strict=True)
    wav = Path(env["RT1_FLASHHEAD_WAV2VEC"]).resolve(strict=True)
    require_pin(digest_tree(models),env["RT1_FLASHHEAD_MODELS_SHA256"])
    require_pin(digest_tree(wav),env["RT1_FLASHHEAD_WAV2VEC_SHA256"])
    if env.get("VPR_PREPARATION_ENCRYPTED_VOLUME") != "true":
        raise ValueError("encrypted candidate volume required")
    job = env["RT1_FLASHHEAD_PREPARATION_JOB"]
    if not re.fullmatch(r"[0-9a-f]{32}",job):
        raise ValueError("invalid FlashHead preparation job")
    base = Path(env["VPR_PREPARATION_DIRECTORY"])
    if base.is_symlink() or not base.is_dir() or base.stat().st_mode & 0o077:
        raise ValueError("private preparation directory required")
    folder = base/job
    if folder.is_symlink() or not folder.is_dir() or folder.stat().st_mode & 0o077:
        raise ValueError("private FlashHead candidate directory required")
    lease = os.fdopen(os.open(folder/".live.lock",os.O_RDWR|os.O_CREAT|os.O_NOFOLLOW,0o600),"r+b")
    try:
        fcntl.flock(lease,fcntl.LOCK_SH|fcntl.LOCK_NB)
        marker = folder/"revoked"
        if marker.exists():
            raise ValueError("FlashHead candidate revoked")
        candidate = folder/"candidate"
        from rt1_flashhead_preparation import candidate_digest
        manifest = candidate/"candidate.json"
        reference = candidate/"reference.png"
        if any(p.is_symlink() or not p.is_file() for p in (manifest,reference)):
            raise ValueError("invalid FlashHead candidate files")
        if manifest.stat().st_size > 16384 or reference.stat().st_size > 2*1024*1024:
            raise ValueError("FlashHead candidate size exceeded")
        raw = manifest.read_bytes()
        digest = candidate_digest(candidate)
        require_pin(digest,env["RT1_FLASHHEAD_AVATAR_SHA256"])
        data = json.loads(raw)
        persona_id = env["RT1_FLASHHEAD_PERSONA_ID"]
        version = int(env["RT1_FLASHHEAD_PERSONA_VERSION"])
        expected = {"schema":"vpr.rt1.flashhead-candidate.v1","persona_id":persona_id,
                    "persona_version":version,"source_revision":REVISION,
                    "models_sha256":env["RT1_FLASHHEAD_MODELS_SHA256"],
                    "wav2vec_sha256":env["RT1_FLASHHEAD_WAV2VEC_SHA256"],
                    "environment_sha256":env["RT1_FLASHHEAD_ENVIRONMENT_SHA256"],
                    "owner_id":env["VPR_PREPARATION_OWNER"],"job_id":job,
                    "configuration_sha256":env["VPR_PREPARATION_CONFIGURATION_SHA256"],
                    "reference_sha256":env["RT1_FLASHHEAD_REFERENCE_SHA256"],
                    "prepared_reference_sha256":hashlib.sha256(reference.read_bytes()).hexdigest()}
        receipt = json.loads((folder/"receipt.json").read_text())
        if any(receipt.get(k)!=expected[k] for k in ("owner_id","job_id","persona_id","persona_version","configuration_sha256","reference_sha256")) or receipt.get("state")!="created" or receipt.get("avatar_sha256")!=digest:
            raise ValueError("FlashHead canonical receipt mismatch")
        if data != expected or not persona_id.strip() or version<1:
            raise ValueError("FlashHead candidate identity/configuration mismatch")
        # Reject unapproved reference dimensions before GPU decode.
        from PIL import Image
        with Image.open(reference) as image:
            if image.format!="PNG" or not 128<=image.width<=4096 or not 128<=image.height<=4096 or image.width*image.height>8000000:
                raise ValueError("invalid FlashHead reference image")
            image.verify()
        os.environ["HF_HUB_OFFLINE"]="1"
        os.environ["TRANSFORMERS_OFFLINE"]="1"
        sys.path.insert(0,str(root))
        import torch
        if torch.__version__.split("+")[0]!="2.7.1" or not torch.cuda.is_available():
            raise RuntimeError("approved FlashHead CUDA runtime unavailable")
        from flash_head import inference as api
        pipeline = api.get_pipeline(1,str(models),"lite",str(wav))
        renderer = FlashHeadRenderer(api,pipeline,reference,persona_id,version,digest)
        renderer._candidate_revocation = marker
        renderer._candidate_lease = lease
        return validate_adapter(renderer,persona_id=persona_id,persona_version=version,avatar_sha256=digest)
    except BaseException:
        lease.close()
        raise
