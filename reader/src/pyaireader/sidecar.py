"""WorkBench sidecar protocol for the required pyaireader plugin.

The adapter deliberately keeps pyaireader as an independent Python project. It
only exposes a loopback JSON protocol and never reads or exports browser cookies,
tokens, or profile contents.
"""
from __future__ import annotations

import argparse
import json
import os
import signal
import shutil
import sqlite3
import sys
import time
import uuid
from dataclasses import dataclass, replace
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

PROTOCOL_VERSION = "yangmao.reader.sidecar.v1"
PLUGIN_ID = "yangmao.reader.pyaireader"
PLUGIN_VERSION = "0.1.0"
_READER_DEFAULTS = {
    "browser_provider": "auto",
    "profile_root": "browser-profile",
    "cache_dir": "cache",
    "receipt_dir": "receipts",
}


def _config_error(message: str) -> dict[str, Any]:
    return {
        "code": "invalid_config",
        "message": message,
        "retryable": False,
        "suggested_next_action": "fix_reader_json",
        "type": "ReaderConfigError",
    }


def _read_settings(config_path: Path | None) -> dict[str, Any]:
    if config_path is None:
        return {}
    try:
        data = json.loads(config_path.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError) as exc:
        raise ValueError(f"cannot load {config_path}: {exc}") from exc
    if not isinstance(data, dict):
        raise ValueError("reader.json must contain a JSON object")
    reader = data.get("reader", {})
    invalid_root = {key for key in data if key in _READER_DEFAULTS or key.startswith("reader.")}
    if invalid_root:
        raise ValueError("reader settings must be inside the reader object")
    if not isinstance(reader, dict):
        raise ValueError("reader must be an object")
    if unknown := reader.keys() - _READER_DEFAULTS.keys():
        raise ValueError(f"unknown reader settings: {', '.join(sorted(unknown))}")
    return reader


def _setting_path(root: Path, key: str, value: Any) -> Path:
    if not isinstance(value, str) or not value.strip() or "\x00" in value:
        raise ValueError(f"reader.{key} must be a non-empty directory path")
    path = Path(value)
    if path.anchor and not path.is_absolute():
        raise ValueError(f"reader.{key} must be absolute or relative to reader.json")
    try:
        resolved = (root / path).resolve()
        if resolved.exists() and not resolved.is_dir():
            raise ValueError(f"reader.{key} is not a directory: {resolved}")
        return resolved
    except (OSError, RuntimeError) as exc:
        raise ValueError(f"invalid reader.{key}: {exc}") from exc


@dataclass(frozen=True)
class Dependency:
    name: str
    available: bool
    version: str | None = None
    detail: str | None = None


