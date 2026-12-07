from __future__ import annotations

import importlib.util
import json
import os
import re
import threading
import time
from datetime import datetime, timezone
from http.client import HTTPConnection, HTTPException
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import urlopen

from pyaireader.browser_sessions.base import (
    BrowserPageSnapshot,
    BrowserProviderStatus,
    BrowserReadOptions,
    BrowserSessionNotAvailable,
)
from pyaireader.browser_sessions.edge_launcher import DEFAULT_EDGE_CDP_PROFILE_PORT
from pyaireader.browser_sessions.x_interaction import is_x_browser_url, open_x_page
from pyaireader.browser_runtime import run_sync_browser_operation
from pyaireader.reader.safety import assert_url_safe

DEFAULT_EDGE_CDP_PROFILE_ENDPOINT = f"http://127.0.0.1:{DEFAULT_EDGE_CDP_PROFILE_PORT}"
DEFAULT_CDP_ENDPOINTS = (
    DEFAULT_EDGE_CDP_PROFILE_ENDPOINT,
    "http://127.0.0.1:9222",
    "http://127.0.0.1:9333",
)


class CDPBrowserSessionProvider:
    name = "cdp"

    def __init__(
        self,
        endpoint: str | None = None,
        *,
        background_pages: bool | None = None,
        name: str | None = None,
        use_env_endpoint: bool = True,
        profile_dir: Path | None = None,
    ) -> None:
        self.name = name or "cdp"
        self.endpoint = (
            os.getenv("PYAIREADER_BROWSER_CDP")
            if endpoint is None and use_env_endpoint
            else endpoint
        )
        self.background_pages = (
            _env_bool("PYAIREADER_CDP_BACKGROUND_TARGET", default=True)
            if background_pages is None
            else background_pages
        )
        self.profile_dir = profile_dir
        self._x_navigation_lock = threading.Lock()

    def is_available(self) -> bool:
        status = self.status()
        return status.available

    def open_page(self, url: str, options: BrowserReadOptions) -> BrowserPageSnapshot:
        if self.profile_dir is not None:
            endpoint = (
                _profile_endpoint(self.profile_dir)
                if importlib.util.find_spec("playwright") is not None
                else None
            )
        else:
            endpoint = self.endpoint if self.is_available() else None
        if not endpoint:
            raise BrowserSessionNotAvailable("cdp_browser_session_not_available")
        safe_url = assert_url_safe(url).url
        try:
            return run_sync_browser_operation(
                lambda: self._open_page_sync(safe_url, options, endpoint)
            )
        except Exception as exc:
            raise BrowserSessionNotAvailable(f"cdp_browser_session_failed: {exc}") from exc

    def _open_page_sync(
        self, safe_url: str, options: BrowserReadOptions, endpoint: str
    ) -> BrowserPageSnapshot:
        try:
            from playwright.sync_api import sync_playwright

            with sync_playwright() as playwright:
                browser = playwright.chromium.connect_over_cdp(endpoint)
                is_x_read = is_x_browser_url(safe_url)
                if not browser.contexts:
                    if is_x_read:
                        raise BrowserSessionNotAvailable("x_browser_context_not_available")
                    context = browser.new_context()
                else:
                    context = browser.contexts[0]
                if is_x_read:
                    with self._x_navigation_lock:
                        page = open_x_page(context, safe_url, options)
                        if options.task_scope == "x_thread":
                            from pyaireader.browser_sessions.x_thread import collect_thread_html

                            thread_html = collect_thread_html(page)
                            snapshot = _snapshot(page, safe_url, self.name)
                            snapshot.html = thread_html
                            return snapshot
                        return _snapshot(page, safe_url, self.name)
                page = _open_cdp_page(browser, context, background_pages=self.background_pages)
                try:
                    page.goto(safe_url, wait_until="domcontentloaded", timeout=options.timeout_ms)
                    _wait_for_page(page, options)
                    return _snapshot(page, safe_url, self.name)
                finally:
                    page.close()
        except Exception as exc:
            raise BrowserSessionNotAvailable(str(exc)) from exc

    def status(self) -> BrowserProviderStatus:
        playwright_installed = importlib.util.find_spec("playwright") is not None
        endpoint = self._reachable_endpoint()
        return BrowserProviderStatus(
            name=self.name,
            available=bool(endpoint and playwright_installed),
            details={
                "endpoint": self.endpoint,
                "playwright_installed": playwright_installed,
                "endpoint_reachable": endpoint is not None,
                "background_pages": self.background_pages,
            },
        )

    def _reachable_endpoint(self) -> str | None:
        if self.profile_dir is not None:
            return _profile_endpoint(self.profile_dir)
        return self.endpoint if self.endpoint and _endpoint_reachable(self.endpoint) else None


