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
RT1_FLASHHEAD_CANDIDATE_DIR, RT1_FLASHHEAD_AVATAR_SHA256,
RT1_FLASHHEAD_PERSONA_ID, RT1_FLASHHEAD_PERSONA_VERSION,
VPR_PREPARATION_ENCRYPTED_VOLUME=true. Candidate manifest format is validated
in create_flashhead_renderer; private reference.png and candidate.json,
hash of manifest is avatar digest. The canonical owner approval must match
this digest, not a MuseTalk digest. No public promotion is implied.

Known limitations: separate FlashHead candidate preparation/enrollment owner
integration not yet implemented; no GPU acceptance; single session per worker;
native window can increase first-frame delay; idle uses warmup silence frames,
not live listener behavior. SpeechIntent is not a supported explicit emotion
control in upstream. Rights review required for all weights including VAE.
Do not enable on a public worker without canonical candidate lifecycle,
revocation/deletion, budget and acceptance evidence.
