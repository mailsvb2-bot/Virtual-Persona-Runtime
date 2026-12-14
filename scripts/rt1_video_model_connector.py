"""Single explicit renderer selection at the existing RT1 media worker boundary.

Selection is deployment-scoped, immutable for a worker lifetime. Switching
requires canonical STOP/drain, new approved candidate and worker restart.
A known research candidate is not an implemented or qualified adapter.
"""
import os
import re
from dataclasses import dataclass
from types import MappingProxyType
from typing import Callable, Protocol


class Renderer(Protocol):
    def persona_identity(self) -> tuple[str, int]: ...
    def avatar_sha256(self) -> str: ...
    def ready(self) -> bool: ...
    def create_video_track(self, operation_id: str, generation: int): ...


@dataclass(frozen=True)
class ModelAdapter:
    factory: Callable[[], Renderer]
    upstream: str


def _musetalk():
    from rt1_musetalk_renderer import create_musetalk_renderer
    return create_musetalk_renderer()


def _flashhead():
    from rt1_flashhead_renderer import create_flashhead_renderer
    return create_flashhead_renderer()


# Explicit reviewed code registration only. No import paths from HTTP or env.
ADAPTERS = MappingProxyType({
    "musetalk-v15": ModelAdapter(_musetalk, "https://github.com/TMElyralab/MuseTalk"),
    "soulx-flashhead-lite": ModelAdapter(_flashhead, "https://github.com/Soul-AILab/SoulX-FlashHead"),
})

# Discovery is not authorization. These cannot be selected until their
# original inference, candidate provenance, STOP and acceptance are wired.
RESEARCH_MODELS = MappingProxyType({
    "soulx-flashhead": "https://github.com/Soul-AILab/SoulX-FlashHead",
    "talklikeyou": "https://github.com/BQ-Wang0511/TalkLikeYou",
    "liveportrait": "https://github.com/KlingAIResearch/LivePortrait",
    "audio2face": "https://github.com/NVIDIA/Audio2Face-3D-SDK",
    "uika": "https://github.com/ant-research/UIKA",
    "gnm": "https://github.com/google/GNM",
    "avtr-1": "https://github.com/avaturn-live/avtr-1",
})


def renderer_from_environment():
    choice = os.environ.get("RT1_VIDEO_RENDERER", "").strip()
    if not choice:
        return None
    if choice not in ADAPTERS:
        raise ValueError("unsupported RT1_VIDEO_RENDERER configuration; adapter not installed")
    return ADAPTERS[choice].factory()


def validate_adapter(renderer, *, persona_id, persona_version, avatar_sha256):
    """For new adapters: check the canonical binding before worker admission.

    This structural check is not hardware acceptance or publication authority.
    Model-specific factories must also verify immutable weights/source, rights,
    candidate lease and model inference. No fallback on failure.
    """
    if (not isinstance(persona_id, str) or not persona_id.strip()
            or type(persona_version) is not int or persona_version < 1
            or not isinstance(avatar_sha256,str)
            or re.fullmatch(r"[0-9a-f]{64}",avatar_sha256) is None):
        raise ValueError("invalid renderer candidate binding")
    if not all(callable(getattr(renderer,name,None)) for name in
               ("persona_identity","avatar_sha256","ready","create_video_track")):
        raise ValueError("renderer does not implement canonical contract")
    if renderer.persona_identity() != (persona_id,persona_version) or renderer.avatar_sha256()!=avatar_sha256:
        raise ValueError("renderer candidate binding mismatch")
    if renderer.ready() is not True:
        raise RuntimeError("renderer readiness not confirmed")
    return renderer
