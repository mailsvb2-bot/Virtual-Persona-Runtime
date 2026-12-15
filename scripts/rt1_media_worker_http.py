"""Authenticated HTTP boundary for the existing durable RT1 media coordinator.

The real worker must inject an actual SenderBackend. This adapter never
manufactures a remote media STOP receipt or starts an RTP sender itself.
"""
from __future__ import annotations

import base64
import binascii
import hmac
import json
import sqlite3
import time
from http.server import BaseHTTPRequestHandler
from urllib.parse import urlsplit

from rt1_media_worker_lifecycle import MediaLifecycle, StopReceipt


def _validated_offer_payload(operation_id: str, session_id: str, offer: dict) -> dict:
    """Do not let an adapter overwrite the authoritative sender identity.

    Serialize and bound the untrusted provider offer BEFORE taking the
    publication transaction. The transaction must cover only a short HTTP
    write, never arbitrary provider formatting or allocation work.
    """
    if (
        not isinstance(offer, dict)
        or offer.get("type") != "offer"
        or not isinstance(offer.get("sdp"), str)
        or not offer["sdp"].strip()
        or len(offer["sdp"].encode("utf-8")) > 65536
    ):
        raise ValueError("invalid provider offer")
    ice_servers = offer.get("ice_servers", [])
    if not isinstance(ice_servers, list) or len(ice_servers) > 8:
        raise ValueError("invalid provider ICE configuration")
    payload = {
        "operation_id": operation_id,
        "session_id": session_id,
        "type": "offer",
        "sdp": offer["sdp"],
        "ice_servers": ice_servers,
    }
    if len(json.dumps(payload, separators=(",", ":")).encode("utf-8")) > 131072:
        raise ValueError("provider offer too large")
    return payload


