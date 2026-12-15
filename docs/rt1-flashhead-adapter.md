# FlashHead Lite adapter (candidate only)

Select `RT1_VIDEO_RENDERER=soulx-flashhead-lite` in a dedicated RT1 worker
using the original checkout at `8ca0f753181ec972eb6eff8455638f0878a74317`.
Run the existing worker script by absolute path with cwd equal to that checkout.
Separate Python 3.10 environment: upstream torch 2.7.1/cu128, torchvision
0.22.1, requirements and FlashAttention. Install aiortc and existing worker
dependencies too. Pin installed distribution snapshot; no runtime downloads.

Original models: https://huggingface.co/Soul-AILab/SoulX-FlashHead-1_3B
and https://huggingface.co/facebook/wav2vec2-base-960h.
Use immutable local directories outside the source checkout. Pin each tree
via digest_tree(), independently approve reference and manifest.

Required variables: RT1_FLASHHEAD_ROOT, RT1_FLASHHEAD_MODELS,
RT1_FLASHHEAD_MODELS_SHA256, RT1_FLASHHEAD_WAV2VEC,
RT1_FLASHHEAD_WAV2VEC_SHA256, RT1_FLASHHEAD_ENVIRONMENT_SHA256,
RT1_FLASHHEAD_PREPARATION_JOB, RT1_FLASHHEAD_REFERENCE_SHA256,
VPR_PREPARATION_DIRECTORY, VPR_PREPARATION_OWNER,
VPR_PREPARATION_CONFIGURATION_SHA256, RT1_FLASHHEAD_AVATAR_SHA256,
RT1_FLASHHEAD_PERSONA_ID, RT1_FLASHHEAD_PERSONA_VERSION,
VPR_PREPARATION_ENCRYPTED_VOLUME=true. Candidate manifest format is validated
in create_flashhead_renderer; private reference.png and candidate.json,
hash of manifest is avatar digest. The canonical owner approval must match
this digest, not a MuseTalk digest. No public promotion is implied.

Known limitations: owner-side model descriptor and enrollment selection not yet implemented; no GPU acceptance; single session per worker;
native window can increase first-frame delay; idle uses warmup silence frames,
not live listener behavior. SpeechIntent is not a supported explicit emotion
control in upstream. Rights review required for all weights including VAE.
Do not enable on a public worker without canonical candidate lifecycle,
revocation/deletion, budget and acceptance evidence.

Preparation uses the existing authenticated worker with RT1_PREPARATION_MODEL=soulx-flashhead-lite. It writes the canonical job receipt and candidate in the existing job folder and respects the same live lease and revocation path. The original upload digest and normalized PNG digest are distinct. CPU preparation does not establish GPU readiness. Do not route owner requests until the Rust provider descriptor and model selection are explicitly wired.

Owner-side selection: set `model: "soulx-flashhead-lite"` inside the existing operator-owned `musetalk_preparation` credential object. Its legacy name is retained for persisted profile compatibility. Omitted model means MuseTalk and preserves its prior configuration digest. FlashHead has a distinct provider, model, operation prefix and configuration domain; retired credentials retain the model for recovery. Keep old credentials until cleanup is confirmed. This is not a browser-controlled selection or GPU acceptance.

The authenticated owner status shows configured preparation model, not actual GPU readiness. Windows operator credential command `vpr-provider-credentials set-rt1-appearance OWNER_ID` updates the existing profile, retains previous preparation credentials for recovery and clears old avatar binding. Operator acknowledgement is not proof of STOP; use the existing pause/unpublish and durable reconciliation before changing deployed workers. Linux remains operator-provisioned private JSON. No browser writes secrets or selects an unapproved endpoint. GPU and full publication acceptance remain separate.
