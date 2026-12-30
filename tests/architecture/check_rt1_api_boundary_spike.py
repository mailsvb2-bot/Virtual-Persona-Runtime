from __future__ import annotations

import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CONTRACT = ROOT / "contracts" / "rt1-api-boundary-0.1.json"
RT1_SPEC = ROOT / "docs" / "releases" / "RT1_RELEASE_SPEC.md"
CRATES = ROOT / "crates"

contract = json.loads(CONTRACT.read_text(encoding="utf-8"))
spec = RT1_SPEC.read_text(encoding="utf-8")

if contract.get("schema") != "rt1-api-boundary-spike-0.1":
    raise SystemExit("RT1 API boundary spike schema drifted")
if contract.get("maturity") != "RESEARCH_REQUIRED":
    raise SystemExit("RT1 API boundary spike must remain RESEARCH_REQUIRED")
for flag in (
    "production",
    "rt1_http_endpoints_implemented",
    "public_api_implemented",
    "durable_mutation_api_implemented",
):
    if contract.get(flag) is not False:
        raise SystemExit(f"RT1 API boundary spike must remain non-promoting: {flag}")

expected_families = {
    "OWNER_WORKSPACE_SESSION_IDENTITY",
    "PERSONA_CREATE_READ",
    "CAPTURE_IMPORT_INITIATE_COMPLETE",
    "OWNER_CLAIM_LIST_REVIEW_CORRECT_HIDE_DELETE",
    "PREPARATION_CREATE_LIST_RETRY_CANCEL",
    "READINESS_QUERY",
    "VISITOR_PREVIEW_SESSION",
    "PUBLICATION_CREATE_READ_PAUSE_RESUME_UNPUBLISH",
    "PUBLIC_VISITOR_SESSION_BOOTSTRAP",
    "ANSWER_EVIDENCE_CARD_RETRIEVAL",
    "PRE_PUBLICATION_OR_USE_COST_ESTIMATE",
    "OWNER_VISIBLE_AUDIT_PROVENANCE",
}
if set(contract.get("operation_families", [])) != expected_families:
    raise SystemExit("RT1 API operation families drifted")

for section, required in {
    "versioning": (
        "api_contract_is_versioned",
        "breaking_change_requires_explicit_version_or_migration_path",
        "provider_specific_ids_not_required_in_normal_owner_payloads",
        "saved_publication_links_must_not_silently_change_semantics",
    ),
    "mutation_semantics": (
        "mutation_requires_stable_request_identity",
        "retry_with_same_request_identity_must_not_duplicate_business_effect",
        "mutable_aggregate_write_requires_expected_version_or_equivalent_concurrency_token",
        "stale_write_fails_closed",
        "owner_mutation_requires_current_owner_authority",
        "workspace_or_tenant_scope_checked_server_side",
        "durable_state_and_required_event_must_not_split_brain",
    ),
    "external_side_effect_semantics": (
        "idempotency_used_when_provider_supports_it",
        "external_operation_id_preserved_when_available",
        "unknown_outcome_reconciled_before_unsafe_retry",
        "local_cancel_does_not_imply_provider_cancel_or_refund",
    ),
    "pagination": (
        "list_operations_use_bounded_page_size",
        "cursor_is_opaque_to_clients",
        "ordering_is_explicit_and_stable_within_contract",
        "cursor_must_not_encode_owner_secret_or_provider_credential",
        "pagination_must_not_bypass_authorization_or_disclosure_filters",
    ),
    "read_and_projection_semantics": (
        "persona_reads_bind_canonical_persona_identity_and_version",
        "public_bootstrap_requires_exact_current_publication_binding",
        "visitor_preview_executes_with_visitor_permissions",
        "evidence_reads_respect_effective_disclosure",
        "stale_or_ambiguous_public_state_fails_closed",
    ),
    "error_contract": (
        "stable_reason_code_required_for_expected_domain_denial_or_failure",
        "unknown_internal_failure_maps_to_internal_error_without_secret_leak",
        "authorization_denial_must_not_be_returned_as_success",
        "provider_failure_must_not_be_returned_as_business_success",
        "user_actionable_ui_mapping_required_before_production",
    ),
    "security_and_input": (
        "server_side_validation_required",
        "unexpected_enum_rejected",
        "oversized_payload_bounded",
        "duplicate_or_ambiguous_fields_rejected_or_canonicalized_by_explicit_contract",
        "secrets_and_raw_private_source_payloads_not_echoed_by_default",
        "visitor_cannot_call_owner_mutation_surface",
    ),
}.items():
    values = contract.get(section, {})
    for invariant in required:
        if values.get(invariant) is not True:
            raise SystemExit(f"RT1 API invariant lost: {section}.{invariant}")

