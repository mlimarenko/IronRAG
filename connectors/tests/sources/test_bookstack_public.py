"""Guest polling: exact public BookStack HTML only, no upstream authorization.

These tests drive the real public client through ``httpx.MockTransport`` and
assert the wire shape: no ``/api`` path, no ``Authorization`` header and no
foreign origin. They also prove the fail-closed edges: unknown catalogue/TOC
markup and broken pagination withdraw the census proof, an ambiguous page 404
defers instead of deleting, payloads must be exact 200 responses with positive
BookStack evidence, and guest routing follows the active accepted snapshot.
"""

from __future__ import annotations

import hashlib
from collections.abc import Callable
from pathlib import Path
from unittest.mock import patch

import httpx
import pytest
from pydantic import ValidationError

from ironrag_connector.policy import PushPolicy
from ironrag_connector.routing import PolicyOverrides
from ironrag_connector.source import (
    IncompleteCensusError,
    SourceFetchDeferred,
    SourceFetchMaterialized,
)
from ironrag_connector.sources.bookstack.adapter import BookStackAdapter
from ironrag_connector.sources.bookstack.bookstack import BookStackClient, BookStackError
from ironrag_connector.sources.bookstack.config import BookStackSettings

BASE = "https://docs.example.com"
PAGE_ID = 11
OTHER_PAGE_ID = 12
ATTACHMENT_ID = 7
IMAGE_BYTES = b"\x89PNG guest image"
ATTACHMENT_BYTES = b"%PDF-1.4 guest attachment"


def _settings(tmp_path: Path, **overrides: object) -> BookStackSettings:
    routing = tmp_path / "routing.yaml"
    if not routing.exists():
        routing.write_text(
            """
default:
  library: knowledge/public
""",
            encoding="utf-8",
        )
    data: dict[str, object] = {
        "bookstack_base_url": f"{BASE}/api/",
        "bookstack_guest_polling": True,
        "bookstack_page_format": "html",
        "run_mode": "poll",
        "ironrag_base_url": "https://ironrag.example.com",
        "ironrag_api_token": "token",
        "admin_bearer_token": "admin",
        "routing_config_path": routing,
        "bookstack_min_request_interval_seconds": 0.0,
        "bookstack_retry_max": 0,
    }
    data.update(overrides)
    return BookStackSettings(**data)


CATALOG_PAGE_1 = f"""
<html><body><div id="main-content"><main class="content-wrap mt-m card">
<h1 class="list-heading">Books</h1>
<div class="entity-list compact"></div>
<div class="grid third">
  <a href="{BASE}/books/book-one" class="grid-card"
     data-entity-type="book" data-entity-id="2">
    <h2 class="text-limit-lines-2">Book One</h2>
  </a>
</div>
<nav><a href="{BASE}/books?page=2">Next</a></nav>
</main></div></body></html>
"""

CATALOG_PAGE_2 = f"""
<html><body><div id="main-content"><main class="content-wrap mt-m card">
<h1 class="list-heading">Books</h1>
<div class="entity-list compact"></div>
<div class="grid third">
  <a href="{BASE}/books/book-two" class="grid-card"
     data-entity-type="book" data-entity-id="4">
    <h2 class="text-limit-lines-2">Book Two</h2>
  </a>
</div>
</main></div></body></html>
"""

BOOK_ONE_TOC = f"""
<html><body><div id="main-content"><main class="content-wrap card">
<h1 class="break-text">Book One</h1>
<a href="{BASE}/books/book-one" data-entity-type="book" data-entity-id="2"></a>
<div refs="entity-search@contentView" class="book-content">
  <div class="entity-list book-contents">
    <a href="{BASE}/books/book-one/page/alpha" class="page entity-list-item"
       data-entity-type="page" data-entity-id="{PAGE_ID}">
      <h4 class="entity-list-item-name">Alpha</h4>
    </a>
    <a href="{BASE}/books/book-one/chapter/intro" class="chapter entity-list-item"
       data-entity-type="chapter" data-entity-id="5">
      <h4 class="entity-list-item-name">Intro</h4>
    </a>
    <a href="{BASE}/books/book-one/page/beta" class="page entity-list-item"
       data-entity-type="page" data-entity-id="{OTHER_PAGE_ID}">
      <h4 class="entity-list-item-name">Beta</h4>
    </a>
  </div>
</div>
</main></div></body></html>
"""

