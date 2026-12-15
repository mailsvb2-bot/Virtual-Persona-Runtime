"""Build a candidate UV atlas from independently authorized calibrated views.

Each NPZ contains BGR atlas samples and per-texel visibility/confidence,
produced by the approved reconstruction operator. Does not accept guessed
camera calibration, silently fill unseen regions or approve its own result.
"""
import argparse
import hashlib
import io
import json
import os
import numpy as np
from rt1_musetalk_flame import approved_bytes
from rt1_musetalk_multiview import fuse_atlas


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for name in ("surface","surface-sha256","output"):
        parser.add_argument("--"+name,required=True)
    parser.add_argument("--authorized-owner-recording",action="store_true",required=True)
    parser.add_argument("--views")
    parser.add_argument("--views-sha256")
    parser.add_argument("--media",nargs=2,action="append",metavar=("PATH","SHA256"))
    for name in ("profile","profile-sha256","flame","flame-sha256","dense-model","dense-model-sha256",
                 "refinement","refinement-sha256"):
        parser.add_argument("--"+name)
    args=parser.parse_args()
    if bool(args.views)==bool(args.media):
        parser.error("choose calibrated views or authorized raw media")
    if bool(args.refinement)!=bool(args.refinement_sha256):
        parser.error("refinement model requires exact digest")
    with np.load(io.BytesIO(approved_bytes(args.surface,args.surface_sha256,128*1024**2)),allow_pickle=False) as data:
        surface={key:data[key] for key in data.files}
    provenance={}
    if args.views:
        with np.load(io.BytesIO(approved_bytes(args.views,args.views_sha256,256*1024**2)),allow_pickle=False) as data:
            if set(data.files)!={"observations","confidence"}:
                raise ValueError("invalid calibrated views")
            surface["texture_bgr"]=fuse_atlas(surface["texture_bgr"],data["observations"],data["confidence"])
            coverage=np.clip(data["confidence"].sum(axis=0),0,1)
        provenance["views_sha256"]=args.views_sha256
    else:
        if not all((args.profile,args.profile_sha256,args.flame,args.flame_sha256,args.dense_model,args.dense_model_sha256)) or len(args.media)>16:
            parser.error("raw media requires approved profile, FLAME and dense model; maximum 16 sources")
        from rt1_musetalk_dense_motion import DenseDetector
        from rt1_musetalk_atlas_extract import extract
        profile=json.loads(approved_bytes(args.profile,args.profile_sha256,65536))
        if profile.get("dense_model_sha256")!=args.dense_model_sha256:
            raise ValueError("profile detector binding mismatch")
        detector=DenseDetector(args.dense_model,args.dense_model_sha256)
        try:
            surface["texture_bgr"],coverage,count=extract(
                surface,profile,approved_bytes(args.flame,args.flame_sha256,128*1024**2),
                detector,args.media)
        finally:
            detector.close()
        provenance.update(profile_sha256=args.profile_sha256,flame_sha256=args.flame_sha256,
                          dense_model_sha256=args.dense_model_sha256,
                          media_sha256=[pin for _,pin in args.media],accepted_views=count,
                          persona_id=profile["persona_id"],persona_version=profile["persona_version"],
                          avatar_sha256=profile["avatar_sha256"])
    if args.refinement:
        from rt1_musetalk_appearance import AppearanceRestorer
        import threading
        model=AppearanceRestorer(approved_bytes(args.refinement,args.refinement_sha256,256*1024**2),512,12)
        surface["texture_bgr"]=model.apply(surface["texture_bgr"],coverage,threading.Event())
        provenance["refinement_sha256"]=args.refinement_sha256
    provenance["observed_fraction"]=float(np.mean(coverage>0))
    output=io.BytesIO()
    np.savez_compressed(output,**surface)
    raw=output.getvalue()
    fd=os.open(args.output,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)
    with os.fdopen(fd,"wb") as file:
        file.write(raw)
    print(json.dumps({"approved":False,"surface_sha256":hashlib.sha256(raw).hexdigest(),
                      "source_surface_sha256":args.surface_sha256,**provenance}))


if __name__=="__main__":
    main()
