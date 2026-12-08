import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PORT = 18887
BASE = f"http://127.0.0.1:{PORT}"
ORIGIN = BASE
PROVIDER_PORT = 18888


class ProviderFixture(BaseHTTPRequestHandler):
    requests = []
    streams = 0

    def log_message(self, *_args):
        pass

    def send(self, status, body):
        encoded = json.dumps(body).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)

    def do_GET(self):
        if self.path == "/agents/restart-e2e-agent":
            self.send(200, {"presenter": {"type": "clip"}})
        elif self.path == "/__state":
            self.send(200, {"requests": self.requests})
        else:
            self.send(404, {"code": "NOT_FOUND"})

    def do_POST(self):
        data = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self.requests.append({"method": "POST", "path": self.path, "body": data.decode("utf-8")})
        if self.path == "/agents/restart-e2e-agent/streams":
            self.__class__.streams += 1
            seq = self.streams
            self.send(201, {
                "id": f"stream-{seq}",
                "session_id": f"session-{seq}",
                "offer": {"type": "offer", "sdp": "v=0 restart-visitor-e2e"},
                "ice_servers": [],
            })
        elif self.path.endswith(("/sdp", "/ice")) or "/streams/stream-" in self.path:
            self.send(200, {})
        else:
            self.send(404, {"code": "NOT_FOUND"})

    def do_DELETE(self):
        self.requests.append({"method": "DELETE", "path": self.path, "body": ""})
        self.send(200, {})




def request_json(method: str, path: str, body=None, csrf: str | None = None):
    data = None if body is None else json.dumps(body).encode("utf-8")
    headers = {}
    if data is not None:
        headers["Content-Type"] = "application/json"
    if csrf is not None:
        headers["Origin"] = ORIGIN
        headers["X-VPR-CSRF"] = csrf
    request = urllib.request.Request(
        f"{BASE}{path}",
        data=data,
        headers=headers,
        method=method,
    )
    with urllib.request.urlopen(request, timeout=3) as response:
        return json.loads(response.read().decode("utf-8"))


def wait_ready(process: subprocess.Popen, timeout: float = 15.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"Owner Lab exited early with code {process.returncode}")
        try:
            return request_json("GET", "/api/bootstrap")
        except (urllib.error.URLError, TimeoutError):
            time.sleep(0.1)
    raise RuntimeError("Owner Lab did not become ready")


def durable_claim_history(store_path: Path, claim_id: str):
    persisted = json.loads(store_path.read_text(encoding="utf-8"))
    if persisted["schema_version"] != "vpr-reviewed-owner-persona-2":
        raise AssertionError(persisted["schema_version"])
    claims = persisted["snapshot"]["claims"]
    claim = next((item for item in claims if item["claim_id"] == claim_id), None)
    if claim is None:
        raise AssertionError(f"missing durable claim {claim_id!r}")
    return claim


def start_owner_lab(store_path: Path, key_path: Path | None = None) -> subprocess.Popen:
    binary = ROOT / "target" / "debug" / ("vpr-owner-lab.exe" if os.name == "nt" else "vpr-owner-lab")
    if not binary.exists():
        raise RuntimeError(f"Owner Lab binary is missing: {binary}")

    env = os.environ.copy()
    env.update(
        {
            "VPR_DID_ENDPOINT": f"http://127.0.0.1:{PROVIDER_PORT}",
            "VPR_OWNER_LAB_ALLOW_EGRESS": "true",
            "VPR_DID_API_KEY": "restart-e2e-did-secret",
            "VPR_DID_AGENT_ID": "restart-e2e-agent",
            "VPR_OWNER_LAB_PORT": str(PORT),
            "VPR_OWNER_LAB_PERSONA_STORE_PATH": str(store_path),
        }
    )
    if key_path is not None:
        env["VPR_PERSONA_ENCRYPTION_KEY_FILE"] = str(key_path)
    else:
        env.pop("VPR_PERSONA_ENCRYPTION_KEY_FILE", None)
    return subprocess.Popen(
        [str(binary)],
        cwd=ROOT,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )


def stop_owner_lab(process: subprocess.Popen) -> None:
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)


