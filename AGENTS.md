# Repository engineering handoff (read before changing code)

## Current milestone and workstream

- **R0 functional demonstration: ACCEPTED / CLOSED by the owner on 2026-10-20.**
  Accepted candidate: `c393bae4cb369c82ef3f9160b9ba5fc6dc2d5774`.
  Source of truth: `docs/release-evidence/rt0/OWNER_FUNCTIONAL_ACCEPTANCE.md`
  and `docs/releases/R0_FUNCTIONAL_MILESTONE_RELEASE.md`.
- **Active engineering workstream: RT1.** Complete the existing owner/visitor
  journey, safe publication dependencies, and reproducible real GPU-renderer
  evidence. Repair regressions in accepted R0 behavior, but do not reopen the
  R0 demonstration or ask for repeated human STOP/continue demos.
- Distinguish **functional R0 accepted** from **formal commercial release
  qualification**. `release.rt0_exit_gate` has no verified PASS in this repo;
  commercial/production rights, real strict A/V, cost and human evidence remain
  independently gated. Never fabricate evidence or mark `PRODUCTION_READY`.
- The normative `docs/CANON.md` and versioned ReleaseSpecs remain binding.
  Nothing in this file bypasses RT1's formal public-release gate.

## Accepted owner voice fallback — PR #484 (2026-12-06)

- CLOSED functional regression work: merged into main at `7046da50ea73b7b1ac41dcefd8daaa249bf467fd`.
  Do not reimplement or reopen this work without a concrete regression on current main.
- Real Windows acceptance at `c93b31556bb4ab35c00919be3587fa3c7dbb7d80`:
  microphone -> Deepgram -> YandexGPT -> Piper -> browser PCM, owner confirmed audible
  response; subsequent sanitized session evidence confirmed canonical playback, completed
  request, no failure (STT 304 ms, LLM 569 ms, backend 1330 ms, playback complete 5357 ms).
  D-ID was unavailable; independent owner voice mode worked. No A/V sync or commercial
  qualification is asserted.
- Deepgram HTTP 401 reproduced independently using `probe-stt`; a newly created active
  key restored the handshake. Do not treat this historical credential failure as a new
  microphone regression. Diagnose current credentials and code separately.
- Preserve the canonical `SttPort` -> LLM -> TTS -> output delivery registry path, explicit
  owner consent, strict evidence/visitor gates and actual per-segment playback receipts.
  Regression lock: `browser_audio_uses_canonical_turn_without_avatar_creation`.
  Run it before altering this path. Never mark staged or interrupted PCM as played.
- Remaining distinct work: automatic speech endpointing, alternate STT, better TTS timing,
  investigation of the non-reproduced Expressive teardown failure, and real A/V evidence.
  Check current main and open PRs first; do not ask the owner to repeat the accepted
  demonstration unless a changed candidate or concrete regression requires it.

## RT1 current priority: actual P0/P1 gaps only

- The owner->visitor->conversation->STOP/owner-revoke LOCAL journey has
  already passed real Chromium/aiortc fixture tests. Do not reopen it as a
  new feature merely because hardware/public production evidence is pending.
- **P0:** independently isolated canonical owner accounts and workspaces;
  approved real external DNS/TLS deployment of the already written
  visitor-only gateway; actual NVIDIA MuseTalk licensed video/PCM A/V test.
- **P1:** durable per-use biometric/commercial rights and revocation;
  version-pinned prepublication cost estimate and concurrency-safe hard
  budget reservation; final candidate-bound RT1 ReleaseEvidence.
- Before writing any implementation, inspect existing `main`, historical
  branches and `docs/release-evidence/rt1/P0_P1_CANONICAL_GAP_CHECK_20261120.md`.
  Do not merge old branch-head implementations over newer canonical modules.
- A public HTTPS domain being configured is NOT rights, budget or GPU proof.
  Preserve fail-closed public START/voice/text/egress and keep STOP/CLOSE and
  memory privacy operations reachable when commercial release is unqualified.
- Generate non-promoting candidate inventory with
  `python scripts/rt1_release_candidate_inventory.py`; live HTTPS safety
  can be checked only against an approved origin using
  `python scripts/rt1_public_edge_probe.py --origin https://approved.example.org`.
  Never claim a synthetic fixture proved real GPU or public release.

## Coding rules

- Work from fresh `main` and the actual canonical owners; do not build a
  second Persona store, policy engine, public router, worker or execution path.
- Include actionable code and tests, verify full owner -> visitor -> response ->
  STOP/revoke behavior and checks. Preserve existing RT0/RT1 functionality.
- For pending qualification, name the **exact missing evidence** instead of
  vaguely claiming "RT0 isn't done".
- Machine-readable development status: `python scripts/rt1_entry_readiness.py`.
