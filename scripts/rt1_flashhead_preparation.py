"""FlashHead reference preparation inside the existing authenticated job."""
import hashlib
import json
import os
from pathlib import Path
import tempfile
import shutil
from rt1_flashhead_renderer import REVISION, require_pin


def candidate_digest(folder):
    folder=Path(folder)
    if folder.is_symlink() or not folder.is_dir():
        raise ValueError("invalid candidate folder")
    manifest=folder/"candidate.json"
    reference=folder/"reference.png"
    for path,limit in ((manifest,16384),(reference,2*1024*1024)):
        if path.is_symlink() or not path.is_file() or not 1<=path.stat().st_size<=limit:
            raise ValueError("invalid FlashHead candidate file")
    raw=manifest.read_bytes()
    data=json.loads(raw)
    if data.get("schema")!="vpr.rt1.flashhead-candidate.v1":
        raise ValueError("invalid candidate schema")
    require_pin(hashlib.sha256(reference.read_bytes()).hexdigest(),data.get("prepared_reference_sha256"))
    return hashlib.sha256(raw).hexdigest()


def prepare(folder,binding,models,environment,wav2vec):
    from PIL import Image, ImageOps
    from io import BytesIO
    folder=Path(folder)
    raw=(folder/"reference").read_bytes()
    require_pin(hashlib.sha256(raw).hexdigest(),binding["reference_sha256"])
    if not 1<=len(raw)<=2*1024*1024:
        raise ValueError("invalid reference size")
    with Image.open(BytesIO(raw)) as image:
        if image.format not in ("PNG","JPEG") or not 128<=image.width<=4096 or not 128<=image.height<=4096 or image.width*image.height>8000000:
            raise ValueError("invalid reference image")
        image=ImageOps.exif_transpose(image).convert("RGB")
        image.thumbnail((768,768),Image.Resampling.LANCZOS)
        staging=Path(tempfile.mkdtemp(prefix=".vpr-preparation-",dir=folder))
        try:
            target=staging/"reference.png"
            image.save(target,format="PNG")
            if target.stat().st_size>2*1024*1024:
                raise ValueError("normalized image exceeds candidate limit")
            data={"schema":"vpr.rt1.flashhead-candidate.v1",
                  **{key:binding[key] for key in ("owner_id","job_id","persona_id","persona_version","reference_sha256","configuration_sha256")},
                  "source_revision":REVISION,"models_sha256":models,
                  "wav2vec_sha256":wav2vec,"environment_sha256":environment,
                  "prepared_reference_sha256":hashlib.sha256(target.read_bytes()).hexdigest()}
            (staging/"candidate.json").write_text(json.dumps(data,sort_keys=True,separators=(",",":")))
            digest=candidate_digest(staging)
            for path in staging.iterdir():
                with path.open("rb") as file:
                    os.fsync(file.fileno())
            fd=os.open(staging,os.O_DIRECTORY)
            try: os.fsync(fd)
            finally: os.close(fd)
            os.rename(staging,folder/"candidate")
            fd=os.open(folder,os.O_DIRECTORY)
            try: os.fsync(fd)
            finally: os.close(fd)
            return dict(data,avatar_sha256=digest)
        finally:
            if staging.exists(): shutil.rmtree(staging)