def main() -> None:
    with ThreadingHTTPServer(("127.0.0.1", PROVIDER_PORT), ProviderFixture) as provider, \
            tempfile.TemporaryDirectory(prefix="vpr-persona-restart-") as temp:
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        store_path = Path(temp) / "reviewed-persona.json"

        first = start_owner_lab(store_path)
        try:
            bootstrap = wait_ready(first)
            csrf = str(bootstrap["csrf_token"])

            # A second backend instance may not restore and mutate the same
            # canonical Persona store while the first process owns the lease.
            second_writer = start_owner_lab(store_path)
            try:
                try:
                    exit_code = second_writer.wait(timeout=5)
                except subprocess.TimeoutExpired as error:
                    raise AssertionError(
                        "concurrent Owner Lab unexpectedly acquired the same Persona store"
                    ) from error
                if exit_code == 0:
                    raise AssertionError("concurrent Owner Lab was allowed to start")
                output = (second_writer.stdout.read() if second_writer.stdout else "")
                if "already in use by another process" not in output:
                    raise AssertionError(
                        "second Owner Lab failed for a reason other than Persona store lease"
                    )
            finally:
                if second_writer.poll() is None:
                    stop_owner_lab(second_writer)

            request_json(
                "POST",
                "/api/persona/create",
                {"persona_id": "restart-e2e-owner"},
                csrf,
            )
            for answer in (
                "Owner restart E2E identity",
                "Concise and precise",
                "Verify before claiming success",
            ):
                request_json(
                    "POST",
                    "/api/persona/capture/answer",
                    {"answer": answer},
                    csrf,
                )

            request_json("POST", "/api/persona/capture/finish", {}, csrf)
            capture = request_json("GET", "/api/persona/capture")
            claim_ids = [claim["claim_id"] for claim in capture["claims"]]
            if len(claim_ids) != 3:
                raise AssertionError(f"expected 3 captured claims, got {claim_ids}")

            for claim_id in claim_ids:
                request_json(
                    "POST",
                    "/api/persona/claims/approve",
                    {"claim_id": claim_id},
                    csrf,
                )

            request_json("POST", "/api/persona/review/complete", {}, csrf)

            tracked_claim = claim_ids[0]
            request_json(
                "POST",
                "/api/persona/claims/correct",
                {
                    "claim_id": tracked_claim,
                    "statement": "First exact correction",
                    "kind": "factual",
                },
                csrf,
            )
            request_json(
                "POST",
                "/api/persona/claims/correct",
                {
                    "claim_id": tracked_claim,
                    "statement": "Second exact correction",
                    "kind": "factual",
                },
                csrf,
            )

            before = request_json("POST", "/api/persona/reviewed", {}, csrf)
            status_before = request_json("GET", "/api/status")
            if status_before["owner_context_state"] != "reviewed":
                raise AssertionError(status_before)
            if status_before["reviewed_owner_claims"] != 3:
                raise AssertionError(status_before)
            if not store_path.exists():
                raise AssertionError("reviewed Persona store was not created")

            history_before = durable_claim_history(store_path, tracked_claim)
            if history_before["history_complete"] is not True:
                raise AssertionError(history_before)
            revisions_before = history_before["revisions"]
            if [item["revision"] for item in revisions_before] != [1, 2, 3, 4]:
                raise AssertionError(revisions_before)
            if [item["statement"] for item in revisions_before] != [
                "Owner restart E2E identity",
                "Owner restart E2E identity",
                "First exact correction",
                "Second exact correction",
            ]:
                raise AssertionError(revisions_before)
        finally:
            stop_owner_lab(first)

        # This is the contract under test: the process is gone. A fresh process must recover
        # the exact reviewed current state from durable storage, without the restart bridge.
        second = start_owner_lab(store_path)
        try:
            bootstrap = wait_ready(second)
            csrf = str(bootstrap["csrf_token"])
            after = request_json("POST", "/api/persona/reviewed", {}, csrf)
            status_after = request_json("GET", "/api/status")

            if after != before:
                raise AssertionError(
                    "reviewed Persona changed across full process restart:\n"
                    f"before={before!r}\nafter={after!r}"
                )
            if status_after["owner_context_state"] != "reviewed":
                raise AssertionError(status_after)
            if status_after["reviewed_owner_claims"] != 3:
                raise AssertionError(status_after)
            if status_after["persona_version"] != status_before["persona_version"]:
                raise AssertionError((status_before, status_after))

            request_json(
                "POST",
                "/api/persona/claims/correct",
                {
                    "claim_id": tracked_claim,
                    "statement": "Third correction after restart",
                    "kind": "preference",
                },
                csrf,
            )
            status_corrected = request_json("GET", "/api/status")
            if status_corrected["persona_version"] != status_before["persona_version"] + 1:
                raise AssertionError((status_before, status_corrected))
            # End-to-end post-restart visitor preview: a separate audience
            # traverses the real backend and local avatar HTTP adapter.
            started = request_json(
                "POST", "/api/avatar/start",
                {"consent": True, "audience": "visitor"}, csrf,
            )
            if started.get("transport", {}).get("offer", {}).get("sdp") != "v=0 restart-visitor-e2e":
                raise AssertionError("visitor did not receive avatar offer")
            request_json(
                "POST", "/api/avatar/answer",
                {"kind": "answer", "sdp": "v=0 visitor-after-restart"}, csrf,
            )
            try:
                request_json("POST", "/api/persona/reviewed", {}, csrf)
            except urllib.error.HTTPError as error:
                if error.code != 403:
                    raise AssertionError(f"owner-private claims returned {error.code}") from error
            else:
                raise AssertionError("visitor obtained owner-private Persona data")

            request_json("POST", "/api/session/revoke", {}, csrf)
            calls_after_revoke = len(ProviderFixture.requests)
            try:
                request_json(
                    "POST", "/api/avatar/speak",
                    {"text": "must not go to provider after revoke"}, csrf,
                )
            except urllib.error.HTTPError as error:
                if error.code not in (403, 409):
                    raise AssertionError(f"revoked turn returned {error.code}") from error
            else:
                raise AssertionError("revoked visitor turn incorrectly succeeded")
            if len(ProviderFixture.requests) != calls_after_revoke:
                raise AssertionError("revoked visitor caused external provider egress")
            if request_json("GET", "/api/status")["persona_version"] != status_corrected["persona_version"]:
                raise AssertionError("visitor/revocation mutated canonical PersonaVersion")
        finally:
            stop_owner_lab(second)

        history_after = durable_claim_history(store_path, tracked_claim)
        if history_after["history_complete"] is not True:
            raise AssertionError(history_after)
        revisions_after = history_after["revisions"]
        if [item["revision"] for item in revisions_after] != [1, 2, 3, 4, 5]:
            raise AssertionError(revisions_after)
        if [item["statement"] for item in revisions_after] != [
            "Owner restart E2E identity",
            "Owner restart E2E identity",
            "First exact correction",
            "Second exact correction",
            "Third correction after restart",
        ]:
            raise AssertionError(revisions_after)
        if revisions_after[-1]["kind"] != "preference":
            raise AssertionError(revisions_after[-1])

        if os.name == "posix" and __import__("sys").platform.startswith("linux"):
            verify_encrypted_restart(store_path, tracked_claim, history_after)

    print("Owner Lab Persona exact-history full process restart E2E passed.")


