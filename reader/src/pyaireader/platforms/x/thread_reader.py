from __future__ import annotations

import re
from dataclasses import dataclass
from urllib.parse import quote_plus, urljoin, urlparse

from bs4 import BeautifulSoup

from pyaireader.extractors import ExtractedText
from pyaireader.models import EvidenceSnippet
from pyaireader.reader.traces import sha256_text
from pyaireader.processors import extract_dates, extract_entities, extract_numbers
from pyaireader.finance import extract_financial_events
from pyaireader.platforms.base import PlatformContext
from pyaireader.platforms.x.request_guard import (
    XRequestGuardBlocked, x_browser_error_code, x_session_stop_reason,
)


@dataclass(frozen=True)
class ThreadPost:
    url: str
    author: str
    text: str
    published_at: str | None


def extract_thread_posts(document: str, author: str, root_id: str) -> list[ThreadPost]:
    soup = BeautifulSoup(document, "lxml")
    posts: dict[str, ThreadPost] = {}
    for card in soup.select('article[data-testid="tweet"]'):
        for quote in card.select('[data-testid="quoteTweet"], div[role="link"]'):
            quote.decompose()
        timestamp = card.select_one("a[href] time")
        if timestamp is None:
            continue
        link = timestamp.find_parent("a")
        path = urlparse(urljoin("https://x.com", link.get("href", ""))).path
        match = re.fullmatch(r"/([A-Za-z0-9_]+)/status/(\d+)", path)
        if not match or match[1].lower() != author.lower() or int(match[2]) < int(root_id):
            continue
        body = card.select_one('[data-testid="tweetText"]')
        if body is None:
            continue
        text = body.get_text("\n", strip=True)
        if not text:
            continue
        for anchor in body.select("a[href]"):
            href = anchor.get("href", "")
            if href.startswith("https://") and href not in text:
                text += "\n" + href
        posts[match[2]] = ThreadPost(
            url="https://x.com" + path, author="@" + match[1], text=text,
            published_at=timestamp.get("datetime"),
        )
    return [posts[key] for key in sorted(posts, key=int)]


def read_x_thread(context: PlatformContext):
    def failure(code: str, message: str):
        return context.build_failure_result(
            context.normalized_url, "x_thread_authenticated", code, [code], message,
            "resolve_the_browser_access_issue_or_provide_thread_text",
        )

    if context.request.auth_strategy == "anonymous" or context.fetch_user_session_url is None:
        return failure("browser_session_required", "X thread reading requires a user browser session.")
    match = re.fullmatch(r"/([A-Za-z0-9_]+)/status/(\d+)/?", urlparse(context.normalized_url).path)
    if not match:
        return failure("x_thread_invalid_url", "Provide an author/status URL for the root post.")
    author, root_id = match.groups()
    query = f"from:{author} conversation_id:{root_id}"
    search_url = "https://x.com/search?q=" + quote_plus(query) + "&src=typed_query&f=live"
    try:
        response = context.fetch_user_session_url(search_url, "x_thread")
    except XRequestGuardBlocked as exc:
        return failure("x_safety_cooldown", str(exc))
    except Exception as exc:
        return failure(x_browser_error_code(exc) or "browser_session_not_available", str(exc))
    stop = x_session_stop_reason(response)
    if stop:
        return failure("x_access_blocked", "The browser displayed an access challenge: " + stop)
    posts = extract_thread_posts(response.text, author, root_id)
    if not posts or posts[0].url.rsplit("/", 1)[-1] != root_id:
        return failure("x_thread_root_not_found", "The bounded search did not include the root post; the thread is incomplete.")
    root = posts[0]
    text = "\n\n".join(
        f"{post.url}\n{post.published_at or ''}\n{post.text}" for post in posts
    )
    extracted = ExtractedText(
        title=root.text.splitlines()[0], clean_text=text, extractor="x_thread_authenticated",
        source="X", author=root.author, published_at_raw=root.published_at,
        primary_text=root.text,
    )
    result = context.build_success_result(response, extracted)
    result.final_url = context.normalized_url
    result.evidence = [
        EvidenceSnippet(
            id=f"ev_{index:03d}", text=post.text, source_url=post.url,
            reason="x_thread_post", quote_hash=sha256_text(post.text), paragraph_index=index - 1,
        ) for index, post in enumerate(posts[:context.request.max_evidence_items], 1)
    ]
    paragraphs = [post.text for post in posts]
    result.numbers = extract_numbers(paragraphs, result.evidence, limit=context.request.max_number_mentions)
    result.dates = extract_dates(paragraphs, result.evidence, limit=context.request.max_date_mentions)
    result.entities = extract_entities(paragraphs, result.evidence, limit=context.request.max_entity_items)
    result.financial_events = extract_financial_events(result.evidence, result.entities)
    result.key_points = [post.text for post in posts[:context.request.max_evidence_items]]
    # Search indexing and collapsed replies cannot prove that every reply was returned.
    flag = "x_thread_completeness_unverified"
    context.trace.problem_flags.append(flag)
    if result.quality:
        result.quality.flags.append(flag)
        result.quality.metrics["thread_post_count"] = len(posts)
        result.quality.metrics["evidence_count"] = len(result.evidence)
    rendered = BeautifulSoup(response.text, "lxml").get_text(" ", strip=True)
    if "翻译自" in rendered or "Translated from" in rendered:
        context.trace.problem_flags.append("x_rendered_translation")
        if result.quality:
            result.quality.flags.append("x_rendered_translation")
    return result
