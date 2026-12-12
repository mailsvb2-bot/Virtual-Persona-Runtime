#!/usr/bin/env python3
"""Read-only qualification of the private H3 worker and exact reviewed graph."""
import argparse
import hashlib
import json
import os
import pathlib
import re
import sys
import urllib.request
from urllib.parse import urlsplit


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise ValueError("worker redirects forbidden")


def read_json(opener, url, limit=8 * 1024 * 1024):
    with opener.open(url, timeout=5) as response:
        raw = response.read(limit + 1)
    if len(raw) > limit:
        raise ValueError("worker response exceeds limit")
    return json.loads(raw)


def qualify(args):
    endpoint = urlsplit(args.endpoint)
    if (endpoint.scheme, endpoint.hostname, endpoint.path) != ("http", "127.0.0.1", "/"):
        raise ValueError("worker must be an explicit IPv4 loopback HTTP origin")
    if not endpoint.port or endpoint.username or endpoint.password or endpoint.query or endpoint.fragment:
        raise ValueError("invalid worker origin")
    with pathlib.Path(args.workflow).open("rb") as stream:
        raw = stream.read(1_048_577)
    if len(raw) > 1_048_576:
        raise ValueError("workflow exceeds limit")
    journal = pathlib.Path(args.job_journal).resolve()
    if not journal.parent.is_dir():
        raise ValueError("missing private journal directory")
    if journal.exists() and (not journal.is_file() or journal.stat().st_size != 36):
        raise ValueError("invalid H3 job journal requires operator review")
    graph = json.loads(raw)
    if not isinstance(graph, dict) or not graph:
        raise ValueError("API workflow required")
    kinds = {node["class_type"] for node in graph.values()}
    required = {"MiniMaxH3ImageToVideo", "MiniMaxH3RefModsLoader", "MiniMaxH3RefModApply",
                "VAEDecodeAudio", "CreateVideo", "SaveVideo", "PrimitiveStringMultiline"}
    if not required <= kinds:
        raise ValueError("H3 workflow nodes missing")
    for kind, field, marker in (
        ("PrimitiveStringMultiline", "value", "__VPR_SCRIPT__"),
        ("SaveVideo", "filename_prefix", "__VPR_OUTPUT_PREFIX__"),
    ):
        matches = [node for node in graph.values()
                   if node["class_type"] == kind and node.get("inputs", {}).get(field) == marker]
        if len(matches) != 1:
            raise ValueError("workflow requires exactly one approved input/output slot")
    inputs = getattr(args, "input_directory", None)
    images = [node for node in graph.values() if node["class_type"] == "LoadImage"]
    slots = [node for node in images if node.get("inputs", {}).get("image") == "__VPR_PORTRAIT__"]
    if inputs:
        directory = pathlib.Path(inputs)
        if (sys.platform != "linux" or directory.parent != pathlib.Path("/dev/shm")
                or directory.resolve(strict=True) != directory or not directory.is_dir()
                or directory.stat().st_uid != os.geteuid() or directory.stat().st_mode & 0o777 != 0o700
                or len(slots) != 1 or len(images) != 1
                or not re.fullmatch("[a-f0-9]{64}", args.representation)):
            raise ValueError("private H3 input, one portrait slot and reference SHA-256 required")
    elif slots:
        raise ValueError("portrait workflow requires --input-directory")
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    catalog = read_json(opener, args.endpoint + "object_info")
    stats = read_json(opener, args.endpoint + "system_stats")
    missing = kinds - catalog.keys()
    if missing:
        raise ValueError("worker lacks configured workflow node classes")
    # Check literal dropdown choices against installed worker assets.
    for node in graph.values():
        schema = catalog[node["class_type"]].get("input", {})
        inputs = {**schema.get("required", {}), **schema.get("optional", {})}
        for name, value in node.get("inputs", {}).items():
            if node in slots and name == "image":
                continue  # Filled only during an authorized preview.
            spec = inputs.get(name)
            if isinstance(value, str) and isinstance(spec, list) and spec and isinstance(spec[0], list):
                if value not in spec[0]:
                    raise ValueError("workflow asset or option unavailable: " + name)
    devices = [
        {"type": device.get("type"), "vram_total": device.get("vram_total"),
         "vram_free": device.get("vram_free")}
        for device in stats.get("devices", []) if isinstance(device, dict)
    ]
    if not any(d["type"] == "cuda" and isinstance(d["vram_total"], int) and d["vram_total"] > 0
               for d in devices):
        raise ValueError("CUDA GPU not reported by the selected worker")
    return {
        "configured": True,
        "worker_reachable": True,
        "workflow_nodes_available": True,
        "gpu_devices": devices,
        "generation_verified": False,
        "owner_binding": {
            **({"input_directory": str(directory)} if slots else {}),
            "persona_id": args.persona_id,
            "persona_version": args.persona_version,
            "representation": args.representation,
            "endpoint": args.endpoint,
            "workflow_path": str(pathlib.Path(args.workflow).resolve()),
            "workflow_sha256": hashlib.sha256(raw).hexdigest(),
            "job_journal_path": str(pathlib.Path(args.job_journal).resolve()),
            "output_directory": str(pathlib.Path(args.output_directory).resolve()),
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--endpoint", default="http://127.0.0.1:8188/")
    parser.add_argument("--workflow", required=True)
    parser.add_argument("--job-journal", required=True)
    parser.add_argument("--output-directory", required=True)
    parser.add_argument("--input-directory", help="Dedicated ComfyUI --input-directory under /dev/shm (mode 0700); use __VPR_PORTRAIT__ in LoadImage and reference SHA-256 as --representation")
    parser.add_argument("--persona-id", required=True)
    parser.add_argument("--persona-version", required=True, type=int)
    parser.add_argument("--representation", required=True)
    args = parser.parse_args()
    if args.persona_version < 1 or not args.persona_id.strip() or not args.representation.strip():
        parser.error("reviewed identity and representation required")
    try:
        result = qualify(args)
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(json.dumps({"configured": False, "error_type": type(error).__name__}), file=sys.stderr)
        return 1
    print(json.dumps(result, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
