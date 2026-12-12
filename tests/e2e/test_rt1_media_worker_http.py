"""HTTP boundary integration against the durable operation ledger (mock backend).

A separate deployed test must inspect real sender RTP on revoke.
"""
import base64
import json
from contextlib import contextmanager
import sqlite3
import socket
import sys
import tempfile
import threading
import time
import unittest
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from rt1_media_worker_http import handler_for
from rt1_media_worker_lifecycle import MediaLifecycle, StopReceipt
from rt1_media_worker_server import drain_shutdown


class Backend:
    def __init__(self):
        self.allocations = 0
        self.stops = 0
        self.pcm_pushes = []
        self.pcm_final_markers = []
        self.video_renderer_ready = False
        self.bound_identity = None
        self.bound_avatar_sha256 = None

    def persona_video_ready(self):
        # This HTTP fixture tests the readiness contract only; it does not
        # claim that a real renderer or human-visible avatar exists.
        return self.video_renderer_ready

    def persona_identity(self):
        return self.bound_identity

    def avatar_sha256(self):
        return self.bound_avatar_sha256

    def push_pcm(self, operation_id, session_id, generation, pcm, *, final=False):
        self.pcm_pushes.append((operation_id, session_id, generation, pcm))
        self.pcm_final_markers.append(final)

    def allocate(self, operation_id, generation):
        self.allocations += 1
        return "media-1"

    def allocate_bounded(self, operation_id, generation, timeout, cancel_requested):
        if cancel_requested.is_set():
            raise RuntimeError("CREATE cancelled")
        return self.allocate(operation_id, generation)

    def stop(self, operation_id, session_id, generation):
        self.stops += 1
        return StopReceipt(operation_id, session_id, generation, True, True)


@contextmanager
def exclusive_stop_when_idle(lifecycle, timeout=1.0):
    """Wait for the preceding HTTP handler to release its nonblocking STOP lock."""
    deadline = time.monotonic() + timeout
    while True:
        guard = lifecycle._exclusive_stop()
        try:
            guard.__enter__()
        except RuntimeError:
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.01)
            continue
        try:
            yield
        finally:
            guard.__exit__(None, None, None)
        return


class HttpLifecycleTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.backend = Backend()
        # Most HTTP tests exercise sender lifecycle with an explicitly ready
        # test renderer; the fail-closed test below turns this off.
        self.backend.video_renderer_ready = True
        self.lifecycle = MediaLifecycle(Path(self.temp.name) / "ledger.sqlite", self.backend)
        self.server = ThreadingHTTPServer(
            ("127.0.0.1", 0),
            handler_for(self.lifecycle, "test-secret", stop_timeout_seconds=1.0),
        )
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.url = f"http://127.0.0.1:{self.server.server_port}/v1/avatar/operations/operation-1"

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=2)
        self.temp.cleanup()

    def request(self, method, token="test-secret", generation=1):
        request = Request(self.url, method=method,
                          data=json.dumps({"generation": generation}).encode(),
                          headers={"Authorization": "Bearer " + token,
                                   "Content-Type": "application/json"})
        try:
            with urlopen(request, timeout=3) as response:
                return response.status, json.load(response)
        except HTTPError as error:
            return error.code, json.load(error)

    def test_authenticated_transport_create_remains_renderer_agnostic(self):
        # The worker API is a server-authenticated transport primitive. Only
        # the canonical Rust visitor client may gate Persona publication.
        self.backend.video_renderer_ready = False
        self.assertEqual(self.request("PUT", token="wrong")[0], 401)
        self.assertEqual(self.request("PUT")[0], 200)
        self.assertEqual(self.backend.allocations, 1)
        self.assertEqual(self.request("DELETE")[0], 200)
        self.assertEqual(self.backend.stops, 1)

    def test_authenticated_publication_preflight_is_read_only_and_fenced(self):
        """A live /healthz cannot authorize a broken or busy worker."""
        def probe(token):
            request = Request(
                f"http://127.0.0.1:{self.server.server_port}/v1/avatar/readiness",
                headers={"Authorization": "Bearer " + token},
            )
            try:
                with urlopen(request, timeout=3) as response:
                    return response.status, json.load(response)
            except HTTPError as error:
                return error.code, json.load(error)

        self.assertEqual(probe("wrong")[0], 401)
        # A live worker with only transport tracks cannot publish a Persona.
        self.backend.video_renderer_ready = False
        self.assertEqual(
            probe("test-secret"),
            (503, {"ready": False, "persona_video_ready": False}),
        )
        self.assertEqual(self.backend.allocations, 0)
        self.assertIsNone(self.lifecycle.status("operation-1"))
        # Only an explicit renderer-ready capability can pass the media gate.
        self.backend.video_renderer_ready = True
        self.assertEqual(
            probe("test-secret"),
            (200, {"ready": True, "persona_video_ready": True}),
        )
        # A durable active sender independently fences future publication.
        self.assertEqual(self.request("PUT")[0], 200)
        self.assertEqual(
            probe("test-secret"),
            (503, {"ready": False, "persona_video_ready": True}),
        )
        self.assertEqual(self.backend.allocations, 1)
        self.assertEqual(self.backend.stops, 0)
        self.assertEqual(self.request("DELETE")[0], 200)
        self.assertEqual(
            probe("test-secret"),
            (200, {"ready": True, "persona_video_ready": True}),
        )
        self.lifecycle.request_shutdown()
        self.assertEqual(
            probe("test-secret"),
            (503, {"ready": False, "persona_video_ready": True}),
        )

    def test_pinned_avatar_mismatch_denies_create_before_allocation(self):
        self.backend.bound_identity = ("persona-a", 3)
        self.backend.bound_avatar_sha256 = "a" * 64
        def create(digest):
            request = Request(self.url, method="PUT", data=json.dumps({
                "generation": 1, "persona_id": "persona-a",
                "persona_version": 3, "avatar_sha256": digest,
            }).encode(), headers={"Authorization": "Bearer test-secret",
                                 "Content-Type": "application/json"})
            try:
                with urlopen(request, timeout=3) as response:
                    return response.status
            except HTTPError as error:
                return error.code
        self.assertEqual(create("b" * 64), 400)
        self.assertEqual(self.backend.allocations, 0)
        self.assertEqual(create("a" * 64), 200)
        self.assertEqual(self.backend.allocations, 1)
        self.assertEqual(self.request("DELETE")[0], 200)

    def test_authenticated_unresolved_operation_listing_uses_durable_ledger(self):
        def list_operations(token):
            request = Request(
                f"http://127.0.0.1:{self.server.server_port}/v1/avatar/operations",
                headers={"Authorization": "Bearer " + token},
            )
            try:
                with urlopen(request, timeout=3) as response:
                    return response.status, json.load(response)
            except HTTPError as error:
                return error.code, json.load(error)

        self.assertEqual(
            list_operations("wrong"),
            (401, {"error": "unauthorized"}),
        )
        self.assertEqual(
            list_operations("test-secret"),
            (200, {"operations": []}),
        )
        self.assertEqual(self.request("PUT")[0], 200)
        status, body = list_operations("test-secret")
        self.assertEqual(status, 200)
        self.assertEqual(
            body["operations"],
            [{
                "operation_id": "operation-1",
                "generation": 1,
                "phase": "active",
            }],
        )
        self.assertNotIn("session_id", body["operations"][0])
        self.assertEqual(self.request("DELETE")[0], 200)
        self.assertEqual(
            list_operations("test-secret"),
            (200, {"operations": []}),
        )

    def test_slow_drip_cannot_reset_total_body_deadline(self):
        self.server.RequestHandlerClass = handler_for(
            self.lifecycle, "test-secret", body_timeout_seconds=0.25
        )
        with socket.create_connection(("127.0.0.1", self.server.server_port), timeout=2) as conn:
            conn.settimeout(2)
            headers = (
                "PUT /v1/avatar/operations/operation-1 HTTP/1.1\r\n"
                "Host: localhost\r\n"
                "Authorization: Bearer test-secret\r\n"
                "Content-Type: application/json\r\n"
                "Content-Length: 40\r\n"
                "Connection: keep-alive\r\n\r\n"
            ).encode("ascii")
            conn.sendall(headers)
            start = time.monotonic()
            for _ in range(7):
                try:
                    conn.sendall(b" ")
                except OSError:
                    break
                time.sleep(0.07)
            reply = b""
            while b"\r\n\r\n" not in reply:
                part = conn.recv(4096)
                if not part:
                    break
                reply += part
            self.assertIn(b" 400 ", reply.split(b"\r\n", 1)[0])
            self.assertLess(time.monotonic() - start, 0.9)
        self.assertEqual(self.backend.allocations, 0)
        self.assertIsNone(self.lifecycle.status("operation-1"))

    def test_ambiguous_duplicate_content_length_never_enters_create(self):
        with socket.create_connection(("127.0.0.1", self.server.server_port), timeout=2) as conn:
            conn.settimeout(2)
            conn.sendall((
                "PUT /v1/avatar/operations/operation-1 HTTP/1.1\r\n"
                "Host: localhost\r\n"
                "Authorization: Bearer test-secret\r\n"
                "Content-Length: 16\r\n"
                "Content-Length: 16\r\n\r\n"
                '{"generation":1}'
            ).encode("ascii"))
            self.assertIn(b" 400 ", conn.recv(4096).split(b"\r\n", 1)[0])
        self.assertEqual(self.backend.allocations, 0)

    def test_invalid_http11_framing_closes_socket_before_pipelined_create(self):
        # A deliberately HTTP/1.1 worker verifies the safety property even if
        # the adapter's default HTTP protocol is upgraded in the future.
        base_handler = handler_for(self.lifecycle, "test-secret")

        class KeepAliveHandler(base_handler):
            protocol_version = "HTTP/1.1"

        self.server.RequestHandlerClass = KeepAliveHandler
        bad_headers = (
            "Content-Length: 16\r\nContent-Length: 16\r\n",
            "Transfer-Encoding: chunked\r\nContent-Length: 16\r\n",
            "Content-Length: invalid\r\n",
            "Content-Length: 999999\r\n",
        )
        for headers in bad_headers:
            with self.subTest(headers=headers):
                with socket.create_connection(
                    ("127.0.0.1", self.server.server_port), timeout=2
                ) as conn:
                    conn.settimeout(2)
                    # Even valid-looking, authenticated pipelined commands
                    # MUST NOT run after a malformed body-framing rejection.
                    request = (
                        "PUT /v1/avatar/operations/operation-1 HTTP/1.1\r\n"
                        "Host: localhost\r\n"
                        "Authorization: Bearer test-secret\r\n"
                        + headers
                        + "Connection: keep-alive\r\n\r\n"
                        + '{"generation":1}'
                        + "PUT /v1/avatar/operations/operation-1 HTTP/1.1\r\n"
                        + "Host: localhost\r\n"
                        + "Authorization: Bearer test-secret\r\n"
                        + "Content-Length: 16\r\n\r\n"
                        + '{"generation":1}'
                    )
                    conn.sendall(request.encode("ascii"))
                    response = bytearray()
                    while True:
                        chunk = conn.recv(4096)
                        if not chunk:
                            break
                        response.extend(chunk)
                        self.assertLess(len(response), 65536)
                    self.assertIn(b" 400 ", response.split(b"\r\n", 1)[0])
                    # A buggy keep-alive handler emits a second HTTP 501
                    # while trying to parse unread body bytes as a request.
                    # Rejecting the first request is not sufficient: the
                    # connection MUST close without another HTTP response.
                    self.assertEqual(response.count(b"HTTP/1.1 "), 1)
                self.assertEqual(self.backend.allocations, 0)
                self.assertIsNone(self.lifecycle.status("operation-1"))

    def test_stalled_partial_http_body_fails_closed_for_all_mutations(self):
        self.server.RequestHandlerClass = handler_for(
            self.lifecycle, "test-secret", body_timeout_seconds=0.20
        )

        def partial(method, path):
            with socket.create_connection(("127.0.0.1", self.server.server_port), timeout=2) as conn:
                conn.settimeout(2)
                headers = (
                    f"{method} {path} HTTP/1.1\r\n"
                    "Host: 127.0.0.1\r\n"
                    "Authorization: Bearer test-secret\r\n"
                    "Content-Type: application/json\r\n"
                    "Content-Length: 80\r\n"
                    "Connection: keep-alive\r\n\r\n"
                ).encode("ascii")
                start = time.monotonic()
                conn.sendall(headers + b"{")
                answer = b""
                while b"\r\n\r\n" not in answer:
                    chunk = conn.recv(4096)
                    if not chunk:
                        break
                    answer += chunk
                self.assertIn(b" 400 ", answer.split(b"\r\n", 1)[0])
                self.assertLess(time.monotonic() - start, 1.5)
                while conn.recv(4096):
                    pass  # Incomplete body closes this connection.

        path = "/v1/avatar/operations/operation-1"
        partial("PUT", path)
        self.assertEqual(self.backend.allocations, 0)
        self.assertEqual(self.request("PUT")[0], 200)
        partial("DELETE", path)
        partial("POST", path + "/pcm")
        partial("POST", path + "/answer")
        self.assertEqual(self.backend.stops, 0)
        self.assertEqual(self.backend.pcm_pushes, [])
        self.assertEqual(self.lifecycle.status("operation-1")[1], "active")
        self.assertEqual(self.request("DELETE")[0], 200)

    def test_worker_shutdown_fences_new_http_create_and_returns_durable_stop(self):
        self.assertEqual(self.request("PUT")[0], 200)
        self.lifecycle.request_shutdown()
        self.assertEqual(self.request("PUT")[0], 409)
        self.assertTrue(drain_shutdown(self.lifecycle, timeout=2))
        status, row = self.request("GET")
        self.assertEqual(status, 200)
        self.assertEqual(row["phase"], "stopped")
        self.assertIs(row["stop_confirmed"], True)
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(self.request("PUT")[0], 409)
        stopped_status, verified = self.request("DELETE")
        self.assertEqual(stopped_status, 200)
        self.assertIs(verified["audio_stopped"], True)
        self.assertIs(verified["video_stopped"], True)
        self.assertEqual(self.backend.stops, 1)

    def test_worker_shutdown_failed_dual_stop_quarantines_http_identity(self):
        self.assertEqual(self.request("PUT")[0], 200)

        def broken_stop(operation_id, session_id, generation):
            raise ConnectionError("sender unreachable; STOP unconfirmed")

        self.backend.stop = broken_stop
        self.assertFalse(drain_shutdown(self.lifecycle, timeout=0.25))
        status, row = self.request("GET")
        self.assertEqual(status, 200)
        self.assertEqual(row["phase"], "uncertain")
        self.assertIs(row["stop_confirmed"], False)
        self.assertEqual(self.request("PUT")[0], 409)
        # No browser or API route can infer remote STOP from shutdown intent.

    def test_authentication_idempotent_create_and_confirmed_remote_stop(self):
        self.assertEqual(self.request("PUT", token="wrong")[0], 401)
        self.assertEqual(self.backend.allocations, 0)
        self.assertEqual(self.request("PUT")[0], 200)
        self.assertEqual(self.request("PUT")[0], 200)
        self.assertEqual(self.backend.allocations, 1)
        status, stopped = self.request("DELETE")
        self.assertEqual(status, 200)
        self.assertIs(stopped["audio_stopped"], True)
        self.assertIs(stopped["video_stopped"], True)
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(self.request("PUT")[0], 409)

    def test_create_ack_and_remote_stop_share_publication_fence(self):
        # Pause the real HTTP 200 delivery after provider allocation. DELETE
        # must not confirm remote STOP until that final ID delivery finishes.
        entered_write = threading.Event()
        release_write = threading.Event()
        entered_cancel = threading.Event()
        original_send = self.server.RequestHandlerClass._send_fenced
        original_cancel = self.lifecycle.cancel
        responses = []
        deletes = []

        def paused_ack(handler, status, body):
            if status == 200 and body.get("session_id") == "media-1":
                entered_write.set()
                if not release_write.wait(3):
                    raise RuntimeError("CREATE ack never released")
            return original_send(handler, status, body)

        def observed_cancel(*args, **kwargs):
            entered_cancel.set()
            return original_cancel(*args, **kwargs)

        self.server.RequestHandlerClass._send_fenced = paused_ack
        self.lifecycle.cancel = observed_cancel
        creator = threading.Thread(target=lambda: responses.append(self.request("PUT")))
        revoker = threading.Thread(target=lambda: deletes.append(self.request("DELETE")))
        creator.start()
        try:
            self.assertTrue(entered_write.wait(2))
            revoker.start()
            self.assertTrue(entered_cancel.wait(2))
            time.sleep(0.08)
            self.assertFalse(deletes, "remote STOP passed the in-flight CREATE ack")
            self.assertEqual(self.backend.stops, 0)
        finally:
            release_write.set()
            creator.join(timeout=3)
            if revoker.ident is not None:
                revoker.join(timeout=3)
        self.assertFalse(creator.is_alive())
        self.assertFalse(revoker.is_alive())
        self.assertEqual(responses[0][0], 200)
        self.assertEqual(deletes[0][0], 200)
        self.assertIs(deletes[0][1]["audio_stopped"], True)
        self.assertIs(deletes[0][1]["video_stopped"], True)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))
        self.assertEqual(self.backend.stops, 1)

    def test_sqlite_write_lock_after_create_ack_failure_eventually_stops_sender(self):
        # A second SQLite connection can take the write lock AFTER the real
        # CREATE commit but BEFORE its final acknowledgement transaction.
        # Retrying CANCEL under the same lock also fails; the periodic
        # reconciler must not ignore the still-'active' durable row.
        blocker = sqlite3.connect(
            str(Path(self.temp.name) / "ledger.sqlite"),
            isolation_level=None,
            timeout=0.1,
            check_same_thread=False,
        )
        self.lifecycle._db.execute("PRAGMA busy_timeout=100")
        original_create = self.lifecycle.create_bounded

        def block_publication_after_allocation(operation_id, generation, timeout):
            session_id = original_create(operation_id, generation, timeout)
            blocker.execute("BEGIN IMMEDIATE")
            return session_id

        self.lifecycle.create_bounded = block_publication_after_allocation
        try:
            response, payload = self.request("PUT")
            self.assertEqual(response, 503)
            self.assertIs(payload["stop_confirmed"], False)
            self.assertNotIn("session_id", payload)
            self.assertEqual(self.backend.allocations, 1)
            self.assertEqual(self.backend.stops, 0)
            self.assertEqual(self.lifecycle.status("operation-1"), (1, "active", "media-1"))
            self.assertTrue(self.lifecycle._closing.is_set())
        finally:
            if blocker.in_transaction:
                blocker.execute("ROLLBACK")
            blocker.close()
        self.lifecycle.reconcile()
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(
            self.lifecycle.status_with_stop_confirmation("operation-1"),
            (1, "stopped", "media-1", True),
        )
        self.assertEqual(self.request("PUT")[0], 409)

    def test_create_ack_failure_unverified_stopped_row_fences_new_allocation(self):
        """Legacy 'stopped' without dual RTP receipts is NOT compensation."""
        from http.client import RemoteDisconnected
        from urllib.error import URLError

        original_send = self.server.RequestHandlerClass._send_fenced
        def fail_create_ack(handler, status, body):
            if status == 200 and body.get("session_id") == "media-1":
                raise BrokenPipeError("CREATE session-id delivery lost")
            return original_send(handler, status, body)

        def failed_cancel_after_unverified_write(operation_id, generation, timeout):
            # Emulate legacy/incomplete durable STOP migration: the phase says
            # stopped, but neither sender was independently confirmed stopped.
            self.lifecycle._db.execute(
                "UPDATE media_operations SET phase='stopped', stop_verified=0 "
                "WHERE id=? AND generation=?",
                (operation_id, generation),
            )
            raise sqlite3.OperationalError("CANCEL confirmation lost")

        self.server.RequestHandlerClass._send_fenced = fail_create_ack
        self.lifecycle.cancel_bounded = failed_cancel_after_unverified_write
        with self.assertRaises((RemoteDisconnected, URLError)):
            self.request("PUT")

        self.assertEqual(self.backend.allocations, 1)
        self.assertEqual(self.backend.stops, 0)
        self.assertEqual(
            self.lifecycle.status_with_stop_confirmation("operation-1"),
            (1, "stopped", "media-1", False),
        )
        self.assertTrue(self.lifecycle._closing.is_set())
        self.url = self.url.replace("operation-1", "operation-2")
        self.assertNotEqual(self.request("PUT")[0], 200)
        self.lifecycle.reconcile()
        self.assertEqual(
            self.lifecycle.status_with_stop_confirmation("operation-1"),
            (1, "stopped", "media-1", True),
        )
        self.assertEqual(self.backend.stops, 1)

    def test_create_ack_failed_cancel_with_real_stop_receipt_keeps_worker_available(self):
        """Only a durable dual-track STOP receipt permits another operation."""
        from http.client import RemoteDisconnected
        from urllib.error import URLError

        original_send = self.server.RequestHandlerClass._send_fenced
        original_cancel = self.lifecycle.cancel_bounded

        def fail_create_ack(handler, status, body):
            if status == 200 and body.get("session_id") == "media-1":
                raise BrokenPipeError("lost CREATE delivery after allocation")
            return original_send(handler, status, body)

        def stop_then_report_failed_ack(operation_id, generation, timeout):
            receipt = original_cancel(operation_id, generation, timeout)
            self.assertTrue(receipt.audio_stopped)
            self.assertTrue(receipt.video_stopped)
            raise TimeoutError("provider-side cancellation ACK was lost")

        self.server.RequestHandlerClass._send_fenced = fail_create_ack
        self.lifecycle.cancel_bounded = stop_then_report_failed_ack
        with self.assertRaises((RemoteDisconnected, URLError)):
            self.request("PUT")
        self.assertEqual(
            self.lifecycle.status_with_stop_confirmation("operation-1"),
            (1, "stopped", "media-1", True),
        )
        self.assertFalse(self.lifecycle._closing.is_set())
        self.server.RequestHandlerClass._send_fenced = original_send
        self.lifecycle.cancel_bounded = original_cancel
        self.url = self.url.replace("operation-1", "operation-2")
        self.assertEqual(self.request("PUT")[0], 200)

    def test_lost_create_http_ack_compensates_dual_track_sender(self):
        # The client lost the newly created sender ID after successful CREATE.
        # This is not the backend allocate() timeout case: HTTP delivery alone
        # failed, so the canonical durable STOP path must still revoke media.
        from http.client import RemoteDisconnected
        from urllib.error import URLError

        original_write = self.server.RequestHandlerClass._send

        def disconnected_client(handler, status, body):
            if status == 200 and body.get("session_id") == "media-1":
                raise BrokenPipeError("client disconnected during CREATE ack")
            return original_write(handler, status, body)

        self.server.RequestHandlerClass._send = disconnected_client
        with self.assertRaises((RemoteDisconnected, URLError)):
            self.request("PUT")
        self.assertEqual(self.backend.allocations, 1)
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))
        self.assertEqual(
            self.lifecycle.status_with_stop_confirmation("operation-1"),
            (1, "stopped", "media-1", True),
        )
        self.assertEqual(self.request("PUT")[0], 409)

    def test_lost_create_http_ack_with_failed_stop_quarantines_sender(self):
        from http.client import RemoteDisconnected
        from urllib.error import URLError

        original_write = self.server.RequestHandlerClass._send
        original_stop = self.backend.stop

        def disconnected_client(handler, status, body):
            if status == 200 and body.get("session_id") == "media-1":
                raise BrokenPipeError("client disconnected during CREATE ack")
            return original_write(handler, status, body)

        def unconfirmed_stop(operation_id, session_id, generation):
            self.backend.stops += 1
            raise TimeoutError("remote dual-track STOP not confirmed")

        self.backend.stop = unconfirmed_stop
        self.server.RequestHandlerClass._send = disconnected_client
        with self.assertRaises((RemoteDisconnected, URLError)):
            self.request("PUT")
        self.assertEqual(self.backend.allocations, 1)
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "uncertain", "media-1"))
        self.assertEqual(
            self.lifecycle.status_with_stop_confirmation("operation-1"),
            (1, "uncertain", "media-1", False),
        )
        self.assertEqual(self.request("PUT")[0], 409)
        stop_status, stop_body = self.request("DELETE")
        self.assertEqual(stop_status, 503)
        self.assertIs(stop_body["stop_confirmed"], False)
        self.backend.stop = original_stop
        self.lifecycle.reconcile()
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))
        # Initial lost-ACK compensation and the explicit DELETE both failed;
        # canonical reconciliation is the third verified STOP attempt.
        self.assertEqual(self.backend.stops, 3)
        self.assertFalse(self.lifecycle._closing.is_set())
        # Durable CANCEL was committed despite the STOP error. No permanent
        # worker-wide shutdown: unrelated operations remain usable once
        # confirmed STOP of the first sender permits admission.
        self.server.RequestHandlerClass._send = original_write
        self.url = self.url.replace("operation-1", "operation-2")
        self.assertEqual(self.request("PUT")[0], 200)
        self.assertEqual(self.backend.allocations, 2)
        self.assertEqual(self.request("DELETE")[0], 200)

    def test_gpu_binding_rejects_stale_or_cross_persona_create(self):
        self.backend.bound_identity = ("approved-persona", 7)
        ready = Request(
            "http://127.0.0.1:" + str(self.server.server_port)
            + "/v1/avatar/readiness",
            headers={"Authorization": "Bearer test-secret"},
        )
        with urlopen(ready, timeout=3) as response:
            state = json.load(response)
        self.assertEqual(state["persona_id"], "approved-persona")
        self.assertEqual(state["persona_version"], 7)

        def put(body):
            req = Request(
                self.url, data=json.dumps(body).encode(),
                method="PUT",
                headers={"Authorization": "Bearer test-secret",
                         "Content-Type": "application/json"},
            )
            try:
                with urlopen(req, timeout=3) as response:
                    return response.status, json.load(response)
            except HTTPError as error:
                return error.code, json.load(error)

        for payload in (
            {"generation": 1},
            {"generation": 1, "persona_id": "another-owner", "persona_version": 7},
            {"generation": 1, "persona_id": "approved-persona", "persona_version": 6},
            {"generation": 1, "persona_id": "approved-persona", "persona_version": True},
        ):
            with self.subTest(payload=payload):
                self.assertEqual(put(payload)[0], 400)
                self.assertEqual(self.backend.allocations, 0)
                self.assertIsNone(self.lifecycle.status("operation-1"))
        good = {"generation": 1, "persona_id": "approved-persona",
                "persona_version": 7}
        self.assertEqual(put(good)[0], 200)
        self.assertEqual(self.backend.allocations, 1)
        self.assertEqual(self.request("DELETE")[0], 200)

    def test_authenticated_final_pcm_marker_reaches_existing_worker_sender(self):
        pcm = bytes([1, 0]) * 320
        self.assertEqual(self.request("PUT")[0], 200)
        url = self.url + "/pcm"
        body = {
            "pcm_base64": base64.b64encode(pcm).decode("ascii"),
            "sample_rate_hz": 16000,
            "channels": 1,
            "final": True,
        }
        req = Request(
            url, data=json.dumps(body).encode(), method="POST",
            headers={"Authorization": "Bearer test-secret",
                     "Content-Type": "application/json"},
        )
        with urlopen(req, timeout=3) as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(json.load(response)["accepted_bytes"], len(pcm))
        self.assertEqual(self.backend.pcm_pushes, [
            ("operation-1", "media-1", 1, pcm)
        ])
        self.assertEqual(self.backend.pcm_final_markers, [True])
        self.assertEqual(self.request("DELETE")[0], 200)

    def test_non_boolean_final_marker_is_rejected_without_media_side_effect(self):
        pcm = bytes([1, 0]) * 320
        self.assertEqual(self.request("PUT")[0], 200)
        req = Request(
            self.url + "/pcm",
            data=json.dumps({
                "pcm_base64": base64.b64encode(pcm).decode("ascii"),
                "sample_rate_hz": 16000, "channels": 1, "final": "true",
            }).encode(),
            method="POST",
            headers={"Authorization": "Bearer test-secret",
                     "Content-Type": "application/json"},
        )
        with self.assertRaises(HTTPError) as response:
            urlopen(req, timeout=3)
        self.assertEqual(response.exception.code, 400)
        self.assertEqual(self.backend.pcm_pushes, [])
        self.assertEqual(self.request("DELETE")[0], 200)

    def test_pcm_uses_existing_authenticated_session_and_stops_after_revoke(self):
        pcm = bytes([1, 0]) * 320
        body = json.dumps({
            "pcm_base64": base64.b64encode(pcm).decode("ascii"),
            "sample_rate_hz": 16000,
            "channels": 1,
        }).encode()
        url = self.url + "/pcm"

        def post_audio(data, token="test-secret"):
            req = Request(
                url, data=data, method="POST",
                headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"},
            )
            try:
                with urlopen(req, timeout=3) as response:
                    return response.status, json.load(response)
            except HTTPError as error:
                return error.code, json.load(error)

        self.assertEqual(post_audio(body, token="bad")[0], 401)
        self.assertEqual(post_audio(body)[0], 410)
        self.assertEqual(self.request("PUT")[0], 200)
        self.assertEqual(post_audio(body)[0], 200)
        self.assertEqual(
            self.backend.pcm_pushes,
            [("operation-1", "media-1", 1, pcm)],
        )
        self.assertEqual(post_audio(json.dumps({
            "pcm_base64": base64.b64encode(pcm).decode("ascii"),
            "sample_rate_hz": 48000, "channels": 1,
        }).encode())[0], 400)
        self.assertEqual(self.request("DELETE")[0], 200)
        self.assertEqual(post_audio(body)[0], 410)
        self.assertEqual(len(self.backend.pcm_pushes), 1)

    def test_pcm_lock_contention_does_not_revoke_without_provider_send(self):
        self.assertEqual(self.request("PUT")[0], 200)
        pcm = bytes([1, 0]) * 320
        body = json.dumps({
            "pcm_base64": base64.b64encode(pcm).decode("ascii"),
            "sample_rate_hz": 16000, "channels": 1,
        }).encode()
        request = Request(
            self.url + "/pcm", data=body, method="POST",
            headers={"Authorization": "Bearer test-secret"},
        )
        # The HTTP handler runs in another thread, and the physical STOP
        # lock is already owned by a concurrent operation. No push began.
        with exclusive_stop_when_idle(self.lifecycle):
            with self.assertRaises(HTTPError) as error:
                urlopen(request, timeout=3)
            self.assertEqual(error.exception.code, 409)
        self.assertEqual(self.backend.pcm_pushes, [])
        self.assertEqual(self.backend.stops, 0)
        self.assertEqual(self.lifecycle.status("operation-1")[1], "active")
        with urlopen(request, timeout=3) as response:
            self.assertEqual(response.status, 200)
        self.assertEqual(len(self.backend.pcm_pushes), 1)

    def test_revoke_commits_while_provider_pcm_is_blocked(self):
        """Never hold the durable CANCEL transaction across provider audio IO."""
        self.assertEqual(self.request("PUT")[0], 200)
        pcm = bytes([1, 0]) * 320
        body = json.dumps({
            "pcm_base64": base64.b64encode(pcm).decode("ascii"),
            "sample_rate_hz": 16000, "channels": 1,
        }).encode()
        entered, release = threading.Event(), threading.Event()
        replies = []

        def blocked_pcm(operation_id, session_id, generation, payload):
            entered.set()
            if not release.wait(3):
                raise TimeoutError("test PCM call remained blocked")
            self.backend.pcm_pushes.append((operation_id, session_id, generation, payload))

        self.backend.push_pcm = blocked_pcm

        def send_pcm():
            request = Request(
                self.url + "/pcm", data=body, method="POST",
                headers={"Authorization": "Bearer test-secret"},
            )
            try:
                with urlopen(request, timeout=4) as response:
                    replies.append((response.status, json.load(response)))
            except HTTPError as error:
                replies.append((error.code, json.load(error)))

        caller = threading.Thread(target=send_pcm)
        caller.start()
        try:
            self.assertTrue(entered.wait(2), "PCM did not enter backend")
            begin = time.monotonic()
            cancel_code, cancel_body = self.request("DELETE")
            self.assertLess(time.monotonic() - begin, 1.5,
                            "CANCEL waited behind a stalled PCM transaction")
            # STOP cannot acquire the sender lock before the in-flight PCM
            # completes. Durable cancellation must nevertheless commit.
            self.assertIn(cancel_code, (202, 409))
            self.assertIs(cancel_body["stop_confirmed"], False)
            self.assertEqual(self.lifecycle.status("operation-1")[1], "stopping")
            self.assertEqual(self.request("PUT")[0], 409)
        finally:
            release.set()
            caller.join(timeout=5)
        self.assertFalse(caller.is_alive())
        self.assertEqual(len(replies), 1)
        self.assertEqual(replies[0][0], 410,
                         "late PCM success was acknowledged after revoke")
        self.assertEqual(len(self.backend.pcm_pushes), 1)
        # An earlier STOP attempt may still own the nonblocking attempt gate.
        # Retry until a verified BOTH-track sender receipt is durable; never
        # interpret 202 or 409 as STOP success.
        deadline = time.monotonic() + 2.5
        while True:
            code, result = self.request("DELETE")
            if code == 200:
                self.assertIs(result["audio_stopped"], True)
                self.assertIs(result["video_stopped"], True)
                break
            self.assertIn(code, (202, 409))
            self.assertLess(time.monotonic(), deadline,
                            "STOP did not reconcile after blocked PCM released")
            time.sleep(0.025)
        self.assertEqual(self.lifecycle.status_with_stop_confirmation("operation-1"),
                         (1, "stopped", "media-1", True))

    def test_partially_accepted_pcm_failure_revokes_and_stops_both_senders(self):
        self.assertEqual(self.request("PUT")[0], 200)
        pcm = bytes([1, 0]) * 320
        body = json.dumps({
            "pcm_base64": base64.b64encode(pcm).decode("ascii"),
            "sample_rate_hz": 16000, "channels": 1,
        }).encode()

        def accepted_then_failed(operation_id, session_id, generation, payload):
            self.backend.pcm_pushes.append((operation_id, session_id, generation, payload))
            raise TimeoutError("provider accepted audio before ACK was lost")

        self.backend.push_pcm = accepted_then_failed
        request = Request(
            self.url + "/pcm", data=body, method="POST",
            headers={"Authorization": "Bearer test-secret"},
        )
        with self.assertRaises(HTTPError) as result:
            urlopen(request, timeout=3)
        self.assertEqual(result.exception.code, 409)
        self.assertIs(json.load(result.exception)["stop_confirmed"], False)
        self.assertEqual(len(self.backend.pcm_pushes), 1)
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(self.lifecycle.status_with_stop_confirmation("operation-1"),
                         (1, "stopped", "media-1", True))
        with self.assertRaises(HTTPError) as late:
            urlopen(request, timeout=3)
        self.assertEqual(late.exception.code, 410)
        self.assertEqual(len(self.backend.pcm_pushes), 1)

    def test_pcm_lost_backend_ack_and_sqlite_cancel_failure_fences_new_create(self):
        """An accepted PCM chunk is unsafe when durable CANCEL cannot commit."""
        self.assertEqual(self.request("PUT")[0], 200)
        pcm = bytes([1, 0]) * 320
        body = json.dumps({
            "pcm_base64": base64.b64encode(pcm).decode("ascii"),
            "sample_rate_hz": 16000, "channels": 1,
        }).encode()

        def accepted_then_failed(operation_id, session_id, generation, payload):
            self.backend.pcm_pushes.append(
                (operation_id, session_id, generation, payload)
            )
            raise TimeoutError("PCM accepted, provider acknowledgement lost")

        def sqlite_locked(*_args, **_kwargs):
            raise sqlite3.OperationalError("simulated CANCEL persistence failure")

        self.backend.push_pcm = accepted_then_failed
        self.lifecycle.cancel_bounded = sqlite_locked
        request = Request(
            self.url + "/pcm", data=body, method="POST",
            headers={"Authorization": "Bearer test-secret"},
        )
        with self.assertRaises(HTTPError) as result:
            urlopen(request, timeout=3)
        self.assertEqual(result.exception.code, 409)
        self.assertIs(json.load(result.exception)["stop_confirmed"], False)
        self.assertEqual(len(self.backend.pcm_pushes), 1)
        self.assertTrue(self.lifecycle._closing.is_set())
        self.assertEqual(self.backend.stops, 0)
        self.url = self.url.replace("operation-1", "operation-2")
        self.assertNotEqual(self.request("PUT")[0], 200)
        self.assertEqual(self.backend.allocations, 1)
        # The SAME worker reconciler can quarantine the former active row and
        # stop both RTP senders; a failed CANCEL is never a STOP receipt.
        self.lifecycle.reconcile()
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(
            self.lifecycle.status_with_stop_confirmation("operation-1"),
            (1, "stopped", "media-1", True),
        )

    def test_pcm_lost_http_ack_compensates_without_second_response(self):
        """A partial successful audio response must not be followed by a 409."""
        self.assertEqual(self.request("PUT")[0], 200)
        pcm = bytes([1, 0]) * 320
        body = json.dumps({
            "pcm_base64": base64.b64encode(pcm).decode("ascii"),
            "sample_rate_hz": 16000, "channels": 1,
        }).encode()
        original = self.server.RequestHandlerClass._send_fenced
        writes = []

        def failed_audio_ack(handler, status, payload):
            writes.append(status)
            if status == 200 and "accepted_bytes" in payload:
                raise BrokenPipeError("simulated lost PCM HTTP acknowledgement")
            return original(handler, status, payload)

        self.server.RequestHandlerClass._send_fenced = failed_audio_ack
        request = Request(
            self.url + "/pcm", data=body, method="POST",
            headers={"Authorization": "Bearer test-secret"},
        )
        from http.client import RemoteDisconnected
        from urllib.error import URLError
        with self.assertRaises((RemoteDisconnected, URLError)):
            urlopen(request, timeout=3)
        self.assertEqual(writes.count(200), 1)
        self.assertEqual(len(writes), 1, "a second reply followed lost HTTP 200")
        self.assertEqual(len(self.backend.pcm_pushes), 1)
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(
            self.lifecycle.status_with_stop_confirmation("operation-1"),
            (1, "stopped", "media-1", True),
        )

    def test_failed_pcm_stop_remains_quarantined_not_falsely_verified(self):
        self.assertEqual(self.request("PUT")[0], 200)
        pcm = bytes([1, 0]) * 320
        body = json.dumps({
            "pcm_base64": base64.b64encode(pcm).decode("ascii"),
            "sample_rate_hz": 16000, "channels": 1,
        }).encode()

        def failed_push(*args):
            raise OSError("unknown PCM send result")

        def failed_stop(*args):
            self.backend.stops += 1
            raise TimeoutError("remote sender STOP unconfirmed")

        self.backend.push_pcm = failed_push
        self.backend.stop = failed_stop
        request = Request(
            self.url + "/pcm", data=body, method="POST",
            headers={"Authorization": "Bearer test-secret"},
        )
        with self.assertRaises(HTTPError) as result:
            urlopen(request, timeout=3)
        self.assertEqual(result.exception.code, 409)
        self.assertIs(json.load(result.exception)["stop_confirmed"], False)
        current = self.lifecycle.status_with_stop_confirmation("operation-1")
        self.assertIn(current[1], ("stopping", "uncertain"))
        self.assertIs(current[3], False)
        self.assertEqual(self.request("PUT")[0], 409)
        with self.assertRaises(HTTPError) as late:
            urlopen(request, timeout=3)
        self.assertEqual(late.exception.code, 410)

    def test_authenticated_durable_status_never_invents_stop_receipt(self):
        request = Request(self.url, headers={"Authorization": "Bearer test-secret"})
        try:
            urlopen(request, timeout=3)
            self.fail("unknown operation unexpectedly resolved")
        except HTTPError as error:
            self.assertEqual(error.code, 404)
        status, created = self.request("PUT")
        self.assertEqual(status, 200)
        with urlopen(request, timeout=3) as response:
            current = json.load(response)
        self.assertEqual(current["phase"], "active")
        self.assertIs(current["stop_confirmed"], False)
        self.assertEqual(current["session_id"], created["session_id"])
        self.assertEqual(self.request("DELETE")[0], 200)
        with urlopen(request, timeout=3) as response:
            stopped = json.load(response)
        self.assertEqual(stopped["phase"], "stopped")
        self.assertIs(stopped["stop_confirmed"], True)

    def test_legacy_stopped_row_without_verified_receipt_is_not_confirmed(self):
        # A migrated/corrupted stopped phase is not proof of dual-track STOP.
        # This exercises the real authenticated HTTP status, not just SQLite.
        self.assertEqual(self.request("PUT")[0], 200)
        self.assertEqual(self.request("DELETE")[0], 200)
        previous_stops = self.backend.stops
        self.lifecycle._db.execute(
            "UPDATE media_operations SET stop_verified=0 WHERE id=?",
            ("operation-1",),
        )
        request = Request(self.url, headers={"Authorization": "Bearer test-secret"})
        with urlopen(request, timeout=3) as response:
            unverified = json.load(response)
        self.assertEqual(unverified["phase"], "stopped")
        self.assertEqual(unverified["session_id"], "media-1")
        self.assertIs(unverified["stop_confirmed"], False)
        # Merely checking status must not retry sender STOP or mutate ledger.
        self.assertEqual(self.backend.stops, previous_stops)
        self.assertEqual(self.request("DELETE")[0], 200)
        self.assertEqual(self.backend.stops, previous_stops + 1)
        with urlopen(request, timeout=3) as response:
            recovered = json.load(response)
        self.assertIs(recovered["stop_confirmed"], True)

    def test_failed_remote_video_stop_quarantines_operation_and_denies_recreate(self):
        original_stop = self.backend.stop

        def partial_stop(operation_id, session_id, generation):
            self.backend.stops += 1
            return StopReceipt(operation_id, session_id, generation, True, False)

        self.backend.stop = partial_stop
        status, created = self.request("PUT")
        self.assertEqual(status, 200)
        self.assertEqual(created["session_id"], "media-1")
        status, error = self.request("DELETE")
        self.assertEqual(status, 409)
        self.assertIs(error["stop_confirmed"], False)

        status_request = Request(
            self.url, headers={"Authorization": "Bearer test-secret"}
        )
        with urlopen(status_request, timeout=3) as response:
            state = json.load(response)
        self.assertEqual(state["phase"], "uncertain")
        self.assertIs(state["stop_confirmed"], False)
        self.assertEqual(self.request("PUT")[0], 409)
        self.assertEqual(self.backend.allocations, 1)

        self.backend.stop = original_stop
        status, confirmed = self.request("DELETE")
        self.assertEqual(status, 200)
        self.assertIs(confirmed["audio_stopped"], True)
        self.assertIs(confirmed["video_stopped"], True)

    def test_post_to_operation_resource_cannot_cancel_or_tombstone(self):
        # POST is only valid at /answer. A POST to the operation resource
        # must not silently become DELETE, before or after allocation.
        self.assertEqual(self.request("POST")[0], 405)
        self.assertEqual(self.request("PUT")[0], 200)
        self.assertEqual(self.backend.allocations, 1)
        self.assertEqual(self.request("POST")[0], 405)
        self.assertEqual(self.backend.stops, 0)
        self.assertEqual(self.lifecycle.status("operation-1")[1], "active")
        self.assertEqual(self.request("DELETE")[0], 200)
        self.assertEqual(self.backend.stops, 1)

    def test_revoke_during_slow_create_compensates_without_late_admission(self):
        allocated = threading.Event()
        release = threading.Event()
        original_allocate = self.backend.allocate

        def slow_allocate(operation_id, generation):
            allocated.set()
            if not release.wait(3):
                raise RuntimeError("test CREATE remained blocked")
            return original_allocate(operation_id, generation)

        self.backend.allocate = slow_allocate
        replies = []

        def create():
            replies.append(self.request("PUT"))

        caller = threading.Thread(target=create)
        caller.start()
        try:
            self.assertTrue(allocated.wait(3), "CREATE must reach the backend")
            status, pending = self.request("DELETE")
            self.assertEqual(status, 202, "pending CREATE is not confirmed STOP")
            self.assertIs(pending["stop_confirmed"], False)
            self.assertEqual(self.lifecycle.status("operation-1")[1], "stopping")
        finally:
            release.set()
            caller.join(timeout=4)

        self.assertFalse(caller.is_alive(), "late CREATE must finish compensation")
        self.assertEqual(len(replies), 1)
        self.assertEqual(replies[0][0], 409, "revoked CREATE must never publish a session")
        self.assertEqual(self.backend.allocations, 1)
        self.assertEqual(self.backend.stops, 1, "late allocation needs real compensating STOP")
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))
        self.assertEqual(self.request("PUT")[0], 409)

    def test_cancelled_create_failure_remains_uncertain_without_sender_receipt(self):
        entered = threading.Event()
        release = threading.Event()

        def failed_allocate(operation_id, generation):
            entered.set()
            if not release.wait(3):
                raise RuntimeError("CREATE stalled")
            raise RuntimeError("provider CREATE timed out; sender identity unknown")

        self.backend.allocate = failed_allocate
        results = []

        def request_create():
            results.append(self.request("PUT"))

        caller = threading.Thread(target=request_create)
        caller.start()
        try:
            self.assertTrue(entered.wait(3), "CREATE must reach provider")
            status, result = self.request("DELETE")
            self.assertEqual(status, 202)
            self.assertIs(result["stop_confirmed"], False)
        finally:
            release.set()
            caller.join(timeout=4)

        self.assertFalse(caller.is_alive())
        self.assertEqual(len(results), 1)
        self.assertEqual(results[0][0], 409)
        self.assertEqual(
            self.lifecycle.status("operation-1"), (1, "uncertain", None)
        )
        self.assertEqual(self.request("PUT")[0], 409)
        self.assertEqual(self.backend.stops, 0)

    def test_hung_stop_returns_202_then_late_both_sender_receipt(self):
        self.assertEqual(self.request("PUT")[0], 200)
        entered = threading.Event()
        release = threading.Event()
        original_stop = self.backend.stop

        def blocked_stop(operation_id, session_id, generation):
            entered.set()
            if not release.wait(4):
                raise TimeoutError("simulated hung STOP")
            return original_stop(operation_id, session_id, generation)

        self.backend.stop = blocked_stop
        replies = []

        def revoke():
            replies.append(self.request("DELETE"))

        caller = threading.Thread(target=revoke)
        caller.start()
        try:
            self.assertTrue(entered.wait(2), "DELETE must reach the real STOP boundary")
            caller.join(timeout=2.5)
            self.assertFalse(caller.is_alive(), "HTTP DELETE must have a bounded wait")
            self.assertEqual(replies[0][0], 202)
            self.assertIs(replies[0][1]["stop_confirmed"], False)
            self.assertEqual(self.lifecycle.status("operation-1")[1], "stopping")
            # A second DELETE cannot launch another STOP behind a hung sender.
            self.assertEqual(self.request("DELETE")[0], 202)
            self.assertEqual(self.backend.stops, 0)
            self.assertEqual(self.request("PUT")[0], 409)
        finally:
            release.set()
            caller.join(timeout=2)
        deadline = time.monotonic() + 3
        while self.lifecycle.status("operation-1")[1] != "stopped" and time.monotonic() < deadline:
            time.sleep(0.01)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))
        self.assertEqual(self.backend.stops, 1)
        status, receipt = self.request("DELETE")
        self.assertEqual(status, 200)
        self.assertIs(receipt["audio_stopped"], True)
        self.assertIs(receipt["video_stopped"], True)
        self.assertEqual(self.backend.stops, 1)

    def test_late_stop_failure_remains_uncertain_until_restart_reconcile(self):
        self.assertEqual(self.request("PUT")[0], 200)
        entered = threading.Event()
        release = threading.Event()
        original_stop = self.backend.stop

        def failed_stop(operation_id, session_id, generation):
            entered.set()
            if not release.wait(4):
                raise TimeoutError("STOP timed out")
            raise ConnectionError("STOP receipt lost")

        self.backend.stop = failed_stop
        replies = []
        caller = threading.Thread(target=lambda: replies.append(self.request("DELETE")))
        caller.start()
        try:
            self.assertTrue(entered.wait(2))
            caller.join(timeout=2.5)
            self.assertFalse(caller.is_alive())
            self.assertEqual(replies[0][0], 202)
            self.assertIs(replies[0][1]["stop_confirmed"], False)
        finally:
            release.set()
            caller.join(timeout=2)
        deadline = time.monotonic() + 3
        while self.lifecycle.status("operation-1")[1] != "uncertain" and time.monotonic() < deadline:
            time.sleep(0.01)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "uncertain", "media-1"))
        self.assertEqual(self.request("PUT")[0], 409)
        self.backend.stop = original_stop
        restarted = MediaLifecycle(Path(self.temp.name) / "ledger.sqlite", self.backend)
        restarted.quarantine_after_restart()
        restarted.reconcile()
        self.assertEqual(restarted.status("operation-1"), (1, "stopped", "media-1"))
        self.assertEqual(self.backend.stops, 1)

    def _assert_signaling_delivery_serializes_remote_stop(self, suffix, payload, marker):
        """No SDP/acceptance may reach a browser after confirmed STOP.

        Pause the *actual HTTP write* after the provider call, then revoke
        from another HTTP worker. This catches the last-check-to-send race
        which pre/post provider authorization checks alone cannot prevent.
        """
        self.assertEqual(self.request("PUT")[0], 200)
        entered_write = threading.Event()
        release_write = threading.Event()
        original_send = self.server.RequestHandlerClass._send_fenced

        def paused_send(handler, status, body):
            if status == 200 and marker in body:
                entered_write.set()
                if not release_write.wait(3):
                    raise RuntimeError("test signaling write was never released")
            return original_send(handler, status, body)

        self.server.RequestHandlerClass._send_fenced = paused_send
        responses = []
        revoke_responses = []
        entered_cancel = threading.Event()
        original_cancel = self.lifecycle.cancel

        def observed_cancel(*args, **kwargs):
            entered_cancel.set()
            return original_cancel(*args, **kwargs)

        self.lifecycle.cancel = observed_cancel

        def signaling():
            request = Request(
                self.url + suffix, method="POST" if payload else "GET",
                data=json.dumps(payload).encode() if payload else None,
                headers={"Authorization": "Bearer test-secret", "Content-Type": "application/json"},
            )
            try:
                with urlopen(request, timeout=3) as response:
                    responses.append((response.status, json.load(response)))
            except HTTPError as error:
                responses.append((error.code, json.load(error)))

        sender = threading.Thread(target=signaling)
        revoke = threading.Thread(target=lambda: revoke_responses.append(self.request("DELETE")))
        sender.start()
        try:
            self.assertTrue(entered_write.wait(2), "signaling must reach the final HTTP write")
            revoke.start()
            self.assertTrue(entered_cancel.wait(2), "DELETE must reach durable CANCEL")
            time.sleep(0.08)
            self.assertFalse(revoke_responses, "STOP overtook an in-flight SDP delivery")
            self.assertEqual(self.backend.stops, 0, "remote sender stopped before SDP delivery")
        finally:
            release_write.set()
            sender.join(timeout=3)
            if revoke.ident is not None:
                revoke.join(timeout=3)
        self.assertFalse(sender.is_alive())
        self.assertFalse(revoke.is_alive())
        self.assertEqual(responses[0][0], 200)
        self.assertEqual(revoke_responses[0][0], 200)
        self.assertIs(revoke_responses[0][1]["audio_stopped"], True)
        self.assertIs(revoke_responses[0][1]["video_stopped"], True)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))

    def test_offer_delivery_is_serialized_with_both_sender_stop(self):
        self.backend.offer = lambda operation_id, session_id, generation: {
            "type": "offer", "sdp": "v=0 verified-offer",
        }
        self._assert_signaling_delivery_serializes_remote_stop("/offer", None, "sdp")

    def test_answer_acceptance_is_serialized_with_both_sender_stop(self):
        self.backend.answer = lambda operation_id, session_id, generation, sdp: None
        self._assert_signaling_delivery_serializes_remote_stop(
            "/answer", {"type": "answer", "sdp": "v=0 browser-answer"}, "accepted",
        )

    def test_provider_offer_cannot_replace_authoritative_sender_identity(self):
        self.backend.offer = lambda operation_id, session_id, generation: {
            "type": "offer", "sdp": "v=0 valid-offer",
            "session_id": "forged-sender", "operation_id": "forged-operation",
            "audio_stopped": True, "video_stopped": True,
        }
        self.assertEqual(self.request("PUT")[0], 200)
        request = Request(self.url + "/offer", headers={"Authorization": "Bearer test-secret"})
        with urlopen(request, timeout=3) as response:
            offer = json.load(response)
        self.assertEqual(offer["session_id"], "media-1")
        self.assertEqual(offer["operation_id"], "operation-1")
        self.assertNotIn("audio_stopped", offer)
        self.assertNotIn("video_stopped", offer)
        self.assertEqual(self.request("DELETE")[0], 200)

    def test_offer_compensation_sqlite_failure_fences_every_new_create(self):
        """SDP validation failure plus lost durable CANCEL is never safe admission."""
        self.assertEqual(self.request("PUT")[0], 200)
        self.backend.offer = lambda operation_id, session_id, generation: {
            "type": "offer", "sdp": "",  # rejected after real sender allocation
        }

        def locked_cancel(*_args, **_kwargs):
            raise sqlite3.OperationalError("simulated sqlite writer contention")

        self.lifecycle.cancel_bounded = locked_cancel
        request = Request(self.url + "/offer", headers={
            "Authorization": "Bearer test-secret",
        })
        with self.assertRaises(HTTPError) as rejected:
            urlopen(request, timeout=3)
        self.assertEqual(rejected.exception.code, 409)
        self.assertIs(json.load(rejected.exception)["stop_confirmed"], False)
        self.assertTrue(self.lifecycle._closing.is_set())
        # The old sender is still alive: reject an unrelated fresh CREATE
        # rather than silently treating the failed CANCEL as a confirmed STOP.
        self.url = self.url.replace("operation-1", "operation-2")
        self.assertNotEqual(self.request("PUT")[0], 200)
        self.assertEqual(self.backend.allocations, 1)
        self.lifecycle.reconcile()
        self.assertEqual(self.backend.stops, 1)

    def test_answer_compensation_sqlite_failure_fences_every_new_create(self):
        """Provider may have accepted the answer before signaling an error."""
        self.assertEqual(self.request("PUT")[0], 200)

        def partially_accepted_answer(*_args):
            raise RuntimeError("provider ACK lost after accepting SDP")

        def locked_cancel(*_args, **_kwargs):
            raise sqlite3.OperationalError("simulated sqlite writer contention")

        self.backend.answer = partially_accepted_answer
        self.lifecycle.cancel_bounded = locked_cancel
        request = Request(self.url + "/answer", method="POST",
                          data=json.dumps({"type": "answer", "sdp": "v=0"}).encode(),
                          headers={
                              "Authorization": "Bearer test-secret",
                              "Content-Type": "application/json",
                          })
        with self.assertRaises(HTTPError) as rejected:
            urlopen(request, timeout=3)
        self.assertEqual(rejected.exception.code, 409)
        self.assertIs(json.load(rejected.exception)["stop_confirmed"], False)
        self.assertTrue(self.lifecycle._closing.is_set())
        self.url = self.url.replace("operation-1", "operation-2")
        self.assertNotEqual(self.request("PUT")[0], 200)
        self.assertEqual(self.backend.allocations, 1)
        self.lifecycle.reconcile()
        self.assertEqual(self.backend.stops, 1)

    def test_invalid_oversized_offer_revokes_remote_sender_before_error(self):
        self.backend.offer = lambda operation_id, session_id, generation: {
            "type": "offer", "sdp": "v=0 " + "x" * 65536,
        }
        self.assertEqual(self.request("PUT")[0], 200)
        request = Request(self.url + "/offer", headers={"Authorization": "Bearer test-secret"})
        with self.assertRaises(HTTPError) as rejected:
            urlopen(request, timeout=3)
        self.assertEqual(rejected.exception.code, 409)
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))
        self.assertEqual(self.request("PUT")[0], 409)

    def test_failed_offer_socket_delivery_compensates_both_remote_senders(self):
        self.backend.offer = lambda operation_id, session_id, generation: {
            "type": "offer", "sdp": "v=0 undeliverable-offer",
        }
        self.assertEqual(self.request("PUT")[0], 200)

        def broken_write(handler, status, body):
            if status == 200 and "sdp" in body:
                raise BrokenPipeError("simulated disconnected visitor")
            return original_write(handler, status, body)

        original_write = self.server.RequestHandlerClass._send_fenced
        self.server.RequestHandlerClass._send_fenced = broken_write
        request = Request(self.url + "/offer", headers={"Authorization": "Bearer test-secret"})
        from http.client import RemoteDisconnected
        from urllib.error import URLError
        with self.assertRaises((RemoteDisconnected, URLError)):
            urlopen(request, timeout=3)
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))
        self.assertEqual(self.request("PUT")[0], 409)

    def test_failed_answer_with_hung_remote_stop_returns_bounded_and_recovers(self):
        self.assertEqual(self.request("PUT")[0], 200)
        entered_stop = threading.Event()
        release_stop = threading.Event()
        original_stop = self.backend.stop

        def failed_answer(operation_id, session_id, generation, sdp):
            raise TimeoutError("provider accepted SDP but response timed out")

        def blocked_stop(operation_id, session_id, generation):
            entered_stop.set()
            if not release_stop.wait(4):
                raise TimeoutError("test STOP never released")
            return original_stop(operation_id, session_id, generation)

        self.backend.answer = failed_answer
        self.backend.stop = blocked_stop
        request = Request(
            self.url + "/answer", method="POST",
            data=json.dumps({"type": "answer", "sdp": "v=0 stalled-answer"}).encode(),
            headers={"Authorization": "Bearer test-secret", "Content-Type": "application/json"},
        )
        started = time.monotonic()
        try:
            with self.assertRaises(HTTPError) as rejected:
                urlopen(request, timeout=3)
            self.assertEqual(rejected.exception.code, 409)
            self.assertIs(json.load(rejected.exception)["stop_confirmed"], False)
            self.assertTrue(entered_stop.wait(2))
            self.assertLess(time.monotonic() - started, 2.5)
            self.assertEqual(self.lifecycle.status("operation-1")[1], "stopping")
            self.assertEqual(self.request("PUT")[0], 409)
        finally:
            release_stop.set()
        deadline = time.monotonic() + 3
        while self.lifecycle.status("operation-1")[1] != "stopped" and time.monotonic() < deadline:
            time.sleep(0.01)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))
        self.assertEqual(self.backend.stops, 1)

    def test_failed_answer_socket_delivery_compensates_both_remote_senders(self):
        self.backend.answer = lambda operation_id, session_id, generation, sdp: None
        self.assertEqual(self.request("PUT")[0], 200)

        def broken_write(handler, status, body):
            if status == 200 and body.get("accepted"):
                raise BrokenPipeError("simulated disconnected visitor")
            return original_write(handler, status, body)

        original_write = self.server.RequestHandlerClass._send_fenced
        self.server.RequestHandlerClass._send_fenced = broken_write
        request = Request(
            self.url + "/answer", method="POST",
            data=json.dumps({"type": "answer", "sdp": "v=0 browser-answer"}).encode(),
            headers={"Authorization": "Bearer test-secret", "Content-Type": "application/json"},
        )
        from http.client import RemoteDisconnected
        from urllib.error import URLError
        with self.assertRaises((RemoteDisconnected, URLError)):
            urlopen(request, timeout=3)
        self.assertEqual(self.backend.stops, 1)
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))
        self.assertEqual(self.request("PUT")[0], 409)

    def test_offer_revoke_wins_during_slow_provider_without_late_sdp(self):
        self.assertEqual(self.request("PUT")[0], 200)
        entered = threading.Event()
        release = threading.Event()

        def slow_offer(operation_id, session_id, generation):
            entered.set()
            if not release.wait(3):
                raise TimeoutError("test offer stalled")
            return {"type": "offer", "sdp": "v=0 late-offer"}

        self.backend.offer = slow_offer
        replies = []

        def request_offer():
            request = Request(self.url + "/offer", headers={"Authorization": "Bearer test-secret"})
            try:
                with urlopen(request, timeout=3) as response:
                    replies.append((response.status, json.load(response)))
            except HTTPError as error:
                replies.append((error.code, json.load(error)))

        sender = threading.Thread(target=request_offer)
        sender.start()
        try:
            self.assertTrue(entered.wait(2))
            stopped_status, receipt = self.request("DELETE")
            self.assertEqual(stopped_status, 200)
            self.assertIs(receipt["audio_stopped"], True)
            self.assertIs(receipt["video_stopped"], True)
        finally:
            release.set()
            sender.join(timeout=3)
        self.assertFalse(sender.is_alive())
        self.assertEqual(replies[0][0], 410, "revoked offer leaked after remote STOP")
        self.assertEqual(self.lifecycle.status("operation-1"), (1, "stopped", "media-1"))

    def test_precreate_cancel_is_tombstone_not_fake_stop_receipt(self):
        status, body = self.request("DELETE")
        self.assertEqual(status, 202)
        self.assertIs(body["stop_confirmed"], False)
        self.assertEqual(self.request("PUT")[0], 409)
        self.assertEqual(self.backend.allocations, 0)


    def test_stop_lock_contention_has_a_distinct_retryable_conflict(self):
        self.assertEqual(self.request("PUT")[0], 200)
        with exclusive_stop_when_idle(self.lifecycle):
            status, body = self.request("DELETE")
        self.assertEqual(status, 409)
        self.assertEqual(body, {"error": "STOP_IN_PROGRESS", "stop_confirmed": False})

        status, receipt = self.request("DELETE")
        self.assertEqual(status, 200)
        self.assertIs(receipt["audio_stopped"], True)
        self.assertIs(receipt["video_stopped"], True)
        self.assertEqual(self.backend.stops, 1)


if __name__ == "__main__":
    unittest.main()
