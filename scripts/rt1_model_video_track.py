"""Canonical model-independent frame producer. No session registry or RTP owner.
Models may buffer a bounded number of PCM windows and return complete batches.
The existing media lifecycle remains the sole STOP and admission authority.
"""
from __future__ import annotations
import asyncio
from fractions import Fraction
import logging
import queue
import threading
import time

LOG = logging.getLogger("rt1.video")
SAMPLE_RATE = 16000
VIDEO_FPS = 25
VIDEO_RTP_CLOCK_HZ = 90000
VIDEO_FRAME_PTS = VIDEO_RTP_CLOCK_HZ // VIDEO_FPS
VIDEO_TIME_BASE = Fraction(1, VIDEO_RTP_CLOCK_HZ)
SAMPLES_PER_FRAME = SAMPLE_RATE // VIDEO_FPS  # 40 ms / generated video frame
PCM_BYTES_PER_SAMPLE = 2  # PCM16LE mono
CHUNK_FRAMES = 10         # 400 ms of authorized PCM for Whisper context
PCM_WINDOW_SAMPLES = CHUNK_FRAMES * SAMPLES_PER_FRAME
PCM_WINDOW_BYTES = PCM_WINDOW_SAMPLES * PCM_BYTES_PER_SAMPLE
MAX_AUDIO_CHUNKS = 4
MAX_VIDEO_FRAMES = 25


def validate_frame_batch(frames, expected_shape=None, *, frame_count=CHUNK_FRAMES):
    """Validate the sender's actual 8-bit BGR video contract, without pixels in evidence.

    This is a structural CUDA output check, NOT proof of lip-sync or face quality.
    A later window may not silently change frame geometry or pixel encoding.
    """
    if len(frames) != frame_count:
        raise RuntimeError("real model did not produce expected BGR frames")
    shape = expected_shape
    for frame in frames:
        frame_shape = getattr(frame, "shape", None)
        if (getattr(frame, "ndim", None) != 3
                or not isinstance(frame_shape, tuple)
                or len(frame_shape) != 3
                or frame_shape[2] != 3
                or not all(isinstance(n, int) and n > 0 for n in frame_shape)
                or str(getattr(frame, "dtype", "")) != "uint8"):
            raise RuntimeError("MuseTalk CUDA output must be nonempty uint8 BGR")
        if shape is None:
            shape = frame_shape
        elif frame_shape != shape:
            raise RuntimeError("MuseTalk CUDA output frame dimensions changed")
    return shape



class _TrackTransportBackpressure(RuntimeError):
    """Session-local RTP/queue failure, not a shared CUDA model failure."""