def _profile_endpoint(profile_dir: Path) -> str | None:
    """Use only the browser instance identified by this profile's devtools marker."""
    try:
        port_text, browser_path = (profile_dir / "DevToolsActivePort").read_text(
            encoding="utf-8"
        ).splitlines()
        port = int(port_text)
        if not 1 <= port <= 65535 or not re.fullmatch(
            r"/devtools/browser/[0-9a-fA-F-]{36}", browser_path
        ):
            return None
        connection = HTTPConnection("127.0.0.1", port, timeout=1)
        try:
            connection.request("GET", "/json/version")
            response = connection.getresponse()
            if response.status != 200:
                return None
            actual = urlsplit(json.loads(response.read(16384))["webSocketDebuggerUrl"])
        finally:
            connection.close()
        if actual.path != browser_path:
            return None
        # Connect to the exact browser ID on loopback, never a URL advertised by the endpoint.
        return f"ws://127.0.0.1:{port}{browser_path}"
    except (OSError, ValueError, KeyError, TypeError, HTTPException):
        return None


def _open_cdp_page(browser, context, *, background_pages: bool):  # noqa: ANN001
    if not background_pages:
        return context.new_page()
    try:
        browser_session = browser.new_browser_cdp_session()
        with context.expect_page() as page_info:
            browser_session.send(
                "Target.createTarget",
                {
                    "url": "about:blank",
                    "background": True,
                },
            )
        return page_info.value
    except Exception as exc:
        raise BrowserSessionNotAvailable(f"cdp_background_target_failed: {exc}") from exc


def _wait_for_page(page, options: BrowserReadOptions) -> None:  # noqa: ANN001
    if options.wait_for_selector:
        page.wait_for_selector(options.wait_for_selector, timeout=options.timeout_ms)
        return
    page.wait_for_selector("body", timeout=options.timeout_ms)
    if options.task_scope:
        _wait_for_visible_text(page, min_length=500, timeout_ms=min(options.timeout_ms, 10_000))


def _wait_for_visible_text(page, *, min_length: int, timeout_ms: int) -> None:  # noqa: ANN001
    deadline = time.monotonic() + timeout_ms / 1000
    while time.monotonic() < deadline:
        try:
            text = page.locator("body").inner_text(timeout=500)
            if len(text or "") >= min_length:
                return
        except Exception:
            pass
        page.wait_for_timeout(250)


def _snapshot(page, url: str, provider: str) -> BrowserPageSnapshot:  # noqa: ANN001
    try:
        visible_text = page.locator("body").inner_text(timeout=1000)
    except Exception:
        visible_text = ""
    return BrowserPageSnapshot(
        url=url,
        final_url=page.url,
        title=page.title() or None,
        visible_text=visible_text,
        html=page.content(),
        captured_at=datetime.now(timezone.utc).isoformat(),
        provider=provider,
        user_session_used=True,
    )


def _endpoint_reachable(endpoint: str | None) -> bool:
    if not endpoint or not endpoint.startswith(("http://", "https://")):
        return False
    try:
        with urlopen(endpoint.rstrip("/") + "/json/version", timeout=1):
            return True
    except Exception:
        return False


def discover_cdp_endpoint(
    preferred_endpoint: str | None = None,
    *,
    dedicated_first: bool = False,
) -> str | None:
    env_endpoint = os.getenv("PYAIREADER_BROWSER_CDP")
    if dedicated_first and preferred_endpoint is None:
        candidates = [
            os.getenv("PYAIREADER_EDGE_CDP_PROFILE_ENDPOINT"),
            DEFAULT_EDGE_CDP_PROFILE_ENDPOINT,
        ]
    else:
        candidates = [preferred_endpoint, env_endpoint, *DEFAULT_CDP_ENDPOINTS]
    seen: set[str] = set()
    for endpoint in candidates:
        if not endpoint or endpoint in seen:
            continue
        seen.add(endpoint)
        if _endpoint_reachable(endpoint):
            return endpoint
    return None


def _env_bool(name: str, *, default: bool) -> bool:
    value = os.getenv(name)
    if value is None:
        return default
    return value.strip().lower() not in {"0", "false", "no", "off"}
