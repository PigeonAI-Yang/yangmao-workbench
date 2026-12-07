"""Target-machine preflight for the WorkBench required Reader plugin."""
from __future__ import annotations
import argparse
import json
import shutil
import sys
from pathlib import Path


def check_path(name: str, path: Path, required: bool = True) -> dict:
    return {"name": name, "ok": path.exists(), "required": required, "path": str(path), "detail": None if path.exists() else "missing"}


def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--data-root", type=Path, required=True)
    p.add_argument("--plugin-root", type=Path, required=True)
    p.add_argument("--json", action="store_true")
    args = p.parse_args()
    plugin_data = args.data_root / "plugins" / "yangmao.reader.pyaireader"
    plugin_data.mkdir(parents=True, exist_ok=True)
    checks = [
        {"name": "python", "ok": sys.version_info >= (3, 11), "required": True, "version": ".".join(map(str, sys.version_info[:3])), "detail": "requires >=3.11"},
        {"name": "uv", "ok": shutil.which("uv") is not None, "required": True, "version": shutil.which("uv"), "detail": "install uv or use bundled runtime"},
        check_path("plugin.json", args.plugin_root / "plugin.json"),
        check_path("plugin_data", plugin_data, required=True),
    ]
    browsers = []
    for name, candidates in (("edge", ["msedge", "msedge.exe"]), ("chrome", ["chrome", "chrome.exe"]), ("firefox", ["firefox", "firefox.exe"])):
        found = next((shutil.which(c) for c in candidates if shutil.which(c)), None)
        browsers.append({"id": name, "available": bool(found), "path": found})
    result = {"schema_version": "yangmao.reader.preflight.v1", "success": all(c["ok"] for c in checks), "checks": checks, "browser_discovery": {"schema_version": "yangmao.browser.discovery.v1", "browsers": browsers}, "privacy": {"cookies_copied": False, "tokens_copied": False}}
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0 if result["success"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
