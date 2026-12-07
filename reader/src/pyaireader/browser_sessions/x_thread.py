from __future__ import annotations

from html import escape

from pyaireader.browser_sessions.x_interaction import (
    _raise_if_x_visible_stop, _wait_after_navigation,
)
from pyaireader.platforms.x.request_guard import XRequestGuard


def collect_thread_html(page) -> str:  # noqa: ANN001
    guard = XRequestGuard()
    guard.wait()
    page.keyboard.press("Control+Home")
    _wait_after_navigation(page)
    cards: dict[str, str] = {}
    unchanged = 0
    for step in range(16):
        _raise_if_x_visible_stop(page)
        before = len(cards)
        for card in page.locator('article[data-testid="tweet"]').all():
            timestamp = card.locator("a[href]:has(time)").first
            if timestamp.count() == 0:
                continue
            key = timestamp.get_attribute("href")
            if key:
                cards[key] = card.evaluate("element => element.outerHTML")
        unchanged = unchanged + 1 if len(cards) == before else 0
        if unchanged >= 3 or step == 15:
            break
        guard.wait()
        page.mouse.wheel(0, 650)
        _wait_after_navigation(page)
    return "<html><head><title>" + escape(page.title()) + "</title></head><body>" + "\n".join(cards.values()) + "</body></html>"
