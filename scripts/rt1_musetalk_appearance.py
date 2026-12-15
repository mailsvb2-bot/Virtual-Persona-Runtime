"""Optional approved neural appearance restoration (ONNX, OpenCV DNN).

Contract: one RGB float32 NCHW image in [0,1], one image of identical shape.
Models requiring other normalization or extra inputs need explicit conversion.
No network downloads, no identity inference, no claim of model acceptance.
"""
import numpy as np


class AppearanceRestorer:
    def __init__(self, raw, size, maximum_delta):
        import cv2
        if type(size) is not int or size not in (256,512) or not 0 < maximum_delta <= 32:
            raise ValueError("invalid restoration configuration")
        self.size = size
        self.maximum_delta = maximum_delta
        self.net = cv2.dnn.readNetFromONNX(np.frombuffer(raw,dtype=np.uint8))
        self.net.setPreferableBackend(cv2.dnn.DNN_BACKEND_OPENCV)
        self.net.setPreferableTarget(cv2.dnn.DNN_TARGET_CPU)
        import threading
        self.lock = threading.Lock()

    def apply(self, frame, alpha, stop):
        import cv2
        if stop.is_set():
            raise InterruptedError("appearance restoration cancelled")
        yy,xx = np.where(alpha > 0)
        if not len(xx):
            return frame
        x0,x1 = max(0,int(xx.min())-8),min(frame.shape[1],int(xx.max())+9)
        y0,y1 = max(0,int(yy.min())-8),min(frame.shape[0],int(yy.max())+9)
        crop = frame[y0:y1,x0:x1]
        blob = cv2.dnn.blobFromImage(crop,1/255,(self.size,self.size),swapRB=True)
        with self.lock:
            if stop.is_set():
                raise InterruptedError("appearance restoration cancelled")
            self.net.setInput(blob)
            output = self.net.forward()
        if stop.is_set():
            raise InterruptedError("appearance restoration cancelled")
        if (output.shape != (1,3,self.size,self.size) or not np.isfinite(output).all()
                or np.min(output)<-0.01 or np.max(output)>1.01):
            raise RuntimeError("approved appearance model violated output contract")
        restored = cv2.resize(output[0].transpose(1,2,0)[:,:,::-1],
                              (x1-x0,y1-y0))*255
        return blend_residual(frame,restored,alpha,(x0,y0,x1,y1),self.maximum_delta)


def blend_residual(frame, restored, alpha, bounds, maximum_delta):
    x0,y0,x1,y1 = bounds
    result = frame.copy()
    crop = frame[y0:y1,x0:x1].astype(np.float32)
    delta = np.clip(restored-crop,-maximum_delta,maximum_delta)
    result[y0:y1,x0:x1] = np.rint(np.clip(
        crop+delta*alpha[y0:y1,x0:x1,None],0,255)).astype(np.uint8)
    return result
