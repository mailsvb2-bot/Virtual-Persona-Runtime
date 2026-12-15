"""Offline reconstruction of a UV atlas from consented owner media.

Use explicit FLAME-to-MediaPipe correspondences, robust weak-perspective
camera fitting and a shared triangle depth buffer. Never invent unseen texels.
"""
import io
import math
import numpy as np


def camera_fit(vertices, pixels):
    """Fit a proper scaled orthographic camera with robust outlier rejection."""
    x,y = np.asarray(vertices,float),np.asarray(pixels,float)
    if (x.ndim!=2 or x.shape[1]!=3 or y.shape!=(len(x),2) or len(x)<8
            or not np.isfinite(x).all() or not np.isfinite(y).all()):
        raise ValueError("invalid calibration correspondences")
    span=np.linalg.norm(np.ptp(y,axis=0))
    if span<30:
        raise ValueError("face too small for texture calibration")
    keep=np.ones(len(x),bool)
    for _ in range(3):
        a,b=x[keep],y[keep]
        center=a.mean(axis=0)
        if len(a)<8 or np.linalg.matrix_rank(a-center)<3:
            raise ValueError("degenerate camera calibration")
        affine=np.linalg.lstsq(a-center,b-b.mean(axis=0),rcond=None)[0].T
        u,s,vt=np.linalg.svd(affine,full_matrices=False)
        axes=u@vt
        scale=float(s.mean())
        if scale<=0 or s[0]/max(s[-1],1e-12)>1.5:
            raise ValueError("non-orthographic calibration")
        translation=b.mean(axis=0)-scale*axes@center
        error=np.linalg.norm(x@(scale*axes).T+translation-y,axis=1)
        keep=error<max(2.,span*.045)
    if keep.sum()<max(8,int(.75*len(x))) or np.sqrt(np.mean(error[keep]**2))>span*.035:
        raise ValueError("insufficient camera fit")
    depth=np.cross(axes[0],axes[1])
    return np.column_stack((scale*np.vstack((axes,depth)),np.r_[translation,0.]))


def barycentric(triangle,size):
    h,w=size
    p=np.asarray(triangle,float)
    lo=np.maximum(0,np.floor(p.min(axis=0))).astype(int)
    hi=np.minimum([w,h],np.ceil(p.max(axis=0))+1).astype(int)
    if np.any(hi<=lo):
        return None
    a,b=p[1]-p[0],p[2]-p[0]
    det=a[0]*b[1]-a[1]*b[0]
    if abs(det)<1e-8:
        return None
    yy,xx=np.mgrid[lo[1]:hi[1],lo[0]:hi[0]]
    x,y=xx+.5-p[0,0],yy+.5-p[0,1]
    u=(x*b[1]-y*b[0])/det
    v=(a[0]*y-a[1]*x)/det
    t=1-u-v
    mask=(u>=0)&(v>=0)&(t>=0)
    return yy[mask],xx[mask],np.stack((t[mask],u[mask],v[mask]),axis=1)


def sample_atlas(frame, vertices, faces, uv, camera, size):
    """Back-project visible triangles into UV space, using z-buffer occlusion."""
    h,w=frame.shape[:2]
    ah,aw=size
    if not 2<=ah<=2048 or not 2<=aw<=2048:
        raise ValueError("unsupported atlas dimensions")
    p=vertices@camera[:,:3].T+camera[:,3]
    if not np.isfinite(p).all() or np.max(np.abs(p))>1e6:
        raise ValueError("invalid camera projection")
    depth=np.full((h,w),np.inf,np.float32)
    owner=np.full((h,w),-1,np.int32)
    for i,face in enumerate(faces):
        tri=p[face]
        hit=barycentric(tri[:,:2],(h,w))
        if hit is None:
            continue
        yy,xx,b=hit
        z=b@tri[:,2]
        visible=z<depth[yy,xx]
        depth[yy[visible],xx[visible]]=z[visible]
        owner[yy[visible],xx[visible]]=i
    atlas=np.zeros((ah,aw,3),np.uint8)
    confidence=np.zeros((ah,aw),np.float32)
    uv_pixels=uv*np.array([aw,-ah])+np.array([0,ah])
    for i,face in enumerate(faces):
        tri=p[face]
        normal=np.cross(tri[1]-tri[0],tri[2]-tri[0])
        norm=np.linalg.norm(normal)
        if norm<1e-8:
            continue
        facing=abs(normal[2])/norm
        if facing<.2:
            continue
        hit=barycentric(uv_pixels[i],(ah,aw))
        if hit is None:
            continue
        yy,xx,b=hit
        xy=b@tri[:,:2]
        sx,sy=np.floor(xy).astype(int).T
        valid=(sx>=0)&(sx<w)&(sy>=0)&(sy<h)
        valid &= owner[np.clip(sy,0,h-1),np.clip(sx,0,w-1)]==i
        valid &= facing>confidence[yy,xx]
        yy,xx,sx,sy=yy[valid],xx[valid],sx[valid],sy[valid]
        atlas[yy,xx]=frame[sy,sx]
        confidence[yy,xx]=facing
    return atlas,confidence


