"""Multi-view texture reconstruction and per-track head pose.

Calibrated observations must come from an authorized owner's photos/video.
No unobserved surface is invented: the approved base atlas fills gaps.
"""
import numpy as np


def fuse_atlas(base, observations, confidence):
    base, observations, confidence = map(np.asarray,(base,observations,confidence))
    if (base.ndim != 3 or base.shape[2] != 3 or base.dtype != np.uint8
            or observations.ndim != 4 or observations.shape[1:] != base.shape
            or not 1 <= len(observations) <= 64
            or confidence.shape != observations.shape[:-1]
            or not np.isfinite(observations).all() or not np.isfinite(confidence).all()
            or np.min(observations)<0 or np.max(observations)>255
            or np.min(confidence)<0 or np.max(confidence)>1):
        raise ValueError("invalid multiview observations")
    total = confidence.sum(axis=0)
    mean = (observations*confidence[...,None]).sum(axis=0)/np.maximum(total[...,None],1e-8)
    # Reject views with divergent color; retain the established atlas where
    # coverage is insufficient, rather than inventing the unseen face.
    error = np.mean(np.abs(observations-mean),axis=-1)
    robust = confidence*np.minimum(1,24/np.maximum(error,1e-8))
    weight = robust.sum(axis=0)
    color = (observations*robust[...,None]).sum(axis=0)/np.maximum(weight[...,None],1e-8)
    amount = np.clip(weight,0,1)[...,None]
    return np.rint(base*(1-amount)+color*amount).astype(np.uint8)


def rotation(yaw,pitch,roll):
    y,p,r = np.deg2rad([yaw,pitch,roll])
    cy,sy,cp,sp,cr,sr = np.cos(y),np.sin(y),np.cos(p),np.sin(p),np.cos(r),np.sin(r)
    return np.array([[cr,-sr,0],[sr,cr,0],[0,0,1]]) @ np.array([[1,0,0],[0,cp,-sp],[0,sp,cp]]) @ np.array([[cy,0,sy],[0,1,0],[-sy,0,cy]])


class HeadPose:
    """Track-local state. Conservative upper-face movement until full-face
    articulation and silhouette acceptance permit larger rotations."""
    TARGETS = {"neutral":(0,0,0),"empathetic":(0,1,-1),
               "joyful":(1,-1,1),"serious":(0,-1,0),
               "reflective":(3,1,-1),"playful":(-3,-1,1)}

    def __init__(self):
        self.angles = np.zeros(3)

    def advance(self,intent,energy):
        target = np.asarray(self.TARGETS.get(intent,self.TARGETS["neutral"]),float)
        target[1] += min(1.,max(0.,float(energy)))*.5
        self.angles += .12*(target-self.angles)
        return rotation(*self.angles)


def rotate_mesh(vertices, matrix, pivot):
    vertices,matrix,pivot = map(np.asarray,(vertices,matrix,pivot))
    if (matrix.shape != (3,3) or pivot.shape != (3,)
            or not np.isfinite(matrix).all() or not np.isfinite(pivot).all()
            or not np.allclose(matrix.T@matrix,np.eye(3),atol=1e-6)
            or not np.isclose(np.linalg.det(matrix),1,atol=1e-6)):
        raise ValueError("invalid rigid head transform")
    return (vertices-pivot)@matrix.T+pivot
