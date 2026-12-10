#!/usr/bin/env python3
"""Dedicated Linux ComfyUI process supervisor; no GPU or financial ledger."""
import argparse
import http.server
import json
import os
import pathlib
import re
import subprocess
import threading
import time

JOB = re.compile(r"[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}")
UNIT = "vpr-h3-private-worker.service"


def systemctl(*args):
    return subprocess.run(["systemctl", "--user", *args], check=True,
                          capture_output=True, text=True, timeout=8).stdout


class Supervisor:
    def __init__(self, journal):
        self.journal = pathlib.Path(journal)
        self.lock = threading.Lock()
        self.active = None
        self.deadline = 0.0
        self.stopped = None

    def stop_worker(self):
        systemctl("stop", UNIT)
        state = systemctl("show", UNIT, "--property=ActiveState,MainPID")
        fields = dict(line.split("=", 1) for line in state.splitlines())
        if fields.get("ActiveState") != "inactive" or fields.get("MainPID") != "0":
            raise RuntimeError("worker stop unconfirmed")

    def recover_at_startup(self):
        """Quarantine any pre-existing journal before accepting ARM requests."""
        with self.lock:
            self.stop_worker()
            try:
                job = self.journal.read_text(encoding="ascii")
            except FileNotFoundError:
                return
            if not JOB.fullmatch(job):
                raise ValueError("invalid recovery journal")
            self.stopped = job

    def arm(self, job, millis):
        with self.lock:
            if (not isinstance(job, str) or not JOB.fullmatch(job)
                    or self.active is not None or self.stopped == job):
                raise ValueError("unresolved worker lease")
            if type(millis) is not int or not 1 <= millis <= 300000:
                raise ValueError("invalid deadline")
            if self.journal.read_text(encoding="ascii") != job:
                raise ValueError("journal mismatch")
            # Arm before dispatch. RuntimeMaxSec is a second, OS-owned deadline
            # even if this supervisor itself dies. Restart is never automatic.
            self.stop_worker()
            if systemctl("show", UNIT, "--property=Restart", "--value").strip() != "no":
                raise ValueError("automatic worker restart forbidden")
            systemctl("set-property", "--runtime", UNIT,
                      f"RuntimeMaxSec={millis}ms", "KillMode=control-group",
                      "TimeoutStopSec=1s", "SendSIGKILL=yes")
            self.stopped = None
            self.active = job
            self.deadline = time.monotonic() + millis / 1000
            try:
                systemctl("start", UNIT)
            except Exception:
                self.stop_worker()
                self.stopped = job
                self.active = None
                raise

    def stop(self, job):
        with self.lock:
            if self.active is None and self.stopped == job:
                self.stop_worker()
                return
            if self.active != job:
                raise ValueError("lease mismatch")
            self.stop_worker()
            self.stopped = job
            self.active = None

    def recover(self, job):
        with self.lock:
            if not isinstance(job, str) or not JOB.fullmatch(job):
                raise ValueError("invalid job identity")
            if self.active is not None and self.active != job:
                raise ValueError("different active lease")
            if self.journal.read_text(encoding="ascii") != job:
                raise ValueError("journal mismatch")
            self.stop_worker()
            self.stopped = job
            self.active = None

    def watchdog(self):
        while True:
            time.sleep(0.1)
            with self.lock:
                if self.active is None:
                    continue
                try:
                    owner_present = self.journal.read_text(encoding="ascii") == self.active
                except OSError:
                    owner_present = False
                if not owner_present or time.monotonic() >= self.deadline:
                    try:
                        self.stop_worker()
                        self.stopped = self.active
                        self.active = None
                    except Exception:
                        # Keep quarantine; systemd still owns the hard deadline.
                        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--journal", required=True, type=pathlib.Path)
    parser.add_argument("--port", required=True, type=int)
    args = parser.parse_args()
    secret = os.environ["VPR_H3_SUPERVISOR_TOKEN"]
    if len(secret) < 32 or not args.journal.is_absolute():
        parser.error("private journal and strong supervisor token required")
    supervisor = Supervisor(args.journal)
    supervisor.recover_at_startup()
    import hmac

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            try:
                if not hmac.compare_digest(self.headers.get("Authorization", ""),
                                           "Bearer " + secret):
                    self.send_error(403)
                    return
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= 1024:
                    raise ValueError("invalid body")
                body = json.loads(self.rfile.read(size))
                job = body["job_id"]
                if self.path == "/arm":
                    supervisor.arm(job, body["maximum_millis"])
                elif self.path == "/stop":
                    supervisor.stop(job)
                elif self.path == "/recover":
                    supervisor.recover(job)
                else:
                    self.send_error(404)
                    return
                result = json.dumps({"job_id": job, "ok": True}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(result)))
                self.end_headers()
                self.wfile.write(result)
            except (OSError, ValueError, KeyError, RuntimeError, subprocess.SubprocessError):
                self.send_error(503)

    threading.Thread(target=supervisor.watchdog, daemon=True).start()
    http.server.ThreadingHTTPServer(("127.0.0.1", args.port), Handler).serve_forever()


if __name__ == "__main__":
    main()
