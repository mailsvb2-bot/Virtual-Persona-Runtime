"""RT1 public edge is visitor-only, while the canonical loopback lab stays private.

Structural defense in depth; nginx -t and live TLS/browser tests are still
required at deployment. Never treat this as a GPU or public release certificate.
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[2]
EDGE = ROOT / "deploy/rt1-public-visitor.nginx.conf.template"
MAIN = ROOT / "crates/vpr-owner-lab/src/main.rs"
OWNER_API = ROOT / "crates/vpr-owner-lab/src/http_rt1.rs"
BROWSER = ROOT / "crates/vpr-owner-lab/ui/rt1.js"

STATIC_ROUTES = {
    "/rt1/visit",
    "/rt1.js",
    "/rt1.css",
    "/mic-worklet.js",
    "/vendor/livekit-client.umd.js",
    "/api/rt1/visitor/bootstrap",
}
VISITOR_POST = "(start|answer|ice|text|voice|interrupt|status|close|memory/(consent|erase|revoke|rotate))"
WORKER_ROUTE = f"^/api/rt1/visitor/{VISITOR_POST}$"


class Rt1VisitorPublicEdgeTests(unittest.TestCase):
    def test_only_explicit_visitor_routes_reach_loopback(self):
        config = EDGE.read_text(encoding="utf-8")
        exact = set(re.findall(r"location\s+=\s+([^\s{]+)\s*\{", config))
        regex = re.findall(r"location\s+~\s+([^\s{]+)\s*\{", config)
        self.assertEqual(exact, STATIC_ROUTES)
        self.assertEqual(regex, [WORKER_ROUTE])
        self.assertIn("location / { return 404; }", config)
        self.assertEqual(config.count("proxy_pass http://127.0.0.1:8787;"), 7)
        self.assertEqual(config.count("limit_except GET { deny all; }"), 6)
        self.assertEqual(config.count("limit_except POST { deny all; }"), 1)
        self.assertNotIn("location /api/", config)
        self.assertNotIn("location /rt1/", config)

    def test_https_origin_and_private_host_cannot_be_skipped(self):
        config = EDGE.read_text(encoding="utf-8")
        self.assertIn("listen 443 ssl;", config)
        self.assertIn("ssl_certificate __RT1_TLS_FULLCHAIN_PATH__;", config)
        self.assertIn("ssl_certificate_key __RT1_TLS_PRIVATE_KEY_PATH__;", config)
        self.assertIn('if ($host != "__RT1_VISITOR_FQDN__") { return 444; }', config)
        self.assertIn('if ($http_origin != "https://__RT1_VISITOR_FQDN__") { return 403; }', config)
        self.assertIn('proxy_set_header Host "127.0.0.1:8787";', config)
        self.assertIn('proxy_set_header Origin "http://127.0.0.1:8787";', config)
        self.assertIn('proxy_set_header X-Forwarded-Host "";', config)
        self.assertIn('proxy_set_header Forwarded "";', config)
        self.assertIn("proxy_send_timeout 95s;", config)
        self.assertIn("proxy_read_timeout 95s;", config)

    def test_proxy_preserves_canonical_delivery_cancellation(self):
        config = EDGE.read_text(encoding="utf-8")
        for directive in (
            "proxy_buffering off;", "proxy_cache off;",
            "proxy_ignore_client_abort off;", "proxy_next_upstream off;",
            "proxy_ignore_headers X-Accel-Buffering;",
        ):
            self.assertIn(directive, config)
        route = re.compile(WORKER_ROUTE)
        for action in ("consent", "erase", "revoke", "rotate"):
            self.assertIsNotNone(route.fullmatch("/api/rt1/visitor/memory/" + action))
        for action in ("connect", "remember", "list", "enroll", "summary/approve"):
            self.assertIsNone(route.fullmatch("/api/rt1/visitor/memory/" + action))
        self.assertIsNone(route.fullmatch("/api/rt1/owner/publish"))

    def test_public_bootstrap_is_not_owner_lab_bootstrap(self):
        main = MAIN.read_text(encoding="utf-8")
        browser = BROWSER.read_text(encoding="utf-8")
        self.assertIn('(&Method::Get, "/api/rt1/visitor/bootstrap") if http_rt1::enabled()', main)
        start = main.index('(&Method::Get, "/api/rt1/visitor/bootstrap")')
        end = main.index("\n        }", start)
        minimal = main[start:end]
        self.assertIn('"csrf_token": state.csrf_token', minimal)
        self.assertNotIn("bootstrap_response(state)", minimal)
        self.assertNotIn("voice_profile", minimal)
        self.assertIn(
            'fetch(visitorOnly ? "/api/rt1/visitor/bootstrap" : "/api/bootstrap"',
            browser,
        )
        self.assertIn('history.replaceState(null, "", window.location.pathname + window.location.search)', browser)
        self.assertIn('const configured = ownerSnapshot?.public_visitor_origin;', browser)
        router = OWNER_API.read_text(encoding="utf-8")
        self.assertIn('"/api/rt1/owner/status" => owner_status(request)', router)
        self.assertIn("use owner_controls::{owner_provision, owner_revoke, owner_status};", router)
        owner = OWNER_API.with_name("http_rt1_owner_controls.rs").read_text(encoding="utf-8")
        self.assertIn("pub(super) fn owner_status(", owner)
        self.assertIn("public_origin::configured()", owner)
        validator = (ROOT / "crates/vpr-owner-lab/src/http_rt1_public_origin.rs").read_text(encoding="utf-8")
        self.assertIn('VPR_RT1_PUBLIC_VISITOR_ORIGIN', validator)
        self.assertIn('pub(super) fn configured()', validator)
        self.assertIn('pub(super) fn verified(', validator)
        self.assertIn('RT1_PUBLIC_VISITOR_ORIGIN_INVALID', owner)


if __name__ == "__main__":
    unittest.main()
