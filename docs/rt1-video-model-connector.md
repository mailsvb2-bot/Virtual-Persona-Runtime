# RT1 interchangeable visual model connector

The single selector is `scripts/rt1_video_model_connector.py`, called by the
existing media worker. No new HTTP route, session registry, Persona store, or
transport. `RT1_VIDEO_RENDERER=musetalk-v15` preserves the original factory.

A switch is a deployment operation: drain via the existing durable STOP owner,
verify no unresolved sessions, prepare and independently approve a candidate
for the selected model, change the worker configuration, restart. Never swap
models in a live session. Unknown or merely researched models fail closed.

New adapter registration requires original upstream inference, pinned source
and weights, compatible rights, a candidate-bound immutable Persona identity
and digest, model warmup, and a video track obeying the existing PCM,
backpressure, audio release, revocation and quiescence contracts. Prefer
extracting the common sender from the existing implementation before adding a
new inference engine; never let a model framework own the WebRTC session.
Research registry entries are informational only, not installed models.
The structural test helper cannot certify GPU quality or rights.

No new model is qualified by this change. Existing experimental PR #500
visual components still require the KEEP/REPLACE/REMOVE review.