BOOK_TWO_TOC = f"""
<html><body><div id="main-content"><main class="content-wrap card">
<h1 class="break-text">Book Two</h1>
<a href="{BASE}/books/book-two" data-entity-type="book" data-entity-id="4"></a>
<div refs="entity-search@contentView" class="book-content">
  <div class="entity-list book-contents">
    <a href="{BASE}/books/book-two/page/gamma" class="page entity-list-item"
       data-entity-type="page" data-entity-id="21">
      <h4 class="entity-list-item-name">Gamma</h4>
    </a>
  </div>
</div>
</main></div></body></html>
"""

PAGE_ALPHA_CONTENT = f"""<div component="page-display" option:page-display:page-id="{PAGE_ID}"
      class="page-content clearfix">
  <h1 class="break-text" id="bkmrk-page-title">Alpha</h1>
  <p>A\u2028B</p>
  <p>Guest page body.</p>
  <img src="../../../uploads/images/guest.png" alt="diagram">
  <img src="/api/pages/{PAGE_ID}">
  <img src="alpha/export/markdown">
  <img src="uploads/images/misleading-relative.png">
  <img src="/uploads/images/%2e%2e/%2e%2e/api/pages/{PAGE_ID}">
</div>"""

PAGE_ALPHA = f"""
<html><body><div id="main-content"><main class="content-wrap card">
{PAGE_ALPHA_CONTENT}
<div id="page-attachments" class="mb-l">
  <div component="attachments-list"><div class="attachment icon-list">
    <a href="{BASE}/attachments/{ATTACHMENT_ID}">
      <div class="label">spec.pdf</div>
    </a>
    <a href="{BASE}/attachments/{ATTACHMENT_ID}?download=true">Download</a>
  </div></div>
</div>
</main></div></body></html>
"""

PAGE_ALPHA_ID_MISMATCH = PAGE_ALPHA.replace(
    f'option:page-display:page-id="{PAGE_ID}"', 'option:page-display:page-id="99"'
)

LOGIN_PAGE = """
<html><body><div class="card"><h1 class="list-heading">Log In</h1>
<form id="login-form" action="/login" method="POST"></form></div></body></html>
"""


def _html(text: str) -> httpx.Response:
    return httpx.Response(200, text=text, headers={"content-type": "text/html; charset=utf-8"})


def _public_handler(
    *,
    catalog_one: str = CATALOG_PAGE_1,
    catalog_two: str = CATALOG_PAGE_2,
    book_one_toc: str = BOOK_ONE_TOC,
    book_two_toc: str = BOOK_TWO_TOC,
    page_alpha: str = PAGE_ALPHA,
    seen: list[httpx.Request] | None = None,
) -> Callable[[httpx.Request], httpx.Response]:
    def handler(request: httpx.Request) -> httpx.Response:
        if seen is not None:
            seen.append(request)
        assert "authorization" not in request.headers
        assert request.url.host == "docs.example.com"
        assert not request.url.path.startswith("/api")

        path = request.url.path
        if path == "/books" and request.url.query == b"":
            return _html(catalog_one)
        if path == "/books" and request.url.query == b"page=2":
            return _html(catalog_two)
        if path == "/books/book-one":
            return _html(book_one_toc)
        if path == "/books/book-two":
            return _html(book_two_toc)
        if path == "/books/book-one/page/alpha":
            return _html(page_alpha)
        if path == "/uploads/images/guest.png":
            return httpx.Response(200, content=IMAGE_BYTES, headers={"content-type": "image/png"})
        if path == f"/attachments/{ATTACHMENT_ID}":
            return httpx.Response(
                200,
                content=ATTACHMENT_BYTES,
                headers={
                    "content-type": "application/pdf",
                    "content-disposition": 'attachment; filename="spec.pdf"',
                },
            )
        return httpx.Response(404, text="not found")

    return handler