def verify_encrypted_restart(store_path: Path, claim_id: str, original_history: dict):
    # Exercise the actual startup migration and HTTP settings on the real binary,
    # not a reimplementation of encryption or Persona storage.
    key = store_path.parent / "persona.key"
    key.write_bytes(os.urandom(32))
    key.chmod(0o600)
    prefix = b"vpr-persona-aes256gcm-v1:"
    process = start_owner_lab(store_path, key)
    try:
        csrf = str(wait_ready(process)["csrf_token"])
        status = request_json("GET", "/api/status")
        assert status["owner_context_state"] == "reviewed", status
        assert store_path.read_bytes().startswith(prefix)
        assert b"Third correction after restart" not in store_path.read_bytes()
        request_json("POST", "/api/owner/dialogue/settings",
                     {"retention_days": 7, "erase": False}, csrf)
    finally:
        stop_owner_lab(process)

    process = start_owner_lab(store_path, key)
    try:
        csrf = str(wait_ready(process)["csrf_token"])
        request_json("POST", "/api/owner/dialogue/settings",
                     {"retention_days": 0, "erase": True}, csrf)
        assert request_json("GET", "/api/status")["owner_context_state"] == "reviewed"
    finally:
        stop_owner_lab(process)

    protected = store_path.read_bytes()
    wrong_key = store_path.parent / "wrong.key"
    wrong_key.write_bytes(os.urandom(32))
    wrong_key.chmod(0o600)
    for candidate in (wrong_key, None):
        denied = start_owner_lab(store_path, candidate)
        try:
            assert denied.wait(timeout=10) != 0, "unprotected or wrong-key startup accepted"
        finally:
            if denied.poll() is None:
                stop_owner_lab(denied)
        assert store_path.read_bytes() == protected, "failed startup changed protected store"

    # The validated migration must preserve the identity and current reviewed claims.
    process = start_owner_lab(store_path, key)
    try:
        csrf = str(wait_ready(process)["csrf_token"])
        reviewed = request_json("POST", "/api/persona/reviewed", {}, csrf)
        assert original_history["claim_id"] == claim_id
        assert original_history["revisions"][-1]["statement"] in json.dumps(reviewed, ensure_ascii=False)
    finally:
        stop_owner_lab(process)


if __name__ == "__main__":
    main()