def _command_version(command: str, args: list[str]) -> str | None:
    path = shutil.which(command)
    if not path:
        return None
    try:
        import subprocess
        result = subprocess.run([path, *args], capture_output=True, text=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return None
    if result.returncode != 0:
        return None
    text = (result.stdout or result.stderr).strip().splitlines()
    return text[0][:120] if text else "installed"


def discover_browsers() -> list[dict[str, Any]]:
    """Discover executable metadata only; never opens a profile or reads cookies."""
    candidates: list[tuple[str, list[str], list[str]]] = [
        ("edge", ["msedge", "msedge.exe"], [
            r"%PROGRAMFILES(X86)%\Microsoft\Edge\Application\msedge.exe",
            r"%PROGRAMFILES%\Microsoft\Edge\Application\msedge.exe",
        ]),
        ("chrome", ["chrome", "chrome.exe"], [
            r"%PROGRAMFILES%\Google\Chrome\Application\chrome.exe",
            r"%LOCALAPPDATA%\Google\Chrome\Application\chrome.exe",
        ]),
        ("firefox", ["firefox", "firefox.exe"], [
            r"%PROGRAMFILES%\Mozilla Firefox\firefox.exe",
            r"%PROGRAMFILES(X86)%\Mozilla Firefox\firefox.exe",
        ]),
    ]
    result: list[dict[str, Any]] = []
    for browser, commands, paths in candidates:
        resolved = next((shutil.which(c) for c in commands if shutil.which(c)), None)
        if resolved:
            result.append({"id": browser, "path": str(Path(resolved).resolve()), "version": None})
            continue
        for raw in paths:
            expanded = os.path.expandvars(raw)
            if Path(expanded).exists():
                result.append({"id": browser, "path": str(Path(expanded).resolve()), "version": None})
                break
    return result


def classify_failure(exc: BaseException) -> dict[str, Any]:
    name = exc.__class__.__name__.lower()
    message = str(exc)
    if isinstance(exc, ModuleNotFoundError):
        code, retryable, action = "missing_dependency", False, "install_reader_dependencies"
    elif isinstance(exc, (TimeoutError, ConnectionError)):
        code, retryable, action = "transport_unavailable", True, "check_proxy_or_browser"
    elif "captcha" in message.lower() or "login" in message.lower() or "auth" in name:
        code, retryable, action = "browser_auth_required", False, "complete_login_in_browser"
    elif "rate" in message.lower() or "limit" in message.lower():
        code, retryable, action = "rate_limited", True, "wait_before_retry"
    elif isinstance(exc, ValueError):
        code, retryable, action = "invalid_request", False, "fix_request_parameters"
    else:
        code, retryable, action = "reader_error", False, "inspect_reader_logs"
    return {"code": code, "message": message, "retryable": retryable, "suggested_next_action": action, "type": exc.__class__.__name__}


def _result_failure(result: dict[str, Any]) -> dict[str, Any] | None:
    quality = result.get("quality") or {}
    if result.get("success") is True and quality.get("level") != "failed" and not result.get("error"):
        return None
    if result.get("error"):
        return result["error"]
    flags = quality.get("flags") or []
    if {"captcha", "login_required"}.intersection(flags):
        return classify_failure(RuntimeError("Reader encountered an access challenge: " + ", ".join(flags)))
    detail = ", ".join(flags) or "no error details"
    return classify_failure(RuntimeError(f"Reader did not return usable content: {detail}"))


def runtime_dependencies() -> list[Dependency]:
    py = f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}"
    py_ok = sys.version_info >= (3, 11)
    uv = _command_version("uv", ["--version"])
    return [
        Dependency("python", py_ok, py, "requires >=3.11" if not py_ok else None),
        Dependency("uv", uv is not None, uv, "install uv or use a bundled runtime" if uv is None else None),
    ]