def _adapter(
    settings: BookStackSettings,
    handler: Callable[[httpx.Request], httpx.Response],
    *,
    policies: PolicyOverrides | None = None,
) -> tuple[BookStackAdapter, httpx.AsyncClient]:
    client = httpx.AsyncClient(base_url=BASE, transport=httpx.MockTransport(handler))
    real_client = BookStackClient(settings, client=client)
    with patch(
        "ironrag_connector.sources.bookstack.adapter.BookStackClient",
        return_value=real_client,
    ):
        return BookStackAdapter(settings, policies), client


def test_guest_mode_rejects_incompatible_settings(tmp_path: Path) -> None:
    with pytest.raises(ValidationError, match="must not set BOOKSTACK_TOKEN_ID"):
        _settings(tmp_path, bookstack_token_id="id", bookstack_token_secret="secret")
    with pytest.raises(ValidationError, match="requires RUN_MODE=poll"):
        _settings(tmp_path, run_mode="both")
    with pytest.raises(ValidationError, match="PAGE_FORMAT=html"):
        _settings(tmp_path, bookstack_page_format="markdown")
    with pytest.raises(ValidationError, match="webhook signing secrets"):
        _settings(tmp_path, bookstack_webhook_secret="secret")
    with pytest.raises(ValidationError, match="are required unless"):
        _settings(tmp_path, bookstack_guest_polling=False)


@pytest.mark.asyncio
async def test_public_success_requires_the_exact_url(tmp_path: Path) -> None:
    settings = _settings(tmp_path)
    http_client = httpx.AsyncClient(base_url=BASE)
    client = BookStackClient(settings, client=http_client)
    try:
        response = httpx.Response(
            200,
            text="<html></html>",
            headers={"content-type": "text/html"},
            request=httpx.Request("GET", f"{BASE}/books/another-book"),
        )
        with pytest.raises(BookStackError, match="answered from"):
            client._require_public_success(response, "/books/book-one")
    finally:
        await http_client.aclose()


@pytest.mark.asyncio
async def test_public_enumeration_uses_catalogue_pagination_and_stable_ids(
    tmp_path: Path,
) -> None:
    seen: list[httpx.Request] = []
    adapter, client = _adapter(_settings(tmp_path), _public_handler(seen=seen))
    try:
        refs = [ref async for ref in adapter.iter_items()]
    finally:
        await client.aclose()

    assert [ref.external_key for ref in refs] == [
        "bookstack:page:11",
        "bookstack:page:12",
        "bookstack:page:21",
    ]
    alpha = refs[0]
    assert alpha.item_id == "11"
    assert alpha.change_token is None
    assert alpha.dependents_token is None
    assert alpha.routing_facts == {
        "page_id": PAGE_ID,
        "page_slug": "alpha",
        "book": "book-one",
        "name": "Alpha",
        "book_id": 2,
    }
    beta = refs[1]
    assert beta.routing_facts["chapter_id"] == 5
    assert beta.routing_facts["chapter"] == "intro"
    assert refs[2].routing_facts["book"] == "book-two"
    assert any(request.url.query == b"page=2" for request in seen)


@pytest.mark.asyncio
async def test_public_attachment_mime_uses_literal_filename(tmp_path: Path) -> None:
    response = httpx.Response(
        200,
        content=b"bytes",
        headers={
            "content-type": "application/octet-stream",
            "content-disposition": 'attachment; filename="archive:report.pdf?draft"',
        },
    )
    async with httpx.AsyncClient(
        base_url=BASE, transport=httpx.MockTransport(lambda request: response)
    ) as client:
        result = await BookStackClient(_settings(tmp_path), client=client).get_public_attachment(
            "/attachments/7"
        )
    assert result == (b"bytes", "application/octet-stream", "archive:report.pdf?draft")