def frames(path,raw):
    """Decode exact pinned bytes in a private temporary directory."""
    import cv2
    from pathlib import Path
    from tempfile import TemporaryDirectory
    suffix=Path(path).suffix.lower()
    if suffix in (".jpg",".jpeg",".png"):
        frame=cv2.imdecode(np.frombuffer(raw,np.uint8),cv2.IMREAD_COLOR)
        if frame is None:
            raise ValueError("invalid owner photo")
        yield frame
        return
    if suffix not in (".mp4",".mov",".webm",".avi",".mkv"):
        raise ValueError("unsupported owner media format")
    with TemporaryDirectory(prefix="vpr-appearance-") as directory:
        snapshot=Path(directory)/("source"+suffix)
        snapshot.write_bytes(raw)
        cap=cv2.VideoCapture(str(snapshot))
        try:
            fps,count=cap.get(cv2.CAP_PROP_FPS),cap.get(cv2.CAP_PROP_FRAME_COUNT)
            if not math.isfinite(fps) or not math.isfinite(count) or not 1<=fps<=60 or not 1<=count<=4500:
                raise ValueError("unsupported owner video")
            step=max(1,int(math.ceil(count/32)))
            for index in range(int(count)):
                ok,frame=cap.read()
                if not ok:
                    break
                if index%step==0:
                    yield frame
        finally:
            cap.release()


def extract(surface,profile,flame,detector,sources):
    import cv2
    from rt1_musetalk_flame import fit_flame,approved_bytes
    vertices,faces,_=fit_flame(profile,flame)
    if not np.array_equal(faces,surface["triangles"]):
        raise ValueError("surface topology mismatch")
    with np.load(io.BytesIO(flame),allow_pickle=False) as data:
        source,target=data["flame_indices"],data["mediapipe_indices"]
    base=surface["texture_bgr"]
    if max(base.shape[:2])>2048:
        raise ValueError("offline atlas exceeds bounded dimensions")
    # Incremental robust fusion avoids retaining all decoded frames or atlases.
    total=np.zeros(base.shape[:2],np.float32)
    color=np.zeros(base.shape,np.float32)
    accepted=0
    timestamp=0
    for path,pin in sources:
        for frame in frames(path,approved_bytes(path,pin,64*1024**2)):
            timestamp+=100
            h,w=frame.shape[:2]
            if max(h,w)>4096 or h*w>8388608:
                raise ValueError("owner frame too large")
            detected=detector.detect(frame,timestamp)
            if detected is None:
                continue
            landmarks,_=detected
            pixels=np.asarray(landmarks)[target,:2]*[w,h]
            try:
                camera=camera_fit(vertices[source],pixels)
            except ValueError:
                continue
            atlas,weight=sample_atlas(frame,vertices,faces,surface["uv"],camera,base.shape[:2])
            if np.count_nonzero(weight)<.01*weight.size:
                continue
            mean=color/np.maximum(total[:,:,None],1e-8)
            error=np.mean(np.abs(atlas-mean),axis=-1)
            weight*=np.where(total>0,np.minimum(1,24/np.maximum(error,1e-8)),1)
            color+=atlas*weight[:,:,None]
            total+=weight
            accepted+=1
            if accepted>=64:
                break
        if accepted>=64:
            break
    if accepted<1:
        raise ValueError("no calibrated owner media views")
    amount=np.clip(total,0,1)[:,:,None]
    result=np.rint(base*(1-amount)+color/np.maximum(total[:,:,None],1e-8)*amount).astype(np.uint8)
    return result,np.clip(total,0,1),accepted
