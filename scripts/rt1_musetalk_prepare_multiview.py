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
    for name in ("surface","surface-sha256","views","views-sha256","output"):
        parser.add_argument("--"+name,required=True)
    parser.add_argument("--authorized-owner-recording",action="store_true",required=True)
    args=parser.parse_args()
    with np.load(io.BytesIO(approved_bytes(args.surface,args.surface_sha256,128*1024**2)),allow_pickle=False) as data:
        surface={key:data[key] for key in data.files}
    with np.load(io.BytesIO(approved_bytes(args.views,args.views_sha256,256*1024**2)),allow_pickle=False) as data:
        if set(data.files)!={"observations","confidence"}:
            raise ValueError("invalid calibrated views")
        surface["texture_bgr"]=fuse_atlas(surface["texture_bgr"],data["observations"],data["confidence"])
    output=io.BytesIO()
    np.savez_compressed(output,**surface)
    raw=output.getvalue()
    fd=os.open(args.output,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)
    with os.fdopen(fd,"wb") as file:
        file.write(raw)
    print(json.dumps({"approved":False,"surface_sha256":hashlib.sha256(raw).hexdigest(),
                      "source_surface_sha256":args.surface_sha256,"views_sha256":args.views_sha256}))


if __name__=="__main__":
    main()