@pytest.mark.asyncio
async def test_public_fetch_materializes_page_content_images_and_attachments(
    tmp_path: Path,
) -> None:
    seen: list[httpx.Request] = []
    adapter, client = _adapter(_settings(tmp_path), _public_handler(seen=seen))
    try:
        refs = [ref async for ref in adapter.iter_items()]
        result = await adapter.fetch(refs[0])
    finally:
        await client.aclose()

    assert isinstance(result, SourceFetchMaterialized)
    item = result.item
    assert item.ref.external_key == "bookstack:page:11"
    assert item.mime_type == "text/html"
    assert item.file_name == "alpha.html"
    assert item.title == "Alpha"
    assert item.payload.decode() == PAGE_ALPHA_CONTENT
    assert item.document_hint == f"{BASE}/books/book-one/page/alpha"

    kinds = {dependent.ref.kind for dependent in item.dependents}
    assert kinds == {"image", "attachment"}
    image = next(d for d in item.dependents if d.ref.kind == "image")
    assert image.ref.external_key == (
        "bookstack:image:" + hashlib.sha256(IMAGE_BYTES).hexdigest()[:16]
    )
    attachment = next(d for d in item.dependents if d.ref.kind == "attachment")
    assert attachment.ref.external_key == f"bookstack:attachment:{ATTACHMENT_ID}"
    assert attachment.payload == ATTACHMENT_BYTES
    assert attachment.mime_type == "application/pdf"
    assert attachment.file_name == "spec.pdf"

    assert [request.url.path for request in seen] == [
        "/books",
        "/books/book-one",
        "/books",
        "/books/book-two",
        "/books/book-one/page/alpha",
        "/uploads/images/guest.png",
        f"/attachments/{ATTACHMENT_ID}",
    ]


@pytest.mark.asyncio
async def test_unreadable_book_withdraws_census_proof_after_partial_enumeration(
    tmp_path: Path,
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert "authorization" not in request.headers
        if request.url.path == "/books" and request.url.query == b"":
            return _html(CATALOG_PAGE_1)
        if request.url.path == "/books" and request.url.query == b"page=2":
            return _html(CATALOG_PAGE_2)
        if request.url.path == "/books/book-one":
            return _html(BOOK_ONE_TOC)
        if request.url.path == "/books/book-two":
            return httpx.Response(503, text="temporarily unavailable")
        return httpx.Response(404, text="not found")

    adapter, client = _adapter(_settings(tmp_path), handler)
    refs = []
    try:
        with pytest.raises(IncompleteCensusError, match="unreadable book"):
            async for ref in adapter.iter_items():
                refs.append(ref)
    finally:
        await client.aclose()

    assert [ref.external_key for ref in refs] == [
        "bookstack:page:11",
        "bookstack:page:12",
    ], "already proven pages stay enumerated while the census proof is withdrawn"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "catalog_one",
    [
        pytest.param(
            '<html><body><main class="content-wrap card">'
            '<h1 class="list-heading">Books</h1></main></body></html>',
            id="no_entity_list",
        ),
        pytest.param(
            '<html><body><main class="other"><div class="entity-list"></div></main></body></html>',
            id="unexpected_main",
        ),
        pytest.param(
            CATALOG_PAGE_1.replace('data-entity-type="book"', ""), id="unmarked_book_card"
        ),
        pytest.param(CATALOG_PAGE_1.replace('data-entity-id="2"', ""), id="book_card_without_id"),
        pytest.param(CATALOG_PAGE_1.replace("/books/book-one", "/books"), id="malformed_book_url"),
    ],
)
async def test_unknown_catalogue_markup_withdraws_census_proof(
    tmp_path: Path, catalog_one: str
) -> None:
    adapter, client = _adapter(
        _settings(tmp_path),
        _public_handler(catalog_one=catalog_one),
    )
    try:
        with pytest.raises(IncompleteCensusError, match="catalogue unreadable"):
            async for _ in adapter.iter_items():
                pass
    finally:
        await client.aclose()