class ModelVideoTrack:
    """Created as an aiortc.VideoStreamTrack subclass at runtime.

    Heavy model inference runs in exactly one bounded producer per track;
    the aiortc event loop never executes CUDA kernels.
    """

    def __new__(cls, renderer, operation_id: str, generation: int):
        from aiortc import VideoStreamTrack
        from av import VideoFrame
        import numpy as np

        class Track(VideoStreamTrack):
            def __init__(self):
                super().__init__()
                self._renderer = renderer
                self._window_frames = getattr(renderer, 'window_frames', CHUNK_FRAMES)
                if (type(self._window_frames) is not int or not 1 <= self._window_frames <= 32):
                    raise ValueError('unsupported model window')
                self._window_bytes = self._window_frames * SAMPLES_PER_FRAME * PCM_BYTES_PER_SAMPLE
                self._pcm = bytearray()
                self._pcm_intent = None
                self._chunks = queue.Queue(maxsize=MAX_AUDIO_CHUNKS)
                self._frames = queue.Queue(maxsize=max(MAX_VIDEO_FRAMES, self._window_frames))
                self._lock = threading.Lock()
                self._stop = threading.Event()
                self._failed = None
                self._cleanup_failed = False
                self._frame_index = 0
                self._audio_track = None
                self._current = renderer._prepare_sample.copy()
                self._idle_frames = getattr(renderer, "_idle_frames", (self._current,))
                self._idle_index = 0
                factory = getattr(renderer, "open_frame_session", None)
                self._model_session = factory(operation_id, generation) if factory else None
                self._producer = threading.Thread(
                    target=self._process, name="rt1-model-frame",
                    daemon=True,
                )
                try:
                    self._producer.start()
                except BaseException:
                    # No producer owns cleanup until start succeeds.
                    if self._model_session is not None:
                        self._model_session.close()
                    raise

            def bind_audio_track(self, audio):
                # Before the sender publishes any PCM, bind the single
                # existing RTP audio track. Only model-rendered video frames
                # can release their matching audio chunk into that sender.
                with self._lock:
                    if self._audio_track is not None:
                        raise RuntimeError("MuseTalk audio sender already bound")
                    self._audio_track = audio

            def push_pcm(self, pcm: bytes, *, final: bool = False, intent=None):
                if not pcm or len(pcm) % 640 or type(final) is not bool:
                    raise ValueError("PCM must contain whole 20ms frames and a valid final marker")
                with self._lock:
                    if self._stop.is_set() or self.readyState != "live":
                        raise RuntimeError("Persona video sender stopped")
                    if self._failed is not None:
                        raise RuntimeError("Video model renderer failed") from self._failed
                    if not renderer.ready():
                        raise RuntimeError("Video model renderer unavailable")
                    # No unbounded buffering and no silent discarded speech.
                    if intent not in (None, "neutral", "empathetic", "joyful",
                                      "serious", "reflective", "playful"):
                        raise ValueError("invalid delivery intent")
                    if self._pcm and self._pcm_intent != intent:
                        raise ValueError("delivery intent changed before utterance boundary")
                    whole = bytes(self._pcm) + pcm
                    if final and len(whole) % self._window_bytes:
                        # An explicit utterance boundary is the ONLY safe
                        # time to pad. A timer would inject silence between
                        # the canonical provider's paced streaming chunks.
                        whole += bytes(self._window_bytes - len(whole) % self._window_bytes)
                    chunks = len(whole) // self._window_bytes
                    if self._chunks.qsize() + chunks > MAX_AUDIO_CHUNKS:
                        raise RuntimeError("MuseTalk PCM backlog exceeded")
                    self._pcm = bytearray(whole[chunks * self._window_bytes:])
                    self._pcm_intent = intent if self._pcm else None
                    for start in range(0, chunks * self._window_bytes, self._window_bytes):
                        self._chunks.put_nowait((whole[start:start + self._window_bytes], intent,
                                                 final and start + self._window_bytes == chunks * self._window_bytes))

            def _process(self):
                import numpy as np
                session = self._model_session
                pending = queue.Queue(maxsize=MAX_AUDIO_CHUNKS)

                def release(batches):
                    for frames in batches:
                        if self._stop.is_set() or not renderer.ready():
                            return
                        validate_frame_batch(frames, self._current.shape, frame_count=self._window_frames)
                        try:
                            payload = pending.get_nowait()
                        except queue.Empty as error:
                            raise RuntimeError("model emitted unsolicited video") from error
                        if self._audio_track is None:
                            raise _TrackTransportBackpressure("video session audio sender not bound")
                        self._frame_index += len(frames)
                        for frame in frames:
                            if self._stop.is_set():
                                return
                            try:
                                self._frames.put(frame, timeout=0.2)
                            except queue.Full:
                                raise _TrackTransportBackpressure("video frame backlog exceeded")
                        if self._stop.is_set() or not renderer.ready():
                            return
                        try:
                            self._audio_track.push_pcm(payload)
                        except Exception as error:
                            raise _TrackTransportBackpressure("session audio sender rejected PCM") from error

                try:
                    while not self._stop.is_set():
                        try:
                            payload, intent, final = self._chunks.get(timeout=0.1)
                        except queue.Empty:
                            continue
                        if self._stop.is_set() or not renderer.ready():
                            return
                        if pending.full():
                            raise RuntimeError("model lookahead exceeded canonical bound")
                        pending.put_nowait(payload)
                        pcm = np.frombuffer(payload, dtype="<i2")
                        if session is None:
                            release((renderer._infer(pcm, self._frame_index),))
                        else:
                            release(session.push(pcm, intent, final, self._stop))
                        if not renderer.ready():
                            return
                        if final and not pending.empty() and not self._stop.is_set():
                            raise RuntimeError("model did not drain final PCM window")
                except Exception as error:
                    if not self._stop.is_set():
                        self._failed = error
                        if isinstance(error, _TrackTransportBackpressure):
                            LOG.warning("video session transport failed; canonical STOP required", exc_info=True)
                        else:
                            renderer._healthy = False
                            LOG.exception("video model inference failed; renderer not ready")
                finally:
                    if session is not None:
                        try:
                            session.close()
                        except Exception as error:
                            self._failed = error
                            renderer._healthy = False
                            self._cleanup_failed = True
                            LOG.exception("model session cleanup unconfirmed")

            def render_failed(self) -> bool:
                """Expose asynchronous GPU/transport failures to the ONE ledger owner."""
                return self._failed is not None

            async def next_timestamp(self):
                """Pace *model-generated* frames at 25 fps, not aiortc's 30.

                RTP's 90 kHz video clock advances 3,600 ticks per frame.
                Match MuseTalk's 40 ms PCM/frame and never accelerate video
                to aiortc's 30 fps diagnostic VideoStreamTrack default.
                """
                from aiortc.mediastreams import MediaStreamError
                if self.readyState != "live" or self._stop.is_set():
                    raise MediaStreamError
                if not hasattr(self, "_timestamp"):
                    self._start = time.monotonic()
                    self._timestamp = 0
                else:
                    self._timestamp += VIDEO_FRAME_PTS
                    deadline = self._start + self._timestamp / VIDEO_RTP_CLOCK_HZ
                    await asyncio.sleep(max(0.0, deadline - time.monotonic()))
                return self._timestamp, VIDEO_TIME_BASE

            async def recv(self):
                from aiortc.mediastreams import MediaStreamError
                if self.readyState != "live" or self._stop.is_set():
                    raise MediaStreamError
                if self._failed is not None or not renderer.ready():
                    raise MediaStreamError
                pts, time_base = await self.next_timestamp()
                # STOP can arrive while pacing the next 25 fps frame.
                # Never release an already-revoked image after that await.
                if (self.readyState != "live" or self._stop.is_set()
                        or self._failed is not None or not renderer.ready()):
                    raise MediaStreamError
                try:
                    self._current = self._frames.get_nowait()
                    self._idle_index = 0
                except queue.Empty:
                    # Speech always wins over idle. Ping-pong the silence
                    # frames to avoid a hard jump at the end of the loop.
                    # Never replay a frozen speaking mouth during silence.
                    count = len(self._idle_frames)
                    period = max(1, 2 * (count - 1))
                    index = self._idle_index % period
                    self._current = self._idle_frames[min(index, period - index)]
                    self._idle_index = (self._idle_index + 1) % period
                frame = VideoFrame.from_ndarray(
                    np.ascontiguousarray(self._current), format="bgr24"
                )
                frame.pts, frame.time_base = pts, time_base
                return frame

            def stop(self):
                self._stop.set()
                with self._lock:
                    self._pcm.clear()
                super().stop()

            def wait_quiesced(self, timeout: float) -> bool:
                """Only the canonical sender STOP may await this GPU fence."""
                self._producer.join(timeout=max(0.0, timeout))
                return not self._producer.is_alive() and not self._cleanup_failed

        return Track()


