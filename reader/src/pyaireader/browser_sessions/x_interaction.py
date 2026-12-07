from __future__ import annotations

import random
import re
import time
from urllib.parse import parse_qs, urljoin, urlparse

from pyaireader.browser_sessions.base import BrowserReadOptions, BrowserSessionNotAvailable
from pyaireader.platforms.x.request_guard import x_visible_stop_reason
from pyaireader.platforms.x.urls import X_HOSTS


_ARTICLE_CONTROL_TEXT = {
    "read article",
    "阅读文章",
    "查看文章",
}
_SEARCH_LATEST_LABELS = {
    "latest",
    "最新",
    "最新内容",
    "最新帖子",
}
_SEARCH_SELECTORS = (
    '[data-testid="SearchBox_Search_Input"]',
    'input[aria-label*="Search"]',
    'input[placeholder*="Search"]',
    'input[aria-label*="搜索"]',
    'input[placeholder*="搜索"]',
)


def is_x_browser_url(url: str | None) -> bool:
    if not url:
        return False
    return (urlparse(url).hostname or "").lower() in X_HOSTS


def open_x_page(context, safe_url: str, options: BrowserReadOptions):  # noqa: ANN001
    """Reuse one already-open X page and perform only visible UI navigation."""
    pages = list(getattr(context, "pages", []) or [])
    x_pages = [page for page in pages if is_x_browser_url(_page_url(page))]
    if len(x_pages) > 1:
        raise BrowserSessionNotAvailable("x_single_page_required")
    if x_pages:
        page = x_pages[0]
    else:
        blank_pages = [page for page in pages if _is_blank_url(_page_url(page))]
        if len(blank_pages) > 1:
            raise BrowserSessionNotAvailable("x_single_page_required")
        if not blank_pages:
            raise BrowserSessionNotAvailable("x_existing_page_not_available")
        page = blank_pages[0]

    _navigate_x_page(page, safe_url, options)
    return page


def _navigate_x_page(page, safe_url: str, options: BrowserReadOptions) -> None:  # noqa: ANN001
    pacer = _XActionPacer()
    _raise_if_x_visible_stop(page)
    current_url = _page_url(page)
    if _is_blank_url(current_url):
        page.goto(safe_url, wait_until="domcontentloaded", timeout=options.timeout_ms)
        _wait_after_navigation(page)
        if not _same_x_document(_page_url(page), safe_url):
            raise BrowserSessionNotAvailable("x_target_not_reached")
    elif not is_x_browser_url(current_url):
        raise BrowserSessionNotAvailable("x_navigation_requires_existing_x_page")
    elif not _same_x_document(current_url, safe_url):
        _navigate_from_visible_ui(page, safe_url, options, pacer=pacer)
        if not _same_x_document(_page_url(page), safe_url):
            raise BrowserSessionNotAvailable("x_target_not_reached")

    _raise_if_x_visible_stop(page)
    target_kind = _target_kind(safe_url)
    if target_kind == "article":
        _wait_for_article_content(page, options, safe_url)
        return

    _wait_for_page(page, options)
    if target_kind == "status" and _click_article_control(page, safe_url, pacer=pacer):
        _wait_for_article_content(page, options, safe_url)
    _raise_if_x_visible_stop(page)


def _navigate_from_visible_ui(
    page,
    safe_url: str,
    options: BrowserReadOptions,
    *,
    pacer: "_XActionPacer",
) -> None:  # noqa: ANN001
    target = _find_target_link(page, safe_url)
    if target is not None:
        _human_click(page, target, pacer=pacer)
        _wait_after_navigation(page)
        return

    search_input = _find_visible_locator(page, _SEARCH_SELECTORS)
    if search_input is None:
        raise BrowserSessionNotAvailable("x_visible_navigation_unavailable")
    _human_click(page, search_input, pacer=pacer)
    _raise_if_x_visible_stop(page)
    _human_type(page, _search_query_for_url(safe_url), pacer=pacer)
    page.keyboard.press("Enter")
    pacer.record(page)
    _wait_after_navigation(page)

    deadline = time.monotonic() + min(options.timeout_ms, 10_000) / 1000
    latest_tab_clicked = False
    while time.monotonic() < deadline:
        _raise_if_x_visible_stop(page)
        if _is_search_url(safe_url):
            current_url = _page_url(page)
            if _search_query_matches(current_url, safe_url):
                if _same_x_document(current_url, safe_url):
                    return
                if not latest_tab_clicked:
                    latest_tab = _find_latest_tab(page, safe_url)
                    if latest_tab is not None:
                        _human_click(page, latest_tab, pacer=pacer)
                        _wait_after_navigation(page)
                        latest_tab_clicked = True
                        if _same_x_document(_page_url(page), safe_url):
                            return
                        continue
        else:
            target = _find_target_link(page, safe_url)
            if target is not None:
                _human_click(page, target, pacer=pacer)
                _wait_after_navigation(page)
                return
        if _same_x_document(_page_url(page), safe_url):
            return
        page.wait_for_timeout(250)
    if _same_x_document(_page_url(page), safe_url):
        return
    if _is_search_url(safe_url):
        raise BrowserSessionNotAvailable("x_search_latest_tab_not_visible")
    raise BrowserSessionNotAvailable("x_target_link_not_visible")