class Sidecar:
    def __init__(self, config_path: Path | None = None):
        self.config_path = config_path.absolute() if config_path else None
        self.data_root = self.config_path.parent if self.config_path else Path.home() / ".yangmao" / "plugins" / PLUGIN_ID
        self.logs_root = self.data_root / "logs"
        self.settings: dict[str, Any] | None = None
        self.setting_sources: dict[str, str] = {}
        self.pipeline: Any = None
        self.import_error: Exception | None = None
        self.config_error: dict[str, Any] | None = None
        try:
            reader = _read_settings(self.config_path)
            settings = _READER_DEFAULTS | reader
            provider = settings["browser_provider"]
            if provider not in ("auto", "cdp", "edge_cdp_profile", "persistent_profile"):
                raise ValueError(
                    "reader.browser_provider must be one of: auto, cdp, edge_cdp_profile, persistent_profile"
                )
            for key in ("profile_root", "cache_dir", "receipt_dir"):
                settings[key] = _setting_path(self.data_root, key, settings[key])
            self.cache_path = settings["cache_dir"] / "reader_cache.sqlite3"
            self.receipts_root = settings["receipt_dir"]
            for key in ("profile_root", "cache_dir", "receipt_dir"):
                try:
                    settings[key].mkdir(parents=True, exist_ok=True)
                except OSError as exc:
                    raise ValueError(f"cannot create reader.{key}: {exc}") from exc
            self.logs_root.mkdir(parents=True, exist_ok=True)
            self.settings = settings
            self.setting_sources = {key: "explicit" if key in reader else "default" for key in settings}
        except (OSError, ValueError) as exc:
            self.config_error = _config_error(str(exc))
            return

        try:
            from pyaireader.browser_sessions import BrowserSessionFetcher
            from pyaireader.config import ReaderConfig
            from pyaireader.platforms.x.request_guard import XRequestGuard
            from pyaireader.reader import ReaderPipeline
            from pyaireader.storage import StorageConfig, StorageManager, StoreDefinition

            config = replace(ReaderConfig.from_env(), cache_path=self.cache_path)
            self.pipeline = ReaderPipeline(
                config=config,
                browser_session_fetcher=BrowserSessionFetcher(
                    timeout_ms=int(config.fetch_timeout_seconds * 1000),
                    provider_mode=provider,
                    profile_dir=settings["profile_root"],
                    isolated_profile=True,
                ),
                storage_manager=StorageManager(StorageConfig(
                    self.data_root / "stores.toml",
                    {"default": StoreDefinition("default", "sqlite", settings["cache_dir"] / "library.sqlite3")},
                )),
                x_request_guard=XRequestGuard(state_dir=self.data_root / "guards"),
            )
        except (OSError, sqlite3.Error, ValueError) as exc:
            self.config_error = _config_error(str(exc))
        except Exception as exc:
            self.import_error = exc

    def health(self) -> dict[str, Any]:
        dependencies = [d.__dict__ for d in runtime_dependencies()]
        if self.import_error:
            dependencies.append({"name": "pyaireader", "available": False, "version": None, "detail": str(self.import_error)})
        else:
            dependencies.append({"name": "pyaireader", "available": True, "version": PLUGIN_VERSION, "detail": None})
        missing = [d["name"] for d in dependencies if not d["available"]]
        error = self.config_error
        if not error and missing:
            error = {"code": "missing_dependency", "message": "; ".join(missing), "retryable": False, "suggested_next_action": "install_missing_dependencies", "type": "DependencyError"}
        settings = self.settings
        return {
            "schema_version": PROTOCOL_VERSION,
            "success": error is None,
            "plugin": {"id": PLUGIN_ID, "version": PLUGIN_VERSION, "kind": "required-reader"},
            "status": "ready" if error is None else "degraded",
            "dependencies": dependencies,
            "browser_discovery": {"schema_version": "yangmao.browser.discovery.v1", "browsers": discover_browsers()},
            "config": {
                "path": str(self.config_path) if self.config_path else None,
                "reader": {key: str(value) for key, value in settings.items()} if settings else None,
                "sources": self.setting_sources,
            },
            "data": {
                "root": str(self.data_root),
                "cache": str(settings["cache_dir"]) if settings else None,
                "cache_db": str(self.cache_path) if settings else None,
                "logs": str(self.logs_root) if settings else None,
                "receipts": str(self.receipts_root) if settings else None,
            },
            "privacy": {"cookies_copied": False, "tokens_copied": False, "profiles_read": False},
            "error": error,
        }

    def read(self, payload: dict[str, Any]) -> dict[str, Any]:
        request_id = str(payload.get("request_id") or uuid.uuid4())
        started = time.monotonic()
        result = None
        error = self.config_error
        if not error:
            try:
                if self.pipeline is None:
                    raise ModuleNotFoundError("pyaireader runtime is unavailable") from self.import_error
                from pyaireader.models import ReadUrlRequest
                url = payload.get("url")
                if not isinstance(url, str) or not url.strip():
                    raise ValueError("url is required")
                allowed = {k: v for k, v in payload.items() if k in ReadUrlRequest.__dataclass_fields__}
                allowed["url"] = url.strip()
                result = self.pipeline.read(ReadUrlRequest(**allowed)).to_dict()
                error = _result_failure(result)
            except Exception as exc:
                error = classify_failure(exc)
        response = {
            "schema_version": PROTOCOL_VERSION,
            "request_id": request_id,
            "success": error is None,
            "status": "failed" if error else "completed",
            "result": result,
            "error": error,
            "elapsed_ms": int((time.monotonic() - started) * 1000),
            "receipt_path": None,
        }
        if self.config_error is None:
            try:
                self._write_receipt(response)
            except OSError as exc:
                response.update(
                    success=False,
                    status="failed",
                    receipt_path=None,
                    error={
                        "code": "receipt_write_failed",
                        "message": str(exc),
                        "retryable": False,
                        "suggested_next_action": "check_reader_receipt_directory",
                        "type": exc.__class__.__name__,
                    },
                )
        return response

    def _write_receipt(self, response: dict[str, Any]) -> None:
        receipt = self.receipts_root / f"{uuid.uuid4().hex}.json"
        temporary = receipt.with_suffix(".tmp")
        response["receipt_path"] = str(receipt)
        try:
            with temporary.open("x", encoding="utf-8") as handle:
                json.dump(response, handle, ensure_ascii=False)
            temporary.replace(receipt)
        finally:
            temporary.unlink(missing_ok=True)