expected_fail_closed = {
    ("RETRIED_MUTATION_WITH_SAME_REQUEST_ID", "RETURN_OR_RECONCILE_SINGLE_BUSINESS_EFFECT"),
    ("MUTATION_WITH_STALE_EXPECTED_PERSONA_VERSION", "DENY_STALE_WRITE"),
    ("UNKNOWN_PROVIDER_OUTCOME_THEN_RETRY", "RECONCILE_BEFORE_NEW_SIDE_EFFECT"),
    ("VISITOR_ATTEMPTS_OWNER_MUTATION", "DENY_BEFORE_PROVIDER_EGRESS"),
    ("PAGINATION_CURSOR_FROM_DIFFERENT_AUTHORITY_SCOPE", "DENY_OR_RESTART_AUTHORIZED_LIST"),
}
actual_fail_closed = {
    (item.get("case"), item.get("decision"))
    for item in contract.get("fail_closed_examples", [])
}
if actual_fail_closed != expected_fail_closed:
    raise SystemExit("RT1 API fail-closed matrix drifted")

surface_suffixes = {".rs", ".ts", ".tsx", ".js", ".html"}
forbidden_markers = (
    "/api/rt1/",
    "Rt1ApiRouter",
    "Rt1PublicApi",
    'id="rt1-public-api"',
)
# A strictly local, explicitly opted-in RT1 transport experiment is
# permitted without promoting the release API contract. No other production
# surface may contain an RT1 API marker.
local_lab_files = {
    Path("crates/vpr-owner-lab/src/main.rs"),
    Path("crates/vpr-owner-lab/src/http_rt1.rs"),
    Path("crates/vpr-owner-lab/src/http_rt1_transport.rs"),
    # Explicitly feature-gated localhost-only memory extension. Never a public route.
    Path("crates/vpr-owner-lab/src/http_rt1_memory.rs"),
    Path("crates/vpr-owner-lab/src/http_proxy.rs"),
    Path("crates/vpr-owner-lab/ui/rt1.js"),
    # Test-only caller of the gated local RT1 route, never shipped as an API surface.
    Path("crates/vpr-owner-lab/ui/e2e/rt1-canonical-provider.spec.ts"),
    Path("crates/vpr-owner-lab/ui/e2e/rt1-livekit.spec.ts"),
    Path("crates/vpr-owner-lab/ui/e2e/rt1-livekit-provider-lifecycle.spec.ts"),
    Path("crates/vpr-owner-lab/ui/e2e/rt1-local-canary.spec.ts"),
    # Browser-only failed ICE regression; exercises the same opt-in loopback API.
    Path("crates/vpr-owner-lab/ui/e2e/rt1-ice-failure-cleanup.spec.ts"),
    Path("crates/vpr-owner-lab/ui/e2e/rt1-late-microphone-revoke.spec.ts"),
    Path("crates/vpr-owner-lab/ui/e2e/rt1-late-livekit-connect.spec.ts"),
    Path("crates/vpr-owner-lab/ui/e2e/rt1-voice-inflight-stop.spec.ts"),
    # Browser-only owner registration response correlation; uses fake local API replies.
    Path("crates/vpr-owner-lab/ui/e2e/rt1-owner-enrollment-context.spec.ts"),
    # Test-only caller of the explicitly gated local worker experiment.
    Path("crates/vpr-owner-lab/ui/e2e/rt1-worker-voice-journey.spec.ts"),
    # This end-to-end spec calls the local, opt-in worker API; it is not a shipped public API surface.
    Path("crates/vpr-owner-lab/ui/e2e/rt1-worker-owner-visitor-isolation.spec.ts"),
    # Only the isolated PostgreSQL + RTP test, never a public route.
    Path("crates/vpr-owner-lab/ui/e2e/rt1-worker-memory-privacy.spec.ts"),
}
# The enrollment regression is explicitly exempted only as a test-only caller.
# Keep it in the RT1 canary's real-loopback suite and out of the RT0 static
# fixture (which cannot serve /rt1); configuring testMatch alone is insufficient
# because the CI canary selects explicit filenames.
ui = ROOT / "crates/vpr-owner-lab/ui"
enrollment_spec = "rt1-owner-enrollment-context.spec.ts"
static_config = (ui / "playwright.config.ts").read_text(encoding="utf-8")
rt1_voice_config = (ui / "playwright.rt1.voice.config.ts").read_text(encoding="utf-8")
canary_ci = (ROOT / ".github/workflows/rt1-owner-visitor-canary.yml").read_text(encoding="utf-8")
if (
    f'"{enrollment_spec}"' not in static_config.partition("testIgnore: [")[2].partition("]")[0]
    or f'"{enrollment_spec}"' not in rt1_voice_config.partition("testMatch: [")[2].partition("]")[0]
    or not any(
        "npx playwright test --config playwright.rt1.voice.config.ts" in line
        and f"e2e/{enrollment_spec}" in line
        for line in canary_ci.splitlines()
    )
):
    raise SystemExit("RT1 enrollment regression must run in its loopback canary, not the static RT0 fixture")