@pytest.mark.asyncio
async def test_toc_without_expected_container_withdraws_census_proof(
    tmp_path: Path,
) -> None:
    toc = f"""
<html><body><main class="content-wrap card">
<a href="{BASE}/books/book-one/page/alpha" class="page entity-list-item"
   data-entity-type="page" data-entity-id="{PAGE_ID}">
  <h4 class="entity-list-item-name">Alpha</h4>
</a>
</main></body></html>
"""
    adapter, client = _adapter(
        _settings(tmp_path),
        _public_handler(book_one_toc=toc),
    )
    try:
        with pytest.raises(IncompleteCensusError, match="unreadable book"):
            async for _ in adapter.iter_items():
                pass
    finally:
        await client.aclose()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("catalog_one", "catalog_two"),
    [
        pytest.param(
            CATALOG_PAGE_1,
            CATALOG_PAGE_1,
            id="repeated_page",
        ),
        pytest.param(
            CATALOG_PAGE_1,
            CATALOG_PAGE_2.replace(
                f'<a href="{BASE}/books/book-two"', '<a href="' + BASE + '/books/book-one"'
            ),
            id="repeated_book_across_pages",
        ),
        pytest.param(
            CATALOG_PAGE_1,
            '<html><body><main class="content-wrap card">'
            '<div class="entity-list"></div></main></body></html>',
            id="empty_page_before_end",
        ),
    ],
)
async def test_broken_pagination_withdraws_census_proof(
    tmp_path: Path, catalog_one: str, catalog_two: str
) -> None:
    adapter, client = _adapter(
        _settings(tmp_path),
        _public_handler(catalog_one=catalog_one, catalog_two=catalog_two),
    )
    try:
        with pytest.raises(IncompleteCensusError, match="catalogue unreadable"):
            async for _ in adapter.iter_items():
                pass
    finally:
        await client.aclose()


@pytest.mark.asyncio
async def test_pagination_that_skips_a_page_withdraws_census_proof(
    tmp_path: Path,
) -> None:
    skipped = CATALOG_PAGE_1.replace("?page=2", "?page=3")
    adapter, client = _adapter(
        _settings(tmp_path),
        _public_handler(catalog_one=skipped),
    )
    try:
        with pytest.raises(IncompleteCensusError, match="catalogue unreadable"):
            async for _ in adapter.iter_items():
                pass
    finally:
        await client.aclose()


@pytest.mark.asyncio
async def test_login_page_is_never_admitted_as_enumeration(tmp_path: Path) -> None:
    adapter, client = _adapter(
        _settings(tmp_path),
        _public_handler(book_one_toc=LOGIN_PAGE),
    )
    try:
        with pytest.raises(IncompleteCensusError, match="unreadable book"):
            async for _ in adapter.iter_items():
                pass
    finally:
        await client.aclose()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "page_html",
    [
        pytest.param(LOGIN_PAGE, id="login"),
        pytest.param(PAGE_ALPHA_ID_MISMATCH, id="different_page"),
        pytest.param(
            PAGE_ALPHA.replace('class="page-content clearfix"', 'class="content"'),
            id="no_page_content_marker",
        ),
    ],
)
async def test_unproven_public_page_defers_instead_of_materializing(
    tmp_path: Path, page_html: str
) -> None:
    adapter, client = _adapter(
        _settings(tmp_path),
        _public_handler(page_alpha=page_html),
    )
    try:
        ref = await anext(adapter.iter_items())
        result = await adapter.fetch(ref)
    finally:
        await client.aclose()

    assert isinstance(result, SourceFetchDeferred)


