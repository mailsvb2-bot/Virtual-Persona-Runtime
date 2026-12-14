"""Launch the canonical RT1 worker backed by actual aiortc RTP senders.

Bind loopback only; expose externally solely through authenticated TLS proxy.
An unresolved ledger at startup means remote senders may still exist: fail closed
instead of forging successful STOP or allocating a replacement session.
"""
from __future__ import annotations

import os
import logging
import signal
import threading
from http.server import ThreadingHTTPServer

from rt1_aiortc_backend import AiortcSenderBackend
from rt1_media_worker_http import handler_for
from rt1_media_worker_lifecycle import MediaLifecycle


LOG = logging.getLogger("rt1.worker")


def reconcile_until_shutdown(lifecycle: MediaLifecycle, shutdown: threading.Event, interval: float = 1.0):
    """Retry only durable unresolved STOPs, never CREATE or unverified receipts.

    An unreachable sender remains *uncertain* in SQLite. The control plane
    continues to reject a new allocation while it is uncertain. A runtime
    restart still fails closed when an old sender cannot be verified stopped.
    """
    if interval <= 0:
        raise ValueError("reconcile interval must be positive")
    while not shutdown.is_set():
        try:
            lifecycle.reconcile()
        except Exception:
            LOG.exception("RT1 STOP reconciliation pending; media remains fenced")
        shutdown.wait(interval)


def drain_shutdown(lifecycle: MediaLifecycle, timeout: float = 4.0) -> bool:
    """Quiesce using the durable canonical owner, not backend-local closure."""
    confirmed = lifecycle.revoke_all_bounded(timeout)
    if not confirmed:
        LOG.error(
            "RT1 shutdown: remote audio/video STOP remains unconfirmed; "
            "durable sender quarantine retained"
        )
    return confirmed


def stop_on_resource_revocation(renderer, lifecycle, server, shutdown):
    """Use the existing shutdown/STOP path, never a second sender manager."""
    marker = getattr(renderer, "_candidate_revocation", None)
    if marker is None:
        return
    while not shutdown.is_set():
        if marker.exists():
            lifecycle.request_shutdown()
            server.shutdown()
            return
        shutdown.wait(0.1)


def configure_worker_http_threads(server: ThreadingHTTPServer) -> None:
    """Never let a blocked HTTP handler hold shutdown ahead of durable STOP.

    Admitted requests still use the canonical SQLite and STOP fences.
    A request thread cannot delay the server's control-thread close, but
    no request thread may fabricate completion of an in-flight media send.
    """
    server.daemon_threads = True
    server.block_on_close = False


def main():
    token = os.environ["RT1_WORKER_TOKEN"]
    path = os.environ["RT1_WORKER_DB"]
    from rt1_video_model_connector import renderer_from_environment
    # A configured but unavailable GPU/model is fatal during startup. Never
    # silently substitute aiortc's test-pattern renderer.
    renderer = renderer_from_environment()
    backend = AiortcSenderBackend(video_renderer=renderer)
    lifecycle = MediaLifecycle(path, backend)
    # Restart is not a remote STOP receipt. Fence all inherited sessions
    # before exposing HTTP so an idempotent PUT cannot return a stale active
    # session. The existing reconciler attempts authenticated STOP where a
    # recoverable sender exists; otherwise SQLite remains uncertain and
    # admission stays denied without trapping the worker in a restart loop.
    lifecycle.quarantine_after_restart()
    server = ThreadingHTTPServer(
        ("127.0.0.1", int(os.environ.get("RT1_WORKER_PORT", "8099"))),
        handler_for(
            lifecycle, token,
            body_timeout_seconds=float(os.environ.get("RT1_WORKER_BODY_TIMEOUT_SECONDS", "5")),
        ),
    )
    configure_worker_http_threads(server)
    shutdown = threading.Event()
    reconciler = threading.Thread(
        target=reconcile_until_shutdown,
        args=(lifecycle, shutdown),
        name="rt1-stop-reconcile",
        daemon=True,
    )
    reconciler.start()

    def request_shutdown(_signum, _frame):
        # A Python signal callback must never block on the SQLite writer lock
        # or BaseServer.shutdown. Fence admission immediately, then let a
        # separate control thread persist quarantine before ending serve_forever.
        lifecycle.request_shutdown()

        def finish_signal_shutdown():
            # The main thread owns bounded SQLite quarantine and dual-track
            # STOP in its finally block. Never consume that grace budget here.
            server.shutdown()

        threading.Thread(
            target=finish_signal_shutdown,
            name="rt1-graceful-shutdown",
            daemon=True,
        ).start()

    previous_term = signal.signal(signal.SIGTERM, request_shutdown)
    revocation = threading.Thread(
        target=stop_on_resource_revocation,
        args=(renderer, lifecycle, server, shutdown),
        name="rt1-resource-revocation",
        daemon=True,
    )
    try:
        try:
            revocation.start()
            server.serve_forever()
        finally:
            # This also covers KeyboardInterrupt and server faults. Always
            # close local senders, even if the durable ledger cannot be read.
            lifecycle.request_shutdown()
            confirmed = False
            try:
                server.server_close()
                shutdown.set()
                reconciler.join(timeout=3)
                revocation.join(timeout=1)
                confirmed = drain_shutdown(lifecycle)
            finally:
                # Even SQLite quarantine failure cannot skip local teardown.
                # Local track closure remains distinct from verified STOP.
                backend.shutdown()
            if not confirmed:
                raise RuntimeError(
                    "RT1 worker shutdown: remote STOP unconfirmed; "
                    "durable allocation remains quarantined"
                )
    finally:
        signal.signal(signal.SIGTERM, previous_term)


if __name__ == "__main__":
    main()
