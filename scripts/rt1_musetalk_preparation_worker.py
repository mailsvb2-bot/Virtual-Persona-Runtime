#!/usr/bin/env python3
"""Private single-owner preparation provider. No application scheduling authority.

The Rust owner job authorizes each PUT. Local durable operation receipts prevent
duplicate execution. A lost process is quarantined, never silently restarted.
Run on a dedicated Linux worker with an encrypted private data volume and TLS
proxy. The existing live media worker is not modified or restarted here.
"""
import fcntl
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from rt1_musetalk_renderer import prepared_avatar_digest


def hex_value(value, length):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{%d}" % length, value)


def atomic_json(path, value):
    tmp = path.with_suffix(".tmp")
    with tmp.open("w", encoding="utf-8") as handle:
        json.dump(value, handle)
        handle.flush()
        os.fsync(handle.fileno())
    os.replace(tmp, path)
    fd = os.open(path.parent, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


class Worker:
    def __init__(self, directory, owner, configuration, root, revision,
                 models, environment, gpu_id=0, timeout=600, *, engine='musetalk-v15', wav2vec=None):
        self.directory = Path(directory).resolve(strict=True)
        if self.directory.stat().st_mode & 0o077:
            raise ValueError("private operation directory required")
        if not hex_value(owner, 32) or not hex_value(configuration, 64):
            raise ValueError("invalid worker scope")
        self.owner = owner
        self.configuration = configuration
        self.root = Path(root).resolve(strict=True)
        self.revision, self.models, self.environment = revision, models, environment
        self.gpu_id, self.timeout = gpu_id, timeout
        self.engine, self.wav2vec = engine, wav2vec
        if engine not in ("musetalk-v15","soulx-flashhead-lite"):
            raise ValueError("unsupported preparation model")
        if engine == "soulx-flashhead-lite":
            from rt1_flashhead_renderer import REVISION
            if revision != REVISION or not all(hex_value(x,64) for x in (models,environment,wav2vec)):
                raise ValueError("invalid FlashHead preparation pins")
        self.lock = threading.RLock()
        self.processes = {}
        self.admitted_here = set()
        self.lease = (self.directory / ".worker.lock").open("a")
        fcntl.flock(self.lease, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def candidate_digest(self, folder):
        if self.engine == "soulx-flashhead-lite":
            from rt1_flashhead_preparation import candidate_digest
            return candidate_digest(folder)
        return prepared_avatar_digest(folder)

    def path(self, binding):
        return self.directory / binding["job_id"]

    def receipt(self, binding):
        folder = self.path(binding)
        if not folder.exists():
            return None
        record = json.loads((folder / "receipt.json").read_text())
        if any(record.get(key) != value for key, value in binding.items()):
            raise ValueError("foreign operation")
        return record

    def inspect(self, binding):
        with self.lock:
            record = self.receipt(binding)
            if (record and record["state"] == "pending"
                    and binding["job_id"] not in self.processes):
                record = self.recover_completed(binding, record)
            if record and record["state"] == "created":
                folder = self.path(binding)
                if self.candidate_digest(folder / "candidate") != record["avatar_sha256"]:
                    raise ValueError("prepared resource changed")
            return record

    def recover_completed(self, binding, record):
        folder = self.path(binding)
        completion = folder / "completed.json"
        if not completion.is_file() or completion.is_symlink():
            # The exclusive worker lease is inherited by the preparation
            # subprocess and upstream GPU process. After a fresh acquisition,
            # neither can still hold it. In this worker, finish() may however
            # have observed surviving descendants, so do not infer failure
            # for jobs launched by this instance.
            if (record.get("lease_protocol") == 1
                    and binding["job_id"] not in self.admitted_here):
                self.cleanup(binding)
                record.update(state="failed", avatar_sha256=None)
                atomic_json(folder / "receipt.json", record)
            return record
        report = json.loads(completion.read_text())
        if any(report.get(key) != binding[key] for key in
               ("persona_id", "persona_version", "reference_sha256")):
            raise ValueError("foreign completion")
        if any(report.get(key) != value for key, value in (
            ("source_revision", self.revision), ("models_sha256", self.models),
            ("environment_sha256", self.environment),
        )):
            raise ValueError("completion configuration mismatch")
        if self.engine == "soulx-flashhead-lite":
            if any(report.get(k)!=v for k,v in binding.items()) or report.get("wav2vec_sha256")!=self.wav2vec:
                raise ValueError("FlashHead completion binding mismatch")
        digest = self.candidate_digest(folder / "candidate")
        if report.get("avatar_sha256") != digest:
            raise ValueError("completion digest mismatch")
        (folder / "reference").unlink(missing_ok=True)
        record.update(state="created", avatar_sha256=digest)
        atomic_json(folder / "receipt.json", record)
        return record

    def start(self, binding, data):
        with self.lock:
            prior = self.receipt(binding)
            if prior is not None:
                return self.inspect(binding)
            # One GPU preparation per isolated worker. A crash-ambiguous
            # pending receipt blocks another attempt until operator resolution.
            for receipt in self.directory.glob("*/receipt.json"):
                existing = json.loads(receipt.read_text())
                if existing["state"] == "pending":
                    prior_binding = {key: existing[key] for key in binding}
                    if prior_binding["owner_id"] != self.owner or (
                        prior_binding["configuration_sha256"] != self.configuration
                    ):
                        raise RuntimeError("foreign pending preparation")
                    if self.inspect(prior_binding)["state"] == "pending":
                        raise RuntimeError("unresolved preparation")
            if hashlib.sha256(data).hexdigest() != binding["reference_sha256"]:
                raise ValueError("reference mismatch")
            folder = self.path(binding)
            folder.mkdir(mode=0o700)
            self.admitted_here.add(binding["job_id"])
            # Only jobs admitted by this lease-aware protocol can be recovered
            # from an absent completion. Legacy ambiguous jobs remain fenced.
            record = dict(binding, state="pending", avatar_sha256=None,
                          lease_protocol=1)
            atomic_json(folder / "receipt.json", record)
            reference = folder / "reference"
            with reference.open("xb") as handle:
                handle.write(data)
                handle.flush()
                os.fsync(handle.fileno())
            if self.engine == "soulx-flashhead-lite":
                from rt1_flashhead_preparation import prepare
                try:
                    report = prepare(folder,binding,self.models,self.environment,self.wav2vec)
                    atomic_json(folder/"completed.json",report)
                except (ValueError,OSError,RuntimeError,TypeError):
                    self.cleanup(binding)
                    record.update(state="failed",avatar_sha256=None)
                    atomic_json(folder/"receipt.json",record)
                    return record
                return self.recover_completed(binding,record)
            command = [
                sys.executable, str(Path(__file__).with_name("rt1_musetalk_prepare.py")),
                "--root", str(self.root), "--reference", str(reference),
                "--destination", str(folder / "candidate"),
                "--reference-sha256", binding["reference_sha256"],
                "--revision", self.revision, "--models-sha256", self.models,
                "--environment-sha256", self.environment,
                "--persona-id", binding["persona_id"],
                "--persona-version", str(binding["persona_version"]),
                "--operation-id", binding["job_id"], "--gpu-id", str(self.gpu_id),
                "--timeout", str(self.timeout), "--execute",
                "--worker-lease-fd", str(self.lease.fileno()),
            ]
            try:
                process = subprocess.Popen(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL, start_new_session=True,
                    pass_fds=(self.lease.fileno(),),
                )
            except OSError:
                # Popen failed before returning a child. No external operation
                # was admitted; remove the private staging bytes and persist
                # the terminal failure rather than quarantining a nonexistent job.
                self.cleanup(binding)
                record.update(state="failed", avatar_sha256=None)
                atomic_json(folder / "receipt.json", record)
                return record
            self.processes[binding["job_id"]] = process
            threading.Thread(target=self.finish, args=(binding, process), daemon=True).start()
            return record

    def cleanup(self, binding):
        folder = self.path(binding)
        output = self.root / "results" / "v15" / "avatars" / ("vpr-" + binding["job_id"])
        paths = (folder / "candidate", output) if self.engine == "musetalk-v15" else (folder / "candidate",)
        for path in paths:
            if path.is_symlink() or any(parent.is_symlink() for parent in path.parents):
                raise ValueError("unexpected symlink")
            if path.exists():
                shutil.rmtree(path)
        (folder / "reference").unlink(missing_ok=True)
        for path in folder.glob(".vpr-preparation-*"):
            if path.is_symlink():
                raise ValueError("unexpected staging symlink")
            shutil.rmtree(path)

    def finish(self, binding, process):
        code = process.wait()
        with self.lock:
            folder = self.path(binding)
            record = self.receipt(binding)
            if self.processes.get(binding["job_id"]) is not process:
                return
            try:
                # A normally exited parent is insufficient if descendants
                # remain. Do not claim terminal cleanup in that case.
                try:
                    os.killpg(process.pid, 0)
                except ProcessLookupError:
                    pass
                else:
                    return
                if code == 0:
                    candidate = folder / "candidate"
                    report = json.loads((candidate / "candidate.json").read_text())
                    digest = self.candidate_digest(candidate)
                    if (report["avatar_sha256"] != digest
                            or any(report[key] != binding[key] for key in
                                   ("persona_id", "persona_version", "reference_sha256"))):
                        return
                    (folder / "reference").unlink(missing_ok=True)
                    record.update(state="created", avatar_sha256=digest)
                else:
                    self.cleanup(binding)
                    record.update(state="failed", avatar_sha256=None)
                atomic_json(folder / "receipt.json", record)
            finally:
                self.processes.pop(binding["job_id"], None)

    def cancel(self, binding):
        with self.lock:
            record = self.receipt(binding)
            if record is None or record["state"] in ("failed", "cancelled"):
                return record
            process = self.processes.get(binding["job_id"])
            if record["state"] == "pending" and process is None:
                record = self.recover_completed(binding, record)
                if record["state"] in ("pending", "failed"):
                    # No authority to signal a recycled PID after restart.
                    return record
            if process is not None:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                try:
                    process.wait(timeout=5)
                    os.killpg(process.pid, 0)
                except ProcessLookupError:
                    pass
                except subprocess.TimeoutExpired:
                    return record
                else:
                    return record
                self.processes.pop(binding["job_id"], None)
            folder = self.path(binding)
            # Fence future renderer starts before attempting exclusive cleanup.
            atomic_json(folder / "revoked", {"job_id": binding["job_id"]})
            fd = os.open(folder / ".live.lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
            with os.fdopen(fd, "r+b") as lease:
                try:
                    fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    # An existing renderer still owns the resource. No false
                    # cancellation receipt; canonical STOP must drain it.
                    return record
                self.cleanup(binding)
                record.update(state="cancelled", avatar_sha256=None)
                atomic_json(folder / "receipt.json", record)
                return record


def handler(worker, token):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def respond(self, code, value):
            data = json.dumps(value).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(data)

        def dispatch(self):
            if not hmac.compare_digest(self.headers.get("Authorization", "").encode(),
                                       ("Bearer " + token).encode()):
                return self.respond(401, {})
            match = re.fullmatch(r"/v1/preparation/([0-9a-f]{32})", self.path)
            if not match:
                return self.respond(404, {})
            try:
                self.connection.settimeout(5)
                persona = self.headers["X-VPR-Persona"].encode("latin-1").decode("utf-8")
                version = int(self.headers["X-VPR-Persona-Version"])
                reference = self.headers["X-VPR-Reference"]
                if (self.headers["X-VPR-Owner"] != worker.owner
                        or self.headers["X-VPR-Configuration"] != worker.configuration
                        or not hex_value(reference, 64) or not persona.strip()
                        or len(persona) > 256 or version < 1):
                    raise ValueError("invalid operation binding")
                binding = dict(owner_id=worker.owner, persona_id=persona,
                               persona_version=version, job_id=match[1],
                               reference_sha256=reference,
                               configuration_sha256=worker.configuration)
                if self.command == "PUT":
                    size = int(self.headers["Content-Length"])
                    if not 1 <= size <= 2 * 1024 * 1024 or self.headers.get(
                        "Content-Type") not in ("image/png", "image/jpeg"):
                        raise ValueError("invalid reference")
                    data = self.rfile.read(size)
                    if len(data) != size:
                        raise ValueError("incomplete reference")
                    result = worker.start(binding, data)
                elif self.command == "DELETE":
                    result = worker.cancel(binding)
                else:
                    result = worker.inspect(binding)
                if result is None:
                    return self.respond(404, {})
                return self.respond(200, {key: value for key, value in result.items()
                                          if key != "lease_protocol"})
            except (ValueError, KeyError, TypeError, UnicodeError):
                return self.respond(400, {})
            except (RuntimeError, OSError):
                return self.respond(503, {})

        do_PUT = do_GET = do_DELETE = dispatch
    return Handler


def main():
    os.umask(0o077)
    env = os.environ
    # Require explicit operator assertion of encrypted staging; filesystem
    # permissions alone are not encryption or evidence of hardware approval.
    if env.get("VPR_PREPARATION_ENCRYPTED_VOLUME") != "true":
        raise RuntimeError("encrypted preparation volume required")
    engine = env.get("RT1_PREPARATION_MODEL", "musetalk-v15")
    prefix = "RT1_FLASHHEAD" if engine == "soulx-flashhead-lite" else "RT1_MUSETALK"
    from rt1_flashhead_renderer import REVISION
    worker = Worker(
        env["VPR_PREPARATION_DIRECTORY"], env["VPR_PREPARATION_OWNER"],
        env["VPR_PREPARATION_CONFIGURATION_SHA256"], env[prefix+"_ROOT"],
        REVISION if engine == "soulx-flashhead-lite" else env[prefix+"_SOURCE_REVISION"],
        env[prefix+"_MODELS_SHA256"], env[prefix+"_ENVIRONMENT_SHA256"],
        engine=engine, wav2vec=env.get("RT1_FLASHHEAD_WAV2VEC_SHA256"),
    )
    token = env["VPR_PREPARATION_TOKEN"]
    if not token.strip():
        raise ValueError("missing preparation token")
    with ThreadingHTTPServer(("127.0.0.1", int(env.get("VPR_PREPARATION_PORT", "8100"))),
                             handler(worker, token)) as server:
        server.serve_forever()


if __name__ == "__main__":
    main()
