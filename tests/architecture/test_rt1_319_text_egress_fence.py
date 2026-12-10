"""RT1 text must use the SAME canonical owner/visitor publication gate as
provider cancellation. These source assertions complement real Rust tests;
they do not prove a remote D-ID RTP STOP or a browser delivery fence.
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[2]
OWNER = ROOT / "crates/vpr-owner-lab/src"
BRIDGE = OWNER / "rt1_visitor_text_egress.rs"


class Rt1TextEgressFenceTests(unittest.TestCase):
    def test_visitor_text_uses_canonical_engine_under_revocable_admission(self):
        source = BRIDGE.read_text(encoding="utf-8")
        parent = (OWNER / "rt1_visitor_conversation.rs").read_text(encoding="utf-8")
        self.assertIn('mod text_egress;', parent)
        match = re.search(
            r"pub fn text_turn\(&self,.*?\) -> Result<LabTextResult, String> \{"
            r"(?P<body>.*?)\n    \}\n",
            source,
            re.S,
        )
        self.assertIsNotNone(match, "Visitor text entrypoint must exist")
        body = match.group("body")
        # The verified worker is the independent dual-track STOP owner.
        # Do not require the LiveKit-only backend_stop handle or reject remote
        # worker sessions; both text and voice share the exact worker gate.
        self.assertIn("if !self.supports_private_voice()", body)
        self.assertNotIn("self.remote.is_some()", body)
        self.assertNotIn("self.interrupt.backend_stop.lock().is_none()", body)
        capability = (OWNER / "rt1_visitor_voice_capability.rs").read_text(encoding="utf-8")
        self.assertIn("verified_worker_voice_egress_active", capability)
        self.assertIn("!worker.is_revoked()", capability)
        self.assertIn("self.manager.begin_provider_egress(&self.id)?", body)
        self.assertRegex(body, r"self\s*\.engine\s*\.lock\(\)\s*\.text_voice_turn_streaming\(\s*text,\s*move \|handle\|")
        self.assertIn("segment.client_command.is_some()", body)
        self.assertIn("Err(LabError::InvalidState)", body)
        self.assertIn("handle.interrupt()", body)
        self.assertIn("self.manager.authorize(&self.id)?", body)
        self.assertIn("self.interrupt.cancelled.load(Ordering::Acquire)", body)
        self.assertNotIn("compute_buffered(", body)
        self.assertNotIn("std::thread::spawn(", body)

    def test_local_rt1_http_and_browser_reuse_canonical_text_turn(self):
        http = (OWNER / "http_rt1.rs").read_text(encoding="utf-8")
        browser = (ROOT / "crates/vpr-owner-lab/ui/rt1.js").read_text(encoding="utf-8")
        html = (ROOT / "crates/vpr-owner-lab/ui/rt1.html").read_text(encoding="utf-8")
        self.assertIn('if path == "/api/rt1/visitor/text"', http)
        self.assertIn("guarded_reply(visitor_text(request, state))", http)
        match = re.search(
            r"fn visitor_text\(.*?\) -> Result<.*?\{(?P<body>.*?)\n\}",
            http, re.S,
        )
        self.assertIsNotNone(match)
        body = match.group("body")
        self.assertIn("let conversation = lookup(state, &body.session_id)?;", body)
        self.assertIn(".text_turn(&body.text)", body)
        self.assertIn("if !conversation.is_active()", body)
        self.assertIn('"RT1_VISITOR_TEXT_DENIED"', body)
        self.assertNotIn("state.engine.lock()", body)
        self.assertIn('api("/api/rt1/visitor/text", { session_id: id, text }, controller.signal)', browser)
        self.assertIn('const controller = new AbortController()', browser)
        # The client-side delivery fence is now stricter than session identity:
        # owner revoke, pagehide and interrupt invalidate a monotonic epoch.
        # An old buffered reply must not render after any of those events.
        self.assertIn("let textRequestEpoch = 0;", browser)
        self.assertIn("function invalidatePendingText()", browser)
        self.assertIn("textRequestEpoch += 1;", browser)
        self.assertIn("if (textController) textController.abort();", browser)
        self.assertIn("const epoch = ++textRequestEpoch;", browser)
        self.assertIn(
            "if (sessionId !== id || stopping || pageHidden || epoch !== textRequestEpoch) return;",
            browser,
        )
        self.assertIn("invalidatePendingText();", browser)
        self.assertIn('message("Введите вопрос до 8192 символов.", true)', browser)
        self.assertIn('id="visitor-text"', html)
        self.assertIn('id="send-text"', html)

    def test_buffered_text_and_voice_http_write_retains_final_canonical_lease(self):
        main = (OWNER / "main.rs").read_text(encoding="utf-8")
        http = (OWNER / "http_rt1.rs").read_text(encoding="utf-8")
        transport = (OWNER / "http_rt1_transport.rs").read_text(encoding="utf-8")
        conversation = (OWNER / "rt1_visitor_conversation.rs").read_text(encoding="utf-8")
        delivery = (OWNER / "rt1_visitor_browser_delivery.rs").read_text(encoding="utf-8")
        self.assertIn("guarded_reply(visitor_text(request, state))", http)
        self.assertIn("guarded_reply(visitor_voice(request, state))", http)
        self.assertIn("mod browser_delivery;", conversation)
        self.assertIn("pub fn begin_browser_delivery(&self)", delivery)
        self.assertIn("self.manager.begin_provider_egress(&self.id)?", delivery)
        self.assertIn("if !self.is_active()", delivery)
        self.assertIn("register_tcp_response_writer(writer)", delivery)
        self.assertIn('http_rt1::respond_post(request, state)', main)
        self.assertIn("conversation.begin_browser_tcp_delivery(writer)", transport)
        self.assertIn("retain_transport_delivery(", transport)
        self.assertIn("request.respond(routed.response)", transport)
        self.assertIn("valid_post_headers(&request, &state.csrf_token, state.port)", transport)
        self.assertIn('"RT1_VISITOR_DELIVERY_DENIED"', transport)
        self.assertNotIn("state.engine.lock()", http.split("fn visitor_text(", 1)[1].split("fn visitor_voice(", 1)[0])

    def test_startup_sdp_uses_same_final_browser_egress_fence(self):
        # A successful start carries a live SDP offer and ICE credentials.
        # It must not bypass the final browser delivery fence after owner pause.
        http = (OWNER / "http_rt1.rs").read_text(encoding="utf-8")
        transport = (OWNER / "http_rt1_transport.rs").read_text(encoding="utf-8")
        dispatch = http.split("pub(super) fn route_post(", 1)[1].split(
            "type Rt1HttpResult =", 1
        )[0]
        self.assertIn('if path == "/api/rt1/visitor/start"', dispatch)
        self.assertIn("guarded_reply(visitor_start(request, state))", dispatch)
        self.assertNotIn(
            '"/api/rt1/visitor/start" => visitor_start(request, state)',
            dispatch,
        )
        start = (OWNER / "http_rt1_start.rs").read_text(encoding="utf-8")
        self.assertIn("pub(super) fn visitor_start(", start)
        self.assertIn(
            "Result<(HttpResponse, Arc<Rt1VisitorConversation>), HttpResponse>",
            start,
        )
        self.assertIn("conversation.begin_browser_tcp_delivery(writer)", transport)
        self.assertIn("request.respond(routed.response)", transport)

    def test_undelivered_start_revokes_canonical_sender_and_retries_stop(self):
        # A failed write must not orphan a sender whose identity never reached
        # the visitor; the session keeps its retryable remote STOP handle.
        transport = (OWNER / "http_rt1_transport.rs").read_text(encoding="utf-8")
        conversation = (OWNER / "rt1_visitor_browser_delivery.rs").read_text(encoding="utf-8")
        cleanup = (OWNER / "http_rt1_cleanup.rs").read_text(encoding="utf-8")
        dispatch = transport.split("pub(super) fn respond_post(", 1)[1]
        self.assertIn('path == "/api/rt1/visitor/start"', dispatch)
        self.assertIn("conversation.begin_browser_tcp_delivery(writer)", dispatch)
        self.assertIn("finish_transport_delivery(transport_id, false)", dispatch)
        self.assertIn("conversation.revoke_undelivered_start()", dispatch)
        revoke = conversation.split("pub fn revoke_undelivered_start(&self)", 1)[1].split(
            "pub fn close(&self)", 1
        )[0]
        self.assertIn("self.interrupt.revoke_authority_only()", revoke)
        self.assertIn("remote.request_revoke()", revoke)
        self.assertIn("self.manager.close(&self.id)", revoke)
        self.assertNotIn("std::thread::spawn(", revoke)
        self.assertNotIn("remote.revoke_confirmed()", revoke)
        self.assertIn("remote.is_revoked()", cleanup)
        self.assertIn("remote.revoke_confirmed()", cleanup)
        self.assertIn("registry.remove(id)", cleanup)
        self.assertIn("Arc::ptr_eq(current, remote)", cleanup)
        self.assertIn("pending.chunks(MAX_CONCURRENT_REMOTE_STOPS)", cleanup)

    def test_lost_answer_and_ice_http_ack_revokes_registered_sender(self):
        http = (OWNER / "http_rt1.rs").read_text(encoding="utf-8")
        transport = (OWNER / "http_rt1_transport.rs").read_text(encoding="utf-8")
        browser = (OWNER / "rt1_visitor_browser_delivery.rs").read_text(encoding="utf-8")
        dispatch = transport.split("pub(super) fn respond_post(", 1)[1]
        routing = http.split("pub(super) fn route_post(", 1)[1].split(
            "type Rt1HttpResult =", 1
        )[0]
        for name in ("answer", "ice"):
            route = f'/api/rt1/visitor/{name}'
            self.assertIn(f'path == "{route}"', routing)
            self.assertIn(f"guarded_reply(visitor_{name}(request, state))", routing)
            self.assertIn(f'path == "{route}"', dispatch)
            handler = http.split(f"fn visitor_{name}(", 1)[1].split("\n}\n", 1)[0]
            self.assertIn("let conversation = lookup(state, &body.session_id)?", handler)
        self.assertIn("finish_transport_delivery(transport_id, false)", dispatch)
        self.assertIn("conversation.begin_browser_tcp_delivery(writer)", dispatch)
        self.assertIn("self.interrupt.revoke_authority_only()", browser)
        self.assertIn("remote.request_revoke()", browser)
        self.assertIn("self.manager.close(&self.id)", browser)
        self.assertNotIn("remote.revoke_confirmed()", dispatch)

    def test_lost_text_or_voice_ack_revokes_remote_media_sender(self):
        http = (OWNER / "http_rt1.rs").read_text(encoding="utf-8")
        transport = (OWNER / "http_rt1_transport.rs").read_text(encoding="utf-8")
        delivery = (OWNER / "rt1_visitor_browser_delivery.rs").read_text(encoding="utf-8")
        dispatch = transport.split("pub(super) fn respond_post(", 1)[1]
        routing = http.split("pub(super) fn route_post(", 1)[1].split(
            "type Rt1HttpResult =", 1
        )[0]
        for name in ("text", "voice"):
            self.assertIn(f'path == "/api/rt1/visitor/{name}"', dispatch)
            self.assertIn(f"guarded_reply(visitor_{name}(request, state))", routing)
        self.assertIn("finish_transport_delivery(transport_id, false)", dispatch)
        self.assertIn("conversation.begin_browser_tcp_delivery(writer)", dispatch)
        self.assertIn("remote.request_revoke()", delivery)
        self.assertIn("self.manager.close(&self.id)", delivery)
        self.assertNotIn("remote.revoke_confirmed()", dispatch)


    def test_rt1_public_socket_is_registered_with_cancellable_writer(self):
        proxy = (OWNER / "http_proxy.rs").read_text(encoding="utf-8")
        transport = (OWNER / "http_rt1_transport.rs").read_text(encoding="utf-8")
        self.assertIn("CancellableTcpWriter::new(stream, RESPONSE_DEADLINE)", proxy)
        self.assertIn("register_transport_writer(id.to_owned(), cancellation.clone())", proxy)
        self.assertIn("finish_transport_delivery(id, delivered)", proxy)
        self.assertIn("writer.revoke()", transport)
        self.assertIn("pending.conversation.revoke_undelivered_start()", transport)

    def test_owner_pause_and_visitor_egress_share_publication_transaction(self):
        workspace = (OWNER / "rt1_workspace_service.rs").read_text(encoding="utf-8")
        manager = (OWNER / "rt1_visitor_session_manager.rs").read_text(encoding="utf-8")
        session = (OWNER / "rt1_visitor_session.rs").read_text(encoding="utf-8")
        self.assertIn("self.change_publication_and_collect(", workspace)
        self.assertIn("let _transaction = persona_transaction::begin_workspace(self.transaction)?;", workspace)
        fence = (OWNER / "persona_transaction.rs").read_text(encoding="utf-8")
        self.assertIn("fs2::FileExt::try_lock_exclusive(&file)", fence)
        self.assertIn(".try_lock_until(deadline)", fence)
        self.assertIn("acquire_sibling_lock(path, deadline)", fence)
        self.assertIn("pub(crate) fn admit_visitor_provider_egress", workspace)
        entry = workspace.split("pub(crate) fn admit_visitor_provider_egress", 1)[1].split(
            "/// Invalidate all pre-crash", 1
        )[0]
        self.assertIn("self.admit_scoped_provider_egress(bearer_token, permit, None, register)", entry)
        controls = (OWNER / "rt1_workspace_controls.rs").read_text(encoding="utf-8")
        admission = controls.split("pub(crate) fn admit_scoped_provider_egress", 1)[1].split(
            "/// Persist an owner-selected ceiling", 1
        )[0]
        self.assertLess(admission.index("authority.authorize("),
                        admission.index("require_verified_provider_scope("))
        self.assertLess(admission.index("require_verified_provider_scope("),
                        admission.index("let lease = register()?;"))
        self.assertLess(admission.index("let lease = register()?;"),
                        admission.index("commit_current_record(&record)?;"))
        self.assertLess(admission.index("commit_current_record(&record)?;"),
                        admission.index("Ok(lease)"))
        self.assertIn("let _transaction = persona_transaction::begin_workspace(self.transaction)?;", admission)
        self.assertIn("authority.authorize(", admission)
        accounting = (OWNER / "rt1_provider_accounting.rs").read_text(encoding="utf-8")
        self.assertIn("workspace.authorize_visitor(", accounting)
        self.assertIn("service.admit_provider_for_authority(token, self, Some(scope), context, || Ok(()))", accounting)
        self.assertNotIn(".bind_context(", accounting)
        self.assertIn("register()", admission)
        self.assertNotIn(".text_turn(", admission)
        self.assertNotIn(".voice_turn(", admission)
        self.assertIn("let register = || session.egress.admit(&session.revoked);", manager)
        self.assertIn("if session.accounted_engine {", manager)
        self.assertIn("session.authority.admit_accounted_local_egress(register)", manager)
        self.assertIn("session.authority.admit_provider_egress(register)", manager)
        local = controls.split("pub(crate) fn admit_accounted_local_egress", 1)[1].split(
            "/// Persist an owner-selected ceiling", 1
        )[0]
        self.assertIn("persona_transaction::begin_workspace(self.transaction)?", local)
        self.assertLess(local.index("workspace.authorize_visitor("), local.index("register()"))
        self.assertLess(local.index("workspace.session_budget.is_none()"), local.index("register()"))
        self.assertLess(local.index("workspace.representation_rights.is_empty()"), local.index("register()"))
        self.assertRegex(session, r"self\.workspace\s*\.admit_accounted_local_egress\(")
        self.assertRegex(session, r"self\.workspace\s*\.admit_visitor_provider_egress\(")

    def test_lease_tracks_inflight_until_completion_not_remote_stop(self):
        lease = (OWNER / "rt1_visitor_egress.rs").read_text(encoding="utf-8")
        self.assertIn("impl Drop for VisitorEgressPermit", lease)
        self.assertIn("revoked.load(Ordering::Acquire)", lease)
        self.assertIn("self.state.drained.notify_all()", lease)
        self.assertIn("NOT a remote audio/video RTP STOP receipt", lease)


if __name__ == "__main__":
    unittest.main()