def _click_article_control(page, target_url: str, *, pacer: "_XActionPacer") -> bool:  # noqa: ANN001
    container = _find_target_post_container(page, target_url)
    if container is None:
        return False

    article_link = _find_visible_locator(container, ['a[href*="/i/article/"]'])
    if article_link is not None:
        _human_click(page, article_link, pacer=pacer)
        _wait_after_navigation(page)
        return True

    for selector in (
        'text="Read article"',
        'text="阅读文章"',
        'text="查看文章"',
    ):
        article_control = _find_visible_locator(container, [selector])
        if article_control is not None:
            _human_click(page, article_control, pacer=pacer)
            _wait_after_navigation(page)
            return True

    controls = container.locator("a,button,[role='button']")
    for locator in _iter_locators(controls):
        label = _locator_text(locator)
        if label and _is_article_control_text(label) and _is_visible(locator):
            _human_click(page, locator, pacer=pacer)
            _wait_after_navigation(page)
            return True
    return False


def _find_target_link(page, target_url: str):  # noqa: ANN001
    target_identifier = _target_identifier(target_url)
    if target_identifier is None:
        return None
    links = page.locator("a[href]")
    for locator in _iter_locators(links):
        href = _safe_get_attribute(locator, "href")
        if not href:
            continue
        absolute = urljoin(_page_url(page), href)
        parsed = urlparse(absolute)
        if (parsed.hostname or "").lower() not in X_HOSTS:
            continue
        if _target_identifier(absolute) == target_identifier and _is_visible(locator):
            return locator
    return None


def _find_latest_tab(page, target_url: str):  # noqa: ANN001
    target_query = _search_query(target_url)
    if target_query == "":
        return None

    for selector in (
        "a[href]",
        "a,button,[role='tab'],[role='link']",
    ):
        for locator in _iter_locators(page.locator(selector)):
            if not _is_visible(locator):
                continue
            label = _locator_text(locator)
            href = _safe_get_attribute(locator, "href")
            if href:
                absolute = urljoin(_page_url(page), href)
                if not _is_search_url(absolute):
                    continue
                query = _search_query(absolute)
                search_filter = _search_filter(absolute)
                if query != target_query or search_filter.lower() != "live":
                    continue
            if _is_latest_tab_label(label):
                return locator
    return None


def _find_target_post_container(page, target_url: str):  # noqa: ANN001
    target_identifier = _target_identifier(target_url)
    if not target_identifier or target_identifier[0] != "status":
        return None
    for selector in (
        'article[data-testid="tweet"]',
        "article",
        "[role='article']",
    ):
        containers = page.locator(selector)
        for container in _iter_locators(containers):
            if not _is_visible(container):
                continue
            try:
                links = container.locator("a[href]")
            except Exception:
                continue
            for locator in _iter_locators(links):
                href = _safe_get_attribute(locator, "href")
                if not href:
                    continue
                absolute = urljoin(_page_url(page), href)
                if _target_identifier(absolute) == target_identifier:
                    return container
    return None


def _find_visible_locator(page, selectors: tuple[str, ...] | list[str]):  # noqa: ANN001
    for selector in selectors:
        for locator in _iter_locators(page.locator(selector)):
            if _is_visible(locator):
                return locator
    return None


def _iter_locators(locator):  # noqa: ANN001
    try:
        count = locator.count()
    except Exception:
        count = 0
    for index in range(count):
        yield locator.nth(index)