def handler_for(
    lifecycle: MediaLifecycle, token: str,
    create_timeout_seconds: float = 4.0,
    stop_timeout_seconds: float = 4.0,
    body_timeout_seconds: float = 5.0,
):
    if not token:
        raise ValueError("RT1 worker authentication token is required")
    if not 0 < create_timeout_seconds <= 60:
        raise ValueError("invalid CREATE deadline")
    if not 0 < stop_timeout_seconds <= 60:
        raise ValueError("invalid STOP deadline")
    if not 0 < body_timeout_seconds <= 60:
        raise ValueError("invalid HTTP body deadline")

    def compensate_failed_publication(operation_id: str, generation: int, session_id: str):
        """One durable STOP path for media creation, signaling or PCM side effects.

        Failure to persist CANCEL is not a verified STOP. Fence all new CREATEs
        until the same reconciler can quarantine the existing sender.
        """
        try:
            lifecycle.cancel_bounded(operation_id, generation, min(stop_timeout_seconds, 0.5))
        except Exception:
            try:
                state = lifecycle.status_with_stop_confirmation(operation_id)
            except Exception:
                state = None
            if not (
                state is not None
                and state[0] == generation
                and state[2] == session_id
                and (state[1] in ("stopping", "uncertain") or
                     (state[1] == "stopped" and state[3]))
            ):
                lifecycle.request_shutdown()

    class Handler(BaseHTTPRequestHandler):
        def _send(self, status: int, body: dict):
            raw = json.dumps(body, separators=(",", ":")).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def _send_fenced(self, status: int, body: dict):
            """Bound the socket write while the canonical STOP lock is held.

            Offer/answer delivery must linearize with remote sender STOP, not
            merely check the ledger before returning a buffered HTTP response.
            A stalled browser cannot hold the remote STOP lock indefinitely.
            """
            previous_timeout = self.connection.gettimeout()
            try:
                self.connection.settimeout(0.5)
                self._send(status, body)
            finally:
                self.connection.settimeout(previous_timeout)

        def _read_json_body(self, limit: int):
            """Bound every authenticated request body, not just its declared size.

            An authenticated peer can send a large Content-Length then stall
            forever after a prefix. Do not let that hold a worker thread or
            accidentally parse a later request as the remainder of this one.
            """
            # On invalid framing, consume no further bytes on this socket.
            # Otherwise unread body bytes could be interpreted as a second
            # authenticated request if an HTTP/1.1 client uses keep-alive.
            try:
                if len(self.headers.get_all("Content-Length", [])) != 1:
                    raise ValueError("one Content-Length required")
                if self.headers.get("Transfer-Encoding") is not None:
                    raise ValueError("chunked/ambiguous body not supported")
                try:
                    length = int(self.headers["Content-Length"])
                except (ValueError, TypeError) as error:
                    raise ValueError("invalid Content-Length") from error
                if not 1 <= length <= limit:
                    raise ValueError("invalid request length")
            except ValueError:
                self.close_connection = True
                raise
            previous_timeout = self.connection.gettimeout()
            deadline = time.monotonic() + body_timeout_seconds
            raw = bytearray()
            try:
                # A per-socket timeout alone is insufficient: a client could
                # drip one byte before each timeout indefinitely. Every chunk
                # shares one absolute wall-clock deadline.
                while len(raw) < length:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        raise TimeoutError("request body deadline exceeded")
                    self.connection.settimeout(remaining)
                    chunk = self.rfile.read1(min(16384, length - len(raw)))
                    if not chunk:
                        raise ValueError("incomplete request body")
                    raw.extend(chunk)
                return json.loads(raw)
            except (OSError, ValueError):
                # Timed-out buffered readers must never handle another
                # request on this socket, even if late bytes arrive.
                self.close_connection = True
                raise
            finally:
                self.connection.settimeout(previous_timeout)

        def _authorized(self) -> bool:
            supplied = self.headers.get("Authorization", "")
            return hmac.compare_digest(supplied.encode(), ("Bearer " + token).encode())

        def _request(self, method: str):
            if not self._authorized():
                self._send(401, {"error": "unauthorized"})
                return
            parts = urlsplit(self.path)
            if parts.query or parts.fragment:
                self._send(400, {"error": "invalid request"})
                return
            if parts.path == "/v1/avatar/operations":
                if method != "GET":
                    self._send(405, {"error": "method not allowed"})
                    return
                operations = [
                    {
                        "operation_id": operation_id,
                        "generation": generation,
                        "phase": phase,
                    }
                    for operation_id, generation, phase
                    in lifecycle.unresolved_operations()
                ]
                self._send(200, {"operations": operations})
                return
            segments = parts.path.strip("/").split("/")
            if segments[:3] != ["v1", "avatar", "operations"] or (
                len(segments) != 4 and not (len(segments) == 5 and segments[4] in ("offer", "answer", "pcm"))
            ):
                self._send(404, {"error": "not found"})
                return
            operation_id = segments[3]
            if not operation_id or len(operation_id) > 128 or not all(
                char.isascii() and (char.isalnum() or char in "-_") for char in operation_id
            ):
                self._send(400, {"error": "invalid operation id"})
                return
            if method == "GET" and len(segments) == 5 and segments[4] == "offer":
                row = lifecycle.status(operation_id)
                if row is None or row[1] != "active" or not row[2]:
                    self._send(410, {"error": "media operation not active"})
                    return
                try:
                    offer = lifecycle._backend.offer(operation_id, row[2], row[0])
                    payload = _validated_offer_payload(operation_id, row[2], offer)
                except Exception:
                    # A provider can allocate both RTP senders and then fail
                    # while constructing SDP. Never leave that known sender
                    # active after the only signaling path failed.
                    compensate_failed_publication(operation_id, row[0], row[2])
                    self._send(409, {
                        "error": "media offer unavailable", "stop_confirmed": False,
                    })
                    return
                # The final ledger check and HTTP delivery MUST share the
                # exact same OS-held lock as STOP. Otherwise DELETE can
                # confirm both RTP senders between the check and _send(200),
                # exposing a revoked SDP offer to a late browser response.
                write_started = False
                try:
                    with lifecycle._exclusive_stop():
                        with lifecycle._active_publication_transaction(operation_id, row) as active:
                            write_started = True
                            if not active:
                                self._send_fenced(410, {"error": "operation revoked"})
                            else:
                                self._send_fenced(200, payload)
                except Exception:
                    # Transaction failure, socket loss or provider STOP races
                    # can occur after allocation. Never lose the STOP target.
                    compensate_failed_publication(operation_id, row[0], row[2])
                    if write_started:
                        # The HTTP reply could already contain a partial 200.
                        self.close_connection = True
                    else:
                        try:
                            self._send(409, {
                                "error": "media offer unavailable",
                                "stop_confirmed": False,
                            })
                        except OSError:
                            self.close_connection = True
                return
            if method == "POST" and len(segments) == 5 and segments[4] == "pcm":
                # This is the existing canonical sender, not a second voice
                # transport. Accept only bounded PCM16/16kHz/mono from the
                # authenticated Owner Lab worker client.
                try:
                    payload = self._read_json_body(45000)
                    if (not isinstance(payload, dict) or
                            not {"pcm_base64", "sample_rate_hz", "channels"} <= set(payload) or
                            not set(payload) <= {"pcm_base64", "sample_rate_hz", "channels", "final", "intent"} or
                            ("intent" in payload and payload["intent"] not in (
                                "neutral", "empathetic", "joyful", "serious", "reflective", "playful"
                            )) or
                            type(payload.get("final", False)) is not bool or
                            type(payload["sample_rate_hz"]) is not int or
                            payload["sample_rate_hz"] != 16000 or
                            type(payload["channels"]) is not int or
                            payload["channels"] != 1 or
                            not isinstance(payload["pcm_base64"], str)):
                        raise ValueError("invalid PCM metadata")
                    pcm = base64.b64decode(payload["pcm_base64"], validate=True)
                    if not 640 <= len(pcm) <= 32000 or len(pcm) % 640:
                        raise ValueError("invalid PCM frame length")
                except (ValueError, TypeError, KeyError, OSError, binascii.Error, json.JSONDecodeError):
                    self._send(400, {"error": "invalid PCM audio"})
                    return
                row = lifecycle.status(operation_id)
                if row is None or row[1] != "active" or not row[2]:
                    self._send(410, {"error": "media operation not active"})
                    return
                # PCM delivery can have a remote side effect before the
                # provider reports an error. Never keep that sender active
                # following an uncertain or partially accepted audio push.
                # Preserve the canonical STOP/publication serialization.
                pcm_failed = False
                push_attempted = False
                response_started = False
                try:
                    with lifecycle._exclusive_stop():
                        # The first transaction only admits the existing exact
                        # sender. It MUST end before calling a provider which
                        # can block indefinitely. Durable CANCEL is then free
                        # to commit from another request/process.
                        with lifecycle._active_publication_transaction(operation_id, row) as active:
                            admitted = active
                        if not admitted:
                            response_started = True
                            self._send_fenced(410, {"error": "operation revoked"})
                        else:
                            try:
                                push_attempted = True
                                if "intent" in payload:
                                    lifecycle._backend.push_pcm(
                                        operation_id, row[2], row[0], pcm,
                                        final=payload.get("final", False), intent=payload["intent"]
                                    )
                                elif payload.get("final", False):
                                    lifecycle._backend.push_pcm(
                                        operation_id, row[2], row[0], pcm, final=True
                                    )
                                else:
                                    lifecycle._backend.push_pcm(
                                        operation_id, row[2], row[0], pcm
                                    )
                            except Exception:
                                # A failed ACK may follow partially queued PCM.
                                pcm_failed = True
                            else:
                                # CANCEL may have committed during push_pcm.
                                # Never acknowledge an already revoked send;
                                # hold the STOP gate across the final response.
                                with lifecycle._active_publication_transaction(operation_id, row) as still_active:
                                    response_started = True
                                    if still_active:
                                        self._send_fenced(200, {
                                            "operation_id": operation_id,
                                            "accepted_bytes": len(pcm),
                                        })
                                    else:
                                        pcm_failed = True
                                        self._send_fenced(410, {"error": "operation revoked"})
                except Exception:
                    # A failure after entering backend code is ambiguous.
                    # Keep a durable STOP target, never turn it into success.
                    if push_attempted:
                        pcm_failed = True
                    else:
                        if not response_started:
                            try:
                                self._send(409, {"error": "PCM delivery unavailable"})
                            except OSError:
                                pass
                        return
                if pcm_failed:
                    # Run compensation only AFTER releasing the SQLite
                    # publication transaction and the physical STOP lock.
                    # Unconfirmed STOP stays in the durable ledger; no retry
                    # of PCM is authorized.
                    compensate_failed_publication(operation_id, row[0], row[2])
                    if response_started:
                        # A provider push may succeed but its final HTTP 200
                        # may be partially written or lost. Never attempt a
                        # second response or let this connection be reused.
                        self.close_connection = True
                    else:
                        try:
                            self._send(409, {
                                "error": "PCM delivery unavailable",
                                "stop_confirmed": False,
                            })
                        except OSError:
                            self.close_connection = True
                return
            if method == "POST" and len(segments) == 5 and segments[4] == "answer":
                row = lifecycle.status(operation_id)
                if row is None or row[1] != "active" or not row[2]:
                    self._send(410, {"error": "media operation not active"})
                    return
                # Separate untrusted request parsing from provider execution:
                # provider-side ValueError can occur AFTER SDP took effect.
                # Treating it as a harmless bad request would leak live media.
                try:
                    payload = self._read_json_body(65536)
                    if (
                        not isinstance(payload, dict)
                        or payload.get("type") != "answer"
                        or not isinstance(payload.get("sdp"), str)
                        or not payload["sdp"].strip()
                    ):
                        raise ValueError("invalid SDP answer")
                except (ValueError, TypeError, KeyError, OSError, json.JSONDecodeError):
                    self._send(400, {"error": "invalid SDP answer"})
                    return
                write_failed = False
                response_started = False
                try:
                    # Serialize the provider's SDP side effect with the SAME
                    # OS-held gate as confirmed audio/video STOP. A provider
                    # may accept SDP *after* an earlier STOP if we only check
                    # the ledger before and after the network request.
                    with lifecycle._exclusive_stop():
                        with lifecycle._active_publication_transaction(operation_id, row) as active:
                            if not active:
                                raise RuntimeError("operation revoked before answer")
                        lifecycle._backend.answer(operation_id, row[2], row[0], payload["sdp"])
                        # The provider may have accepted SDP. The final
                        # browser receipt and durable CANCEL must linearize in
                        # one SQLite transaction while the physical STOP lock
                        # excludes sender shutdown. No post-check/send gap.
                        with lifecycle._active_publication_transaction(operation_id, row) as active:
                            if not active:
                                raise RuntimeError("operation revoked during answer")
                            response_started = True
                            try:
                                self._send_fenced(200, {
                                    "operation_id": operation_id, "accepted": True,
                                })
                            except OSError:
                                # Only an actual HTTP write error belongs here.
                                # Provider TimeoutError is also an OSError and
                                # must take the normal failure/409 STOP path.
                                write_failed = True
                    if write_failed:
                        # A partial 200 cannot be followed by another reply.
                        compensate_failed_publication(operation_id, row[0], row[2])
                        self.close_connection = True
                except Exception:
                    # SDP may have taken effect before error/SQLite failure.
                    compensate_failed_publication(operation_id, row[0], row[2])
                    if response_started:
                        self.close_connection = True
                    else:
                        try:
                            self._send(409, {
                                "error": "media answer unavailable",
                                "stop_confirmed": False,
                            })
                        except OSError:
                            self.close_connection = True
                return
            # Only DELETE may revoke an operation. In particular, POST on the
            # operation resource must never fall through to CANCEL; POST is
            # reserved for the distinct /answer signaling endpoint.
            if len(segments) != 4 or method not in ("GET", "PUT", "DELETE"):
                self._send(405, {"error": "unsupported method"})
                return
            if method == "GET":
                # Durable status is observable without reopening the session.
                # The state is *not* a STOP receipt; only a completed backend
                # confirmation can advance the operation to "stopped".
                row = lifecycle.status_with_stop_confirmation(operation_id)
                if row is None:
                    self._send(404, {"error": "unknown operation"})
                    return
                generation, phase, session_id, stop_confirmed = row
                self._send(200, {
                    "operation_id": operation_id,
                    "generation": generation,
                    "phase": phase,
                    "session_id": session_id,
                    "stop_confirmed": stop_confirmed,
                })
                return
            try:
                payload = self._read_json_body(1024)
                generation = payload["generation"]
                if type(generation) is not int or generation < 1:
                    raise ValueError("invalid generation")
                if method == "PUT":
                    duration = payload.get("maximum_session_ms")
                    if duration is not None and (
                        type(duration) is not int or not 1 <= duration <= 86_400_000
                    ):
                        raise ValueError("invalid financial session duration")
                    identity = lifecycle.persona_identity()
                    if identity is not None:
                        # The bearer token alone is insufficient to choose
                        # another owner's GPU face. Check against the same
                        # renderer binding probed at public publication.
                        if (payload.get("persona_id") != identity[0]
                                or type(payload.get("persona_version")) is not int
                                or payload["persona_version"] != identity[1]):
                            raise ValueError("Persona renderer identity mismatch")
                    if "avatar_sha256" in payload and (
                        not isinstance(payload["avatar_sha256"], str)
                        or payload["avatar_sha256"] != lifecycle.avatar_sha256()
                    ):
                        raise ValueError("Persona renderer asset mismatch")
            except (ValueError, KeyError, TypeError, OSError, json.JSONDecodeError):
                self._send(400, {"error": "invalid request"})
                return
            try:
                if method == "PUT":
                    if payload.get("maximum_session_ms") is None:
                        session_id = lifecycle.create_bounded(
                            operation_id, generation, create_timeout_seconds
                        )
                    else:
                        session_id = lifecycle.create_bounded(
                            operation_id, generation, create_timeout_seconds,
                            maximum_session_ms=payload["maximum_session_ms"],
                        )
                    try:
                        # CREATE itself can race with DELETE. Publishing its
                        # final session identity shares the same durable
                        # publication transaction and remote STOP fence as
                        # the SDP offer and answer, with a bounded socket write.
                        # Never return an active sender ID after STOP won.
                        with lifecycle._exclusive_stop():
                            with lifecycle._active_publication_transaction(
                                operation_id, (generation, "active", session_id)
                            ) as active:
                                if active:
                                    self._send_fenced(200, {
                                        "operation_id": operation_id,
                                        "session_id": session_id,
                                        **({"maximum_session_ms": payload["maximum_session_ms"]}
                                           if payload.get("maximum_session_ms") is not None else {}),
                                    })
                                else:
                                    self._send_fenced(410, {
                                        "error": "operation revoked",
                                    })
                    except Exception as error:
                        # Publication can fail AFTER real allocation even if
                        # the socket is fine: SQLite BEGIN IMMEDIATE can hit
                        # SQLITE_BUSY. Every error on this boundary MUST
                        # compensate the exact sender, not only OSError and
                        # RuntimeError. Never produce a fictional STOP receipt.
                        if isinstance(error, OSError):
                            self.close_connection = True
                        # CREATE, OFFER, ANSWER and PCM all use the SAME
                        # durable STOP coordinator. In particular a legacy
                        # 'stopped' row without independent sender receipts is
                        # NOT a safe quarantine and must fence further CREATEs.
                        compensate_failed_publication(
                            operation_id, generation, session_id
                        )
                        if isinstance(error, (sqlite3.Error, RuntimeError)):
                            try:
                                self._send(
                                    503 if isinstance(error, sqlite3.Error) else 409,
                                    {
                                        "error": "media create delivery unavailable",
                                        "stop_confirmed": False,
                                    },
                                )
                            except OSError:
                                self.close_connection = True
                        else:
                            # Unknown failures could occur after a partial
                            # write; no second HTTP response is ever safe.
                            self.close_connection = True
                    return
                else:
                    receipt = lifecycle.cancel_bounded(
                        operation_id, generation, stop_timeout_seconds
                    )
                    if receipt is None:
                        # Unknown allocation / pending CREATE is NOT confirmed STOP.
                        self._send(202, {"operation_id": operation_id, "stop_confirmed": False})
                    else:
                        self._send(200, {
                            "operation_id": receipt.operation_id,
                            "session_id": receipt.session_id,
                            "generation": receipt.generation,
                            "audio_stopped": receipt.audio_stopped,
                            "video_stopped": receipt.video_stopped,
                        })
            except RuntimeError as error:
                if str(error) == "remote STOP already in progress; shutdown not confirmed":
                    self._send(409, {"error": "STOP_IN_PROGRESS", "stop_confirmed": False})
                else:
                    self._send(409, {"error": "unresolved media allocation", "stop_confirmed": False})
            except KeyError:
                self._send(409, {"error": "unresolved media allocation", "stop_confirmed": False})
            except Exception:
                self._send(503, {"error": "worker failure", "stop_confirmed": False})

        def do_GET(self):
            # Public liveness is not proof of authenticated admission.
            # This read-only probe uses the same token as CREATE and the
            # canonical durable worker ledger; no fake STOP receipt.
            if self.path == "/v1/avatar/readiness":
                if not self._authorized():
                    self._send(401, {"error": "unauthorized"})
                    return
                try:
                    readiness = lifecycle.publication_readiness()
                except Exception:
                    readiness = {"ready": False, "persona_video_ready": False}
                self._send(200 if readiness["ready"] else 503, readiness)
                return
            # Readiness only: no media identity, operation state, or token.
            if self.path == "/healthz":
                self._send(200, {"status": "ok"})
                return
            self._request("GET")

        def do_PUT(self):
            self._request("PUT")

        def do_DELETE(self):
            self._request("DELETE")

        def do_POST(self):
            self._request("POST")

    return Handler