class Handler(BaseHTTPRequestHandler):
    server_version = "yangmao-reader-sidecar/0.1"
    def do_GET(self) -> None:  # noqa: N802
        if self.path == "/reader.health":
            self._json(self.server.sidecar.health())
        else:
            self._json({"schema_version": PROTOCOL_VERSION, "success": False, "error": {"code": "not_found", "message": self.path}}, HTTPStatus.NOT_FOUND)
    def do_POST(self) -> None:  # noqa: N802
        try:
            length = int(self.headers.get("Content-Length", "0"))
            payload = json.loads(self.rfile.read(length) or b"{}")
            if self.path == "/reader.read":
                if not isinstance(payload, dict):
                    raise ValueError("request body must be a JSON object")
                self._json(self.server.sidecar.read(payload))
            elif self.path == "/reader.stop":
                self._json({"schema_version": PROTOCOL_VERSION, "success": True, "status": "stopping"})
                self.server.shutdown()
            else:
                self._json({"schema_version": PROTOCOL_VERSION, "success": False, "error": {"code": "not_found", "message": self.path}}, HTTPStatus.NOT_FOUND)
        except Exception as exc:
            self._json({"schema_version": PROTOCOL_VERSION, "success": False, "status": "failed", "error": classify_failure(exc)}, HTTPStatus.BAD_REQUEST)
    def log_message(self, *_args: Any) -> None:
        return
    def _json(self, payload: dict[str, Any], status: int = HTTPStatus.OK) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(int(status)); self.send_header("Content-Type", "application/json; charset=utf-8"); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)


def main() -> None:
    parser = argparse.ArgumentParser(prog="pyaireader-sidecar")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8775)
    parser.add_argument("--config", type=Path)
    args = parser.parse_args()
    if args.host not in {"127.0.0.1", "localhost", "::1"}:
        raise SystemExit("sidecar only permits loopback hosts")
    sidecar = Sidecar(args.config)
    server = ThreadingHTTPServer((args.host, args.port), Handler)
    server.sidecar = sidecar  # type: ignore[attr-defined]
    signal.signal(signal.SIGTERM, lambda *_: server.shutdown())
    print(json.dumps({"event": "started", "schema_version": PROTOCOL_VERSION, "plugin_id": PLUGIN_ID, "port": args.port}), flush=True)
    try:
        server.serve_forever()
    finally:
        server.server_close()
        print(json.dumps({"event": "stopped", "schema_version": PROTOCOL_VERSION}), flush=True)


if __name__ == "__main__":
    main()