def _human_click(page, locator, *, pacer: "_XActionPacer") -> None:  # noqa: ANN001
    try:
        box = locator.bounding_box()
    except Exception as exc:
        raise BrowserSessionNotAvailable("x_click_target_not_measurable") from exc
    if not box:
        raise BrowserSessionNotAvailable("x_click_target_not_visible")

    target_x = float(box["x"]) + float(box["width"]) / 2
    target_y = float(box["y"]) + float(box["height"]) / 2
    start_x, start_y = _cursor_start(page)
    control_1 = (
        start_x + (target_x - start_x) * random.uniform(0.2, 0.4),
        start_y + (target_y - start_y) * random.uniform(0.1, 0.5),
    )
    control_2 = (
        start_x + (target_x - start_x) * random.uniform(0.6, 0.8),
        start_y + (target_y - start_y) * random.uniform(0.5, 0.9),
    )
    steps = random.randint(24, 60)
    duration_ms = random.uniform(450, 1100)
    for step in range(1, steps + 1):
        t = step / steps
        x = _bezier(start_x, control_1[0], control_2[0], target_x, t)
        y = _bezier(start_y, control_1[1], control_2[1], target_y, t)
        jitter = random.uniform(-3, 3)
        page.mouse.move(round(x + jitter), round(y + jitter))
        page.wait_for_timeout(max(1, round(duration_ms / steps + random.uniform(-2, 2))))
    page.wait_for_timeout(random.randint(300, 900))
    page.mouse.down()
    page.wait_for_timeout(random.randint(70, 180))
    page.mouse.up()
    pacer.record(page)


def _human_type(page, value: str, *, pacer: "_XActionPacer") -> None:  # noqa: ANN001
    page.keyboard.press("Control+A")
    page.keyboard.press("Backspace")
    for char in value:
        page.keyboard.type(char)
        page.wait_for_timeout(random.randint(45, 140))
    pacer.record(page)


def _wait_after_navigation(page) -> None:  # noqa: ANN001
    page.wait_for_timeout(random.randint(1800, 5500))
    _raise_if_x_visible_stop(page)


def _wait_for_page(page, options: BrowserReadOptions) -> None:  # noqa: ANN001
    if options.wait_for_selector:
        page.wait_for_selector(options.wait_for_selector, timeout=options.timeout_ms)
        _raise_if_x_visible_stop(page)
        return
    page.wait_for_selector("body", timeout=options.timeout_ms)
    _raise_if_x_visible_stop(page)


def _wait_for_article_content(page, options: BrowserReadOptions, target_url: str) -> None:  # noqa: ANN001
    deadline = time.monotonic() + min(options.timeout_ms, 10_000) / 1000
    previous: str | None = None
    stable_samples = 0
    while time.monotonic() < deadline:
        _raise_if_x_visible_stop(page)
        sample = _longest_visible_article_text(page, target_url)
        if len(sample) >= 120:
            normalized = " ".join(sample.split())
            if normalized == previous:
                stable_samples += 1
            else:
                previous = normalized
                stable_samples = 1
            if stable_samples >= 3:
                return
        page.wait_for_timeout(300)
    raise BrowserSessionNotAvailable("x_article_content_not_stable")


def _longest_visible_article_text(page, target_url: str) -> str:  # noqa: ANN001
    target_container = _find_target_post_container(page, target_url)
    if target_container is not None:
        return _locator_text(target_container)

    longest = ""
    for selector in (
        '[data-testid="articleContent"]',
        '[data-testid="longformContent"]',
        "article",
        "[role='article']",
    ):
        for locator in _iter_locators(page.locator(selector)):
            if not _is_visible(locator):
                continue
            text = _locator_text(locator)
            if len(text) > len(longest):
                longest = text
    if _target_kind(target_url) == "article":
        page_title = _page_title(page)
        if page_title:
            for locator in _iter_locators(page.locator("main")):
                if not _is_visible(locator):
                    continue
                text = _locator_text(locator)
                if page_title in text and len(text) > len(longest):
                    longest = text
    return longest


def _raise_if_x_visible_stop(page) -> None:  # noqa: ANN001
    reason = x_visible_stop_reason(_page_url(page), _visible_body_text(page))
    if reason == "login":
        raise BrowserSessionNotAvailable("x_login_required")
    if reason == "captcha":
        raise BrowserSessionNotAvailable("x_captcha_required")
    if reason == "forbidden":
        raise BrowserSessionNotAvailable("x_forbidden")
    if reason == "rate_limit":
        raise BrowserSessionNotAvailable("x_safety_cooldown")


def _visible_body_text(page) -> str:  # noqa: ANN001
    try:
        return page.locator("body").inner_text(timeout=500) or ""
    except Exception:
        return ""


def _page_title(page) -> str:  # noqa: ANN001
    try:
        title = (page.title() or "").strip()
    except Exception:
        return ""
    if title.endswith(" / X"):
        title = title[:-4].strip()
    if title.startswith(("\"", "“")) and title.endswith(("\"", "”")):
        title = title[1:-1].strip()
    return title if len(title) >= 8 and title.lower() != "x" else ""


