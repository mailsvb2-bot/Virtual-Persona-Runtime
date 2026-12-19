"""Opt-in paid, fixed Russian text audition using the existing Rust TTS adapter."""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import time
import wave

from rt0_multilingual_voice_audition import AUDITION_TEXT
from rt0_blind_voice_acceptance import OPENAI_VOICES, valid_preview

ROOT = Path(__file__).resolve().parents[1]
MODEL = "gpt-4o-mini-tts"
RATE = 24000


def generate(voice: str, output_dir: Path, allow_paid_request: bool) -> dict:
    if voice not in OPENAI_VOICES or not allow_paid_request:
        raise ValueError("supported voice and explicit paid-request consent required")
    if not os.environ.get("OPENAI_API_KEY", "").strip():
        raise ValueError("OPENAI_API_KEY required in environment")
    name = f"openai-{voice}"
    wav_path = output_dir / f"{name}.wav"
    json_path = output_dir / f"{name}.json"
    if wav_path.exists() or json_path.exists():
        raise ValueError("refusing to overwrite previous audition evidence")
    started = time.monotonic()
    run = subprocess.run(
        ["cargo", "run", "--locked", "--quiet", "-p", "vpr-provider-openai-speech",
         "--example", "voice_audition", "--", "--allow-paid-request", voice],
        cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=600,
        check=False,
    )
    if run.returncode:
        raise ValueError("canonical Speech audition failed; no preview was saved")
    pcm = run.stdout
    if len(pcm) % 2 or not RATE // 2 < len(pcm) <= RATE * 2 * 35:
        raise ValueError("invalid bounded audition PCM")
    output = io.BytesIO()
    with wave.open(output, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(RATE)
        wav.writeframes(pcm)
    metadata = {
        "engine": name,
        "provider": "openai-speech",
        "model": MODEL,
        "voice": voice,
        "file": wav_path.name,
        "audition_text_sha256": hashlib.sha256(AUDITION_TEXT.encode("utf-8")).hexdigest(),
        "seconds": len(pcm) / (RATE * 2),
        "wall_seconds_including_build": round(time.monotonic() - started, 2),
        "reference_type": "none",
        "canonical_playback_proven": False,
        "provider_charge_microunits": None,
    }
    output_dir.mkdir(parents=True, exist_ok=True)
    # Exclusive creation; failed validation must not leave candidate evidence.
    with wav_path.open("xb") as target:
        target.write(output.getvalue())
    try:
        valid_preview(wav_path, metadata, name)
        with json_path.open("x", encoding="utf-8") as target:
            json.dump(metadata, target, ensure_ascii=False, indent=2)
    except Exception:
        wav_path.unlink()
        raise
    return metadata


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--voice", choices=OPENAI_VOICES, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--allow-paid-request", action="store_true")
    args = parser.parse_args()
    try:
        result = generate(args.voice, args.output_dir, args.allow_paid_request)
    except (ValueError, OSError, subprocess.TimeoutExpired) as exc:
        parser.error(str(exc))
    print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    main()
