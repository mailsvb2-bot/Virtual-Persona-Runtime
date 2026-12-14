"""Bounded per-utterance native SDK stream, owned by the existing video track."""
import queue
import subprocess
import threading
import time
from pathlib import Path
import numpy as np
from rt1_musetalk_flame import approved_bytes


class SdkStream:
    def __init__(self, config, width, intent):
        approved_bytes(config["executable"], config["executable_sha256"], 128 * 1024**2)
        self.width = width
        self.intent = intent
        self.emotions = config["emotions"][intent]
        self.process = subprocess.Popen(
            [str(Path(config["executable"]).resolve()), str(Path(config["model"]).resolve()), "--stream"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        )
        self.lines = queue.Queue(maxsize=1600)
        self.closed = threading.Event()
        self.next_timestamp = None
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        try:
            while not self.closed.is_set():
                line = self.process.stdout.readline(8192)
                if not line or len(line) >= 8192:
                    break
                self.lines.put(line, timeout=1)
        except (OSError, queue.Full):
            pass
        finally:
            self.closed.set()

    def request(self, pcm, stop):
        if len(pcm) not in (0, 12800):
            raise ValueError("invalid native stream PCM window")
        if stop.is_set() or self.closed.is_set():
            raise RuntimeError("native stream unavailable")
        fields = " ".join(f"{key}={value}" for key, value in sorted(self.emotions.items()))
        header = f"{len(pcm)//2} {fields}\n".encode("ascii")
        self.process.stdin.write(header + pcm)
        self.process.stdin.flush()
        result = []
        deadline = time.monotonic() + 3
        while not stop.is_set() and time.monotonic() < deadline:
            try:
                line = self.lines.get(timeout=.05)
            except queue.Empty:
                if self.closed.is_set():
                    break
                continue
            if line == b"END\n":
                return result
            parts = line.decode("ascii").split()
            if len(parts) != self.width + 1 or len(result) >= 1500:
                raise RuntimeError("invalid native frame")
            start, end = map(int, parts[0].split(":"))
            if start < 0 or end <= start or (self.next_timestamp is not None and start != self.next_timestamp):
                raise RuntimeError("native frame timestamp discontinuity")
            self.next_timestamp = end
            weights = np.asarray([float(x) for x in parts[1:]])
            if not np.isfinite(weights).all():
                raise RuntimeError("invalid native weight")
            result.append(weights)
        raise RuntimeError("native stream cancelled or timed out")

    def close(self):
        self.closed.set()
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait(timeout=2)
        self.process.stdin.close()
        self.process.stdout.close()
        self.reader.join(timeout=.2)
