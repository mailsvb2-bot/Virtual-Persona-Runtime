"""Depth-tested textured triangle rendering for the canonical MuseTalk owner.

This is a CPU reference renderer, not a neural photorealism claim. The asset
must contain an approved camera, UV atlas and material assignment. Additional
rigged eye/teeth/tongue meshes can be supplied as part of the same surface.
"""
import io
import numpy as np


def rasterize(vertices, triangles, uv, texture, camera, size, light, opacity, *, stop=None):
    """Orthographic camera in pixel coordinates; smaller depth is closer."""
    h, w = size
    vertices, triangles, uv, texture, camera, light, opacity = map(
        np.asarray, (vertices, triangles, uv, texture, camera, light, opacity))
    if (not 1 <= h <= 2160 or not 1 <= w <= 3840 or h*w > 8_294_400
            or vertices.ndim != 2 or vertices.shape[1] != 3 or not 3 <= len(vertices) <= 20000
            or triangles.ndim != 2 or triangles.shape[1] != 3
            or triangles.dtype.kind not in "iu" or not 1 <= len(triangles) <= 40000
            or np.min(triangles) < 0 or np.max(triangles) >= len(vertices)
            or uv.shape != (len(triangles), 3, 2) or np.min(uv) < 0 or np.max(uv) > 1
            or texture.ndim != 3 or texture.shape[2] != 3 or texture.dtype != np.uint8
            or min(texture.shape[:2]) < 2 or max(texture.shape[:2]) > 4096
            or camera.shape != (3, 4) or light.shape != (3,)
            or opacity.shape != (len(triangles),) or np.min(opacity) < 0 or np.max(opacity) > 1
            or not all(np.isfinite(a).all() for a in (vertices, uv, camera, light, opacity))):
        raise ValueError("invalid approved textured surface")
    length = np.linalg.norm(light)
    if length < 1e-8:
        raise ValueError("invalid surface lighting")
    light = light / length
    projected = vertices @ camera[:, :3].T + camera[:, 3]
    if not np.isfinite(projected).all() or np.max(np.abs(projected)) > 1e6:
        raise ValueError("invalid projected geometry")
    rgb = np.zeros((h, w, 3), dtype=np.uint8)
    alpha = np.zeros((h, w), dtype=np.float32)
    depth = np.full((h, w), np.inf, dtype=np.float32)
    th, tw = texture.shape[:2]
    # Bound total raster work even for malformed overlapping triangles.
    budget = 12 * h * w
    for i, face in enumerate(triangles):
        if stop is not None and stop.is_set():
            raise InterruptedError("surface rendering cancelled")
        if opacity[i] == 0:
            continue
        p = projected[face]
        x0, y0 = np.maximum(0, np.floor(p[:, :2].min(axis=0))).astype(int)
        x1, y1 = np.minimum([w, h], np.ceil(p[:, :2].max(axis=0)) + 1).astype(int)
        if x1 <= x0 or y1 <= y0:
            continue
        budget -= (x1-x0)*(y1-y0)
        if budget < 0:
            raise RuntimeError("surface raster budget exceeded")
        a, b = p[1, :2]-p[0, :2], p[2, :2]-p[0, :2]
        det = a[0]*b[1]-a[1]*b[0]
        if abs(det) < 1e-8:
            continue
        yy, xx = np.mgrid[y0:y1, x0:x1]
        x, y = xx+.5-p[0,0], yy+.5-p[0,1]
        u = (x*b[1]-y*b[0])/det
        v = (a[0]*y-a[1]*x)/det
        t = 1-u-v
        z = t*p[0,2]+u*p[1,2]+v*p[2,2]
        local_depth = depth[y0:y1,x0:x1]
        mask = (t >= -1e-7) & (u >= -1e-7) & (v >= -1e-7) & (z < local_depth)
        if not mask.any():
            continue
        coord = t[mask,None]*uv[i,0]+u[mask,None]*uv[i,1]+v[mask,None]*uv[i,2]
        tx = np.clip(coord[:,0],0,1)*(tw-1)
        ty = (1-np.clip(coord[:,1],0,1))*(th-1)
        ix, iy = tx.astype(int), ty.astype(int)
        fx, fy = (tx-ix)[:,None], (ty-iy)[:,None]
        jx, jy = np.minimum(ix+1,tw-1), np.minimum(iy+1,th-1)
        pixels = ((1-fx)*(1-fy)*texture[iy,ix]+fx*(1-fy)*texture[iy,jx]
                  +(1-fx)*fy*texture[jy,ix]+fx*fy*texture[jy,jx])
        # Camera-space geometric normals; ambient + bounded diffuse light.
        world = vertices[face]
        normal = np.cross(world[1]-world[0], world[2]-world[0])
        norm = np.linalg.norm(normal)
        if norm < 1e-12:
            continue
        shade = .65 + .35*max(0., float(np.dot(normal/norm,light)))
        rgb[y0:y1,x0:x1][mask] = np.clip(pixels*shade,0,255).astype(np.uint8)
        alpha[y0:y1,x0:x1][mask] = opacity[i]
        local_depth[mask] = z[mask]
    return rgb, alpha, depth


class TexturedSurface:
    """Immutable approved texture and topology, reused by the existing track."""
    def __init__(self, raw, faces):
        with np.load(io.BytesIO(raw), allow_pickle=False) as data:
            if set(data.files) != {"uv", "texture_bgr", "camera", "light", "opacity", "triangles"}:
                raise ValueError("unexpected textured surface asset")
            self.uv = data["uv"]
            self.texture = data["texture_bgr"]
            self.camera = data["camera"]
            self.light = data["light"]
            self.opacity = data["opacity"]
            self.faces = data["triangles"]
        if not np.array_equal(self.faces, faces):
            raise ValueError("texture topology differs from fitted FLAME")
        if self.camera.shape != (3,4) or not np.isfinite(self.camera).all():
            raise ValueError("invalid approved camera")

    def apply(self, frame, vertices, protected_y, stop, *, anatomy=None,
              attachment_vertices=None, restorer=None):
        faces, uv, opacity = self.faces, self.uv, self.opacity
        if anatomy is not None:
            if attachment_vertices is None:
                raise ValueError("anatomical deformation required")
            faces = np.concatenate((faces,anatomy.triangles+len(vertices)))
            uv = np.concatenate((uv,anatomy.uv))
            opacity = np.concatenate((opacity,anatomy.opacity))
            vertices = np.concatenate((vertices,attachment_vertices))
        rgb, alpha, _ = rasterize(vertices, faces, uv, self.texture,
                                  self.camera, frame.shape[:2], self.light,
                                  opacity, stop=stop)
        # Existing MuseTalk remains the articulation owner. Preserve all lower
        # facial pixels and soften the transition above the protected boundary.
        cutoff = np.clip((protected_y - np.arange(frame.shape[0]))/8,0,1)
        alpha *= cutoff[:,None]
        a = alpha[:,:,None]
        composite = np.rint(frame*(1-a)+rgb*a).astype(np.uint8)
        return restorer.apply(composite,alpha,stop) if restorer is not None else composite