def _cursor_start(page) -> tuple[float, float]:  # noqa: ANN001
    viewport = getattr(page, "viewport_size", None)
    if isinstance(viewport, dict):
        return float(viewport.get("width", 100)) / 2, float(viewport.get("height", 100)) / 2
    return 0.0, 0.0


def _bezier(p0: float, p1: float, p2: float, p3: float, t: float) -> float:
    return (
        (1 - t) ** 3 * p0
        + 3 * (1 - t) ** 2 * t * p1
        + 3 * (1 - t) * t**2 * p2
        + t**3 * p3
    )


def _search_query_for_url(url: str) -> str:
    if _is_search_url(url):
        query = parse_qs(urlparse(url).query, keep_blank_values=True).get("q", [""])[0]
        return query
    return url


def _same_x_document(left: str, right: str) -> bool:
    if not is_x_browser_url(left) or not is_x_browser_url(right):
        return False
    if _is_search_url(left) or _is_search_url(right):
        if not (_is_search_url(left) and _is_search_url(right)):
            return False
        return (
            _search_query_matches(left, right)
            and _search_filter(left).lower() == _search_filter(right).lower()
        )
    left_identifier = _target_identifier(left)
    right_identifier = _target_identifier(right)
    if left_identifier or right_identifier:
        return left_identifier is not None and left_identifier == right_identifier
    return urlparse(left).path.rstrip("/") == urlparse(right).path.rstrip("/")


def _target_identifier(url: str) -> tuple[str, str] | None:
    path = urlparse(url).path.rstrip("/")
    article = re.search(r"^/i/article/(\d+)$", path)
    if article:
        return "article", article.group(1)
    status = re.search(r"^/(?:[^/]+/)?status/(\d+)$", path)
    if status:
        return "status", status.group(1)
    web_status = re.search(r"^/i/web/status/(\d+)$", path)
    if web_status:
        return "status", web_status.group(1)
    return None


def _target_kind(url: str) -> str | None:
    identifier = _target_identifier(url)
    return identifier[0] if identifier else None


def _is_search_url(url: str) -> bool:
    return urlparse(url).path.rstrip("/") == "/search"


def _search_query(url: str) -> str:
    values = parse_qs(urlparse(url).query, keep_blank_values=True)
    return _first_query_value(values, "q")


def _search_filter(url: str) -> str:
    values = parse_qs(urlparse(url).query, keep_blank_values=True)
    return _first_query_value(values, "f")


def _search_query_matches(left: str, right: str) -> bool:
    return _is_search_url(left) and _is_search_url(right) and _search_query(left) == _search_query(right)


def _first_query_value(values: dict[str, list[str]], key: str) -> str:
    return (values.get(key) or [""])[0].strip()


class _XActionPacer:
    def __init__(self) -> None:
        self.action_count = 0
        self.next_break = random.randint(3, 5)

    def record(self, page) -> None:  # noqa: ANN001
        self.action_count += 1
        if self.action_count < self.next_break:
            return
        page.wait_for_timeout(random.randint(4_000, 12_000))
        self.action_count = 0
        self.next_break = random.randint(3, 5)


def _is_article_document(url: str) -> bool:
    return "/i/article/" in urlparse(url).path


def _is_blank_url(url: str) -> bool:
    return not url or url in {
        "about:blank",
        "about:blank#",
        "chrome://newtab/",
        "edge://newtab/",
    }


def _page_url(page) -> str:  # noqa: ANN001
    try:
        return str(page.url or "")
    except Exception:
        return ""


def _is_visible(locator) -> bool:  # noqa: ANN001
    try:
        return bool(locator.is_visible())
    except Exception:
        return False


def _safe_get_attribute(locator, name: str) -> str | None:  # noqa: ANN001
    try:
        value = locator.get_attribute(name)
    except Exception:
        return None
    return str(value) if value else None


def _locator_text(locator) -> str:
    try:
        return " ".join((locator.inner_text(timeout=500) or "").split())
    except Exception:
        return ""


def _is_article_control_text(label: str) -> bool:
    normalized = " ".join(label.split()).lower()
    return normalized in _ARTICLE_CONTROL_TEXT or "read article" in normalized


def _is_latest_tab_label(label: str) -> bool:
    normalized = " ".join(label.split()).casefold()
    return normalized in _SEARCH_LATEST_LABELS or normalized.startswith(("latest ", "最新"))