@pytest.mark.asyncio
async def test_same_origin_redirect_for_page_defers(tmp_path: Path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/books" and request.url.query == b"":
            return _html(CATALOG_PAGE_1)
        if request.url.path == "/books" and request.url.query == b"page=2":
            return _html(CATALOG_PAGE_2)
        if request.url.path == "/books/book-one":
            return _html(BOOK_ONE_TOC)
        if request.url.path == "/books/book-one/page/alpha":
            return httpx.Response(302, headers={"location": "/books/book-one/page/other"})
        return httpx.Response(404, text="not found")

    adapter, client = _adapter(_settings(tmp_path), handler)
    try:
        ref = await anext(adapter.iter_items())
        result = await adapter.fetch(ref)
    finally:
        await client.aclose()

    assert isinstance(result, SourceFetchDeferred)


@pytest.mark.asyncio
async def test_redirected_attachment_defers_the_whole_page(tmp_path: Path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/books" and request.url.query == b"":
            return _html(CATALOG_PAGE_1)
        if request.url.path == "/books" and request.url.query == b"page=2":
            return _html(CATALOG_PAGE_2)
        if request.url.path == "/books/book-one":
            return _html(BOOK_ONE_TOC)
        if request.url.path == "/books/book-one/page/alpha":
            return _html(PAGE_ALPHA)
        if request.url.path == f"/attachments/{ATTACHMENT_ID}":
            return httpx.Response(
                302, headers={"location": f"/attachments/{ATTACHMENT_ID}/download"}
            )
        return httpx.Response(404, text="not found")

    adapter, client = _adapter(_settings(tmp_path), handler)
    try:
        ref = await anext(adapter.iter_items())
        result = await adapter.fetch(ref)
    finally:
        await client.aclose()

    assert isinstance(result, SourceFetchDeferred)


@pytest.mark.asyncio
async def test_listed_page_404_defers_instead_of_deleting(tmp_path: Path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/books" and request.url.query == b"":
            return _html(CATALOG_PAGE_1)
        if request.url.path == "/books" and request.url.query == b"page=2":
            return _html(CATALOG_PAGE_2)
        if request.url.path == "/books/book-one":
            return _html(BOOK_ONE_TOC)
        if request.url.path == "/books/book-one/page/alpha":
            return httpx.Response(404, text="not found")
        return httpx.Response(404, text="not found")

    adapter, client = _adapter(_settings(tmp_path), handler)
    try:
        ref = await anext(adapter.iter_items())
        result = await adapter.fetch(ref)
    finally:
        await client.aclose()

    assert isinstance(result, SourceFetchDeferred)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "attachment_response",
    [
        pytest.param(httpx.Response(204), id="no_content"),
        pytest.param(
            httpx.Response(
                200,
                content=b"",
                headers={
                    "content-type": "application/pdf",
                    "content-disposition": 'attachment; filename="spec.pdf"',
                },
            ),
            id="empty_listed_payload",
        ),
        pytest.param(
            httpx.Response(
                200,
                json={"error": "not a file"},
                headers={"content-type": "application/json"},
            ),
            id="json_error_without_disposition",
        ),
        pytest.param(
            httpx.Response(
                200,
                json={"error": "not a file"},
                headers={"content-disposition": 'inline; filename="attachment.json"'},
            ),
            id="inline_json_error_with_attachment_in_filename",
        ),
    ],
)
async def test_unproven_attachment_defers_the_whole_page(
    tmp_path: Path, attachment_response: httpx.Response
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/books" and request.url.query == b"":
            return _html(CATALOG_PAGE_1)
        if request.url.path == "/books" and request.url.query == b"page=2":
            return _html(CATALOG_PAGE_2)
        if request.url.path == "/books/book-one":
            return _html(BOOK_ONE_TOC)
        if request.url.path == "/books/book-one/page/alpha":
            return _html(PAGE_ALPHA)
        if request.url.path == f"/attachments/{ATTACHMENT_ID}":
            return attachment_response
        return httpx.Response(404, text="not found")

    adapter, client = _adapter(_settings(tmp_path), handler)
    try:
        ref = await anext(adapter.iter_items())
        result = await adapter.fetch(ref)
    finally:
        await client.aclose()

    assert isinstance(result, SourceFetchDeferred)


@pytest.mark.asyncio
async def test_login_page_as_attachment_defers_the_whole_page(tmp_path: Path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/books" and request.url.query == b"":
            return _html(CATALOG_PAGE_1)
        if request.url.path == "/books" and request.url.query == b"page=2":
            return _html(CATALOG_PAGE_2)
        if request.url.path == "/books/book-one":
            return _html(BOOK_ONE_TOC)
        if request.url.path == "/books/book-one/page/alpha":
            return _html(PAGE_ALPHA)
        if request.url.path == f"/attachments/{ATTACHMENT_ID}":
            return httpx.Response(
                200,
                text=LOGIN_PAGE,
                headers={
                    "content-type": "text/html",
                    "content-disposition": 'attachment; filename="login.html"',
                },
            )
        return httpx.Response(404, text="not found")

    adapter, client = _adapter(_settings(tmp_path), handler)
    try:
        ref = await anext(adapter.iter_items())
        result = await adapter.fetch(ref)
    finally:
        await client.aclose()

    assert isinstance(result, SourceFetchDeferred)


@pytest.mark.asyncio
async def test_non_image_payload_defers_the_whole_page(tmp_path: Path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/books" and request.url.query == b"":
            return _html(CATALOG_PAGE_1)
        if request.url.path == "/books" and request.url.query == b"page=2":
            return _html(CATALOG_PAGE_2)
        if request.url.path == "/books/book-one":
            return _html(BOOK_ONE_TOC)
        if request.url.path == "/books/book-one/page/alpha":
            return _html(PAGE_ALPHA)
        if request.url.path == "/uploads/images/guest.png":
            return _html(LOGIN_PAGE)
        return httpx.Response(404, text="not found")

    adapter, client = _adapter(_settings(tmp_path), handler)
    try:
        ref = await anext(adapter.iter_items())
        result = await adapter.fetch(ref)
    finally:
        await client.aclose()

    assert isinstance(result, SourceFetchDeferred)


@pytest.mark.asyncio
async def test_foreign_book_link_is_not_admitted(tmp_path: Path) -> None:
    foreign = CATALOG_PAGE_1.replace(
        f"{BASE}/books/book-one", "https://evil.example/books/book-one"
    )
    adapter, client = _adapter(
        _settings(tmp_path),
        _public_handler(catalog_one=foreign),
    )
    try:
        with pytest.raises(IncompleteCensusError, match="catalogue unreadable"):
            async for _ in adapter.iter_items():
                pass
    finally:
        await client.aclose()


@pytest.mark.asyncio
async def test_guest_routing_uses_active_snapshot_not_a_latched_file(
    tmp_path: Path,
) -> None:
    policies = PolicyOverrides(
        default=PushPolicy(),
        by_kind={},
        routing_match_keys=frozenset({"shelf"}),
    )
    adapter, client = _adapter(
        _settings(tmp_path),
        _public_handler(),
        policies=policies,
    )
    try:
        with pytest.raises(IncompleteCensusError, match="cannot provide routing keys: shelf"):
            async for _ in adapter.iter_items():
                pass

        # This is what RoutingReloader does after a fully accepted reload.
        policies.routing_match_keys = frozenset({"book"})
        refs = [ref async for ref in adapter.iter_items()]
    finally:
        await client.aclose()

    assert [ref.external_key for ref in refs] == [
        "bookstack:page:11",
        "bookstack:page:12",
        "bookstack:page:21",
    ]