# Permit this exact synthetic caller only while it is excluded from RT0 and
# executed with the explicit memory/loopback config in the isolated PG workflow.
memory_spec = "rt1-worker-memory-privacy.spec.ts"
memory_config = (ui / "playwright.rt1.memory.config.ts").read_text(encoding="utf-8")
memory_ci = (ROOT / ".github/workflows/rt1-memory-postgresql.yml").read_text(encoding="utf-8")
if (
    f'"{memory_spec}"' not in static_config.partition("testIgnore: [")[2].partition("]")[0]
    or f'"{memory_spec}"' not in memory_config.partition("testMatch: [")[2].partition("]")[0]
    or '"./playwright.rt1.voice.config"' not in memory_config
    or "npx playwright test --config playwright.rt1.memory.config.ts" not in memory_ci
    or "VPR_RT1_E2E_MEMORY: 'true'" not in memory_ci
    or "host=localhost" not in memory_ci
):
    raise SystemExit("RT1 memory privacy regression must remain an isolated loopback test")

# The staged PostgreSQL memory routes may only extend the localhost-only RT1
# experiment under an opt-in Cargo feature; they must never be default-on.
owner_manifest = (ROOT / "crates/vpr-owner-lab/Cargo.toml").read_text(encoding="utf-8")
local_memory_route = (ROOT / "crates/vpr-owner-lab/src/http_rt1_memory.rs").read_text(encoding="utf-8")
local_rt1_source = (ROOT / "crates/vpr-owner-lab/src/http_rt1.rs").read_text(encoding="utf-8")
if (
    'default = []' not in owner_manifest
    or 'rt1-memory-postgres = ["dep:vpr-rt1-text-memory-postgres"]' not in owner_manifest
    or '#[cfg(feature = "rt1-memory-postgres")]\n#[path = "http_rt1_memory.rs"]\nmod memory;' not in local_rt1_source
    or '#[cfg(feature = "rt1-memory-postgres")]\n    if let Some(response) = memory::route(path, request, state)' not in local_rt1_source
    or 'path.starts_with("/api/rt1/visitor/memory/")' not in local_memory_route
    or 'fn main(' in local_memory_route
    or 'Server::http(' in local_memory_route
):
    raise SystemExit("RT1 memory extension must remain opt-in, routed and loopback-only")

entry = (ROOT / "crates/vpr-owner-lab/src/main.rs").read_text(encoding="utf-8")
local_lab = (ROOT / "crates/vpr-owner-lab/src/http_rt1.rs").read_text(encoding="utf-8")
transport = (ROOT / "crates/vpr-owner-lab/src/http_rt1_transport.rs").read_text(encoding="utf-8")
startup = (ROOT / "crates/vpr-owner-lab/src/startup.rs").read_text(encoding="utf-8")
proxy = (ROOT / "crates/vpr-owner-lab/src/http_proxy.rs").read_text(encoding="utf-8")
if (
    'format!("127.0.0.1:{port}")' not in entry
    or 'if method == Method::Post && path.starts_with("/api/rt1/")' not in entry
    or 'http_rt1::respond_post(request, state)' not in entry
    # The extracted canonical RT1 HTTP owner must retain the original
    # loopback-only, opt-in, CSRF and same-origin boundaries.
    or 'if !enabled()' not in local_lab
    or 'super::super::valid_post_headers(&request, &state.csrf_token, state.port)' not in transport
    or '"CSRF_DENIED"' not in transport
    or 'http_rt1::static_get_response(path)' not in entry
    or 'std::env::var("VPR_RT1_LOCAL_EXPERIMENT").as_deref() == Ok("true")' not in local_lab
    or 'if !enabled()' not in local_lab
    or '"/rt1" =>' not in local_lab
    # The actual public socket is a separate loopback-only owner; tiny_http
    # remains the single parser/router behind it, including RT1 transport IDs.
    or 'let address = format!("127.0.0.1:{port}")' not in startup
    or 'TcpListener::bind(&address)' not in startup
    or 'http_proxy::serve(&listener, upstream, &proxy_state)' not in startup
    or 'for incoming in listener.incoming()' not in proxy
):
    raise SystemExit("RT1 local experiment must be loopback-only and default-denied")

for source in CRATES.rglob("*"):
    if not source.is_file() or source.suffix not in surface_suffixes:
        continue
    relative = source.relative_to(ROOT)
    text = source.read_text(encoding="utf-8")
    marker = next((item for item in forbidden_markers if item in text), None)
    if marker is not None and not (
        relative in local_lab_files and marker == "/api/rt1/"
    ):
        raise SystemExit(
            "production RT1 API surface appeared while RT1 remains blocked "
            f"on RT0 exit: {relative} (marker={marker!r})"
        )

for required_spec_marker in (
    "Status:** `BLOCKED_ON_RT0_EXIT`",
    "Allowed pre-entry work:** `BOUNDED_FEASIBILITY_SPIKE_ONLY`",
    "Exact transport payloads, idempotency keys, pagination and concurrency controls must be frozen",
    "API contract feasibility boundary",
    "stable request identity",
    "opaque cursor",
    "must remain contract-only and non-promoting",
):
    if required_spec_marker not in spec:
        raise SystemExit(f"RT1 API boundary spike lost ReleaseSpec guard: {required_spec_marker}")

print("rt1-api-boundary-spike: PASS")
