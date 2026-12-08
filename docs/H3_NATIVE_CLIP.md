# MiniMax H3 — native audio/video owner preview

Status: experimental adapter, not realtime or public RT1 publication. Existing
Persona identity, turn, provider policy and optional accounting gate remain owners.
H3 generates speech and video together; it is not routed through TTS or WebRTC.

## Operator setup

Install a dedicated, current ComfyUI on 127.0.0.1, with H3 weights, audio/video VAE
and reviewed RefMods nodes. Deny worker network egress and protect its files.
Use only owner-authorized reference packs. Pin all model/node revisions and review
licenses. The source MP4's private references and prompt are not shipped.

Export an approved H3 API-format workflow (not the canvas JSON). Include
MiniMaxH3ImageToVideo, MiniMaxH3RefModsLoader, MiniMaxH3RefModApply, VAEDecodeAudio,
CreateVideo and SaveVideo. Set exactly one PrimitiveStringMultiline.value to
__VPR_SCRIPT__ and one SaveVideo.filename_prefix to __VPR_OUTPUT_PREFIX__.
Set SaveVideo to MP4/H264, with stereo audio wired into CreateVideo. Remove latent
savers and any cloud/API nodes. Fix dimensions, frames, sampler and reference
files in this trusted graph. The browser cannot supply nodes, paths or model IDs.

Set VPR_H3_OWNER_PREVIEW to JSON with persona_id, persona_version,
representation, endpoint (http://127.0.0.1:8188/), workflow_path, workflow_sha256 (lowercase SHA-256 of exact reviewed API JSON bytes), and
job_journal_path (absolute path in a private persistent directory, one per worker).
A changed workflow is denied until the operator explicitly reviews and repins it.
This is operator-attested configuration for one reviewed identity, not a new
identity registry. Enable existing provider egress and open an owner session.
The existing Owner Lab page exposes the H3 panel when that identity matches.

## Read-only preflight

Run from the repository root after installing the dedicated worker:

```sh
python scripts/h3_owner_preflight.py --workflow /path/to/approved-api.json \
  --persona-id YOUR_PERSONA_ID --persona-version 1 --representation YOUR_APPROVED_REPRESENTATION
```

The command verifies worker reachability, installed workflow classes, literal
dropdown assets, CUDA visibility and exact workflow digest. It does not submit
a GPU job or modify the Persona. Copy the reviewed output's owner_binding JSON
into VPR_H3_OWNER_PREVIEW. GPU presence is not a memory sufficiency guarantee.

A persistent exclusive job hold is created before submission. An uncertain
submission or cancellation retains the hold across runtime restarts. The worker
must be dedicated to this runtime. To recover an unresolved hold, inspect the
exact job ID in the journal and confirm the worker is stopped or that the job
is no longer queued or running; only then may the operator remove the hold.
The next admitted preview automatically recovers a valid previous hold only
when the exact job has terminal history and is absent from both worker queues.
The worker and journal must have one exclusive runtime owner. No global
interrupt or automatic deletion of uncertain holds is permitted.
Pass --job-journal /private/h3/job.hold to the preflight command.

## Acceptance and limits

- Submit one short Russian utterance, verify actual audiovisual tracks, likeness,
  pronunciation, lip sync, latency and resource usage.
- Interrupt and revoke; no late result should display. Targeted ComfyUI job
  cancellation is best effort, not a proven GPU STOP. Worker output/history
  retention and deletion still require operator isolation and a cleanup policy.
- Unknown cost is not zero. If canonical accounting is bound, the existing
  reservation and settlement rules apply; no separate balance is introduced.
- No visitor routes, public edge publication or realtime performance claim.
- The adapter needs actual GPU/model and node-version acceptance before promotion.

References: https://docs.comfy.org/tutorials/video/minimax/minimax-h3
https://github.com/Luisacaotica/ComfyUI-MiniMaxH3Mod
https://github.com/Comfy-Org/ComfyUI/blob/master/openapi.yaml

## Retention and financial admission

Configure output_directory as the absolute dedicated ComfyUI output directory
and VPR_H3_ACCOUNTING_OWNER_TOKEN as an operator-only canonical owner
credential for the same reviewed Persona. The existing verified Avatar contract,
private-preview rights and owner budget are mandatory. Visitor credentials are rejected. The job UUID without hyphens correlates
the financial reservation. Deadline includes the submission request; late
downloads are rejected. Unconfirmed charges retain the canonical hold.

After exact job termination and a completely idle dedicated queue, the adapter
deletes the matching output files, requests ComfyUI model unload and memory
release, and deletes only the exact job history. It verifies history absence
and queue emptiness. An HTTP free acknowledgement is NOT evidence of physical
GPU memory release. A crash between history deletion and hold release requires
operator recovery; do not clear a journal merely because history is missing.
No live GPU acceptance or independent crash-kill guarantee is claimed.

## Typed audiovisual dialogue

The owner selects dialogue or literal preview in the existing panel. Dialogue
uses the canonical text turn and Persona memory, followed by the same budgeted
NativeClipPort preview in the same owner session and voice admission. STOP
tracks each active turn and fences late media. The text turn can complete before
video rendering fails; this is not evidence that video was played. No D-ID is
required by this route. This is sequential typed question/video response, not
microphone input, full-duplex media, or measured realtime latency. GPU and
LLM accounting remain distinct operations; the existing owner text policy
applies to the LLM stage. No new memory or budget registry is created.

## Dedicated Linux GPU supervisor (experimental)

Generation now requires VPR_H3_SUPERVISOR_ENDPOINT and VPR_H3_SUPERVISOR_TOKEN.
Run scripts/h3_gpu_supervisor.py with the same private journal and a separate
loopback port, as the user owning a dedicated systemd user unit named
vpr-h3-private-worker.service. Configure that unit with Restart=no, a foreground
ComfyUI ExecStart, no other workload, and the reviewed output directory. The
supervisor arms RuntimeMaxSec and control-group STOP before dispatch and stops
the entire dedicated unit after generation. Unknown STOP retains the journal.
This Linux-only integration needs real service/GPU acceptance; it is not a
Windows process supervisor. The unit must become HTTP-ready within the existing
adapter timeout; otherwise generation fails closed. No charge is fabricated.
