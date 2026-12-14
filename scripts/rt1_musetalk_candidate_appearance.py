"""Optional candidate-bound appearance reconstruction in the canonical worker.

Only the already-admitted reference is consumed. Additional owner video
requires the canonical upload/consent contract, not an operator path bypass.
The configuration is independently pinned and all model assets are checked.
"""
import hashlib
import io
import json
import os
from pathlib import Path


def prepare_appearance(candidate, reference_raw, base_digest, persona_id, persona_version):
    path=os.environ.get("RT1_PREPARATION_APPEARANCE_CONFIG")
    pin=os.environ.get("RT1_PREPARATION_APPEARANCE_CONFIG_SHA256")
    if not path and not pin:
        return None
    if not path or not pin:
        raise ValueError("appearance configuration requires independent digest")
    import numpy as np
    import cv2
    from PIL import Image,ImageOps
    from rt1_musetalk_flame import approved_bytes,fit_flame
    from rt1_musetalk_dense_motion import DenseDetector
    from rt1_musetalk_atlas_extract import camera_fit,sample_atlas
    from rt1_musetalk_textured_surface import TexturedSurface
    from rt1_musetalk_appearance import AppearanceRestorer
    import threading
    config=json.loads(approved_bytes(path,pin,65536))
    if set(config)!={"flame","flame_sha256","surface","surface_sha256","dense_model",
                    "dense_model_sha256","refinement","refinement_sha256"}:
        raise ValueError("invalid candidate appearance configuration")
    flame=approved_bytes(config["flame"],config["flame_sha256"],128*1024**2)
    raw_surface=approved_bytes(config["surface"],config["surface_sha256"],128*1024**2)
    with np.load(io.BytesIO(raw_surface),allow_pickle=False) as data:
        surface={key:data[key] for key in data.files}
    with Image.open(io.BytesIO(reference_raw)) as image:
        image=ImageOps.exif_transpose(image).convert("RGB")
        image.thumbnail((1536,1536))
        frame=cv2.cvtColor(np.asarray(image),cv2.COLOR_RGB2BGR)
    detector=DenseDetector(config["dense_model"],config["dense_model_sha256"])
    try:
        detected=detector.detect(frame,0)
    finally:
        detector.close()
    if detected is None:
        raise ValueError("one valid owner face required")
    points=np.asarray(detected[0],float)
    h,w=frame.shape[:2]
    points[:,1]*=h/w
    center=(points[33]+points[263])/2
    scale=np.linalg.norm(points[33]-points[263])
    if not np.isfinite(points).all() or scale<.01:
        raise ValueError("invalid photo geometry")
    # Single-photo shape is not thirty temporal observations. Fit directly
    # with the existing solver; never fabricate a motion profile.
    from rt1_musetalk_spatial_geometry import retarget_mesh
    with np.load(io.BytesIO(flame),allow_pickle=False) as data:
        source,target=data["flame_indices"],data["mediapipe_indices"]
        template,faces,basis=data["v_template"],data["faces"],data["shape_basis"]
    if template.shape!=(5023,3) or not np.array_equal(faces,surface["triangles"]):
        raise ValueError("candidate topology mismatch")
    if target.dtype.kind not in "iu" or target.ndim!=1 or len(target)!=len(source) or np.min(target)<0 or np.max(target)>=478:
        raise ValueError("invalid landmark mapping")
    fitted,coeff=retarget_mesh(template,source,((points-center)/scale)[target],basis)
    TexturedSurface(raw_surface,faces)
    # Use original image pixel coordinates for projection.
    camera=camera_fit(fitted[source],np.asarray(detected[0])[target,:2]*[w,h])
    base=surface["texture_bgr"]
    if max(base.shape[:2])>2048:
        raise ValueError("candidate atlas too large")
    atlas,coverage=sample_atlas(frame,fitted,faces,surface["uv"],camera,base.shape[:2])
    if np.mean(coverage>0)<.01:
        raise ValueError("insufficient visible texture")
    alpha=coverage[:,:,None]
    surface["texture_bgr"]=np.rint(base*(1-alpha)+atlas*alpha).astype(np.uint8)
    model=AppearanceRestorer(approved_bytes(config["refinement"],config["refinement_sha256"],256*1024**2),512,12)
    surface["texture_bgr"]=model.apply(surface["texture_bgr"],coverage,threading.Event())
    # Preserve the approved runtime camera, not the capture camera.
    with (candidate/"appearance_surface.npz").open("xb") as file:
        np.savez_compressed(file,**surface)
    report={"schema":1,"persona_id":persona_id,"persona_version":persona_version,
            "base_avatar_sha256":base_digest,"reference_sha256":hashlib.sha256(reference_raw).hexdigest(),
            "configuration_sha256":pin,"flame_sha256":config["flame_sha256"],
            "refinement_sha256":config["refinement_sha256"],
            "observed_fraction":float(np.mean(coverage>0)),
            "surface_sha256":hashlib.sha256((candidate/"appearance_surface.npz").read_bytes()).hexdigest(),
            "approved":False}
    (candidate/"appearance_provenance.json").write_text(json.dumps(report,sort_keys=True,allow_nan=False))
    return report


def candidate_surface(avatar,persona,version):
    """Use only the optional pair covered by the final approved avatar digest."""
    avatar=Path(avatar)
    surface=avatar/"appearance_surface.npz"
    provenance=avatar/"appearance_provenance.json"
    if not any(path.exists() or path.is_symlink() for path in (surface,provenance)):
        return None
    from rt1_musetalk_flame import approved_bytes
    if provenance.is_symlink() or not provenance.is_file() or provenance.stat().st_size>65536:
        raise ValueError("invalid candidate appearance provenance")
    report=json.loads(provenance.read_bytes())
    if report.get("persona_id")!=persona or report.get("persona_version")!=version:
        raise ValueError("candidate appearance identity mismatch")
    return approved_bytes(surface,report["surface_sha256"],128*1024**2)
