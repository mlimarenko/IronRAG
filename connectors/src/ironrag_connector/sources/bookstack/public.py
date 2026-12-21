"""Parse the public BookStack HTML surfaces used by guest polling.

The connector's authenticated mode reads the REST API. A BookStack instance
that exposes documentation anonymously has no API surface for guests, so the
same adapter can poll the rendered public site instead: the ``/books``
catalogue, each book's table of contents and the exact public page HTML. Only
the positively identified ``page-display`` subtree is materialized, never the
surrounding site shell; the same read supplies page identity and its public
image/attachment links.

These parsers are deliberately strict. A page that does not look like the
expected BookStack surface is an error, never an empty successful listing: an
HTML layout change must withdraw the census proof and let the framework skip
reaping instead of treating every page as deleted. Links are admitted only
when they stay on the configured origin, and only BookStack's own entity
markers identify a book, chapter, page or attachment.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from html.parser import HTMLParser
from urllib.parse import SplitResult, parse_qs, unquote, urljoin, urlsplit

from ironrag_connector.download_policy import DownloadPolicyError, Origin

_VOID_TAGS = {
    "area",
    "base",
    "br",
    "col",
    "embed",
    "hr",
    "img",
    "input",
    "link",
    "meta",
    "param",
    "source",
    "track",
    "wbr",
}

_ATTACHMENT_SECTION_IDS = {"page-attachments", "attachments"}
_IMAGE_PATH_PREFIX = "/uploads/images/"
_DIV_END = re.compile(r"</div\s*>", re.IGNORECASE | re.ASCII)


class PublicHtmlError(ValueError):
    """A public BookStack page does not carry the expected structure."""


@dataclass(frozen=True, slots=True)
class PublicBookLink:
    book_id: int
    slug: str
    name: str | None
    path: str


@dataclass(frozen=True, slots=True)
class PublicPageLink:
    page_id: int
    slug: str
    name: str | None
    path: str
    chapter_id: int | None
    chapter_slug: str | None


@dataclass(frozen=True, slots=True)
class PublicBookToc:
    book_id: int | None
    book_slug: str
    pages: tuple[PublicPageLink, ...]


@dataclass(frozen=True, slots=True)
class PublicAttachmentLink:
    attachment_id: int
    name: str
    path: str


@dataclass(frozen=True, slots=True)
class PublicPageDocument:
    page_id: int
    title: str | None
    content_html: str
    images: tuple[str, ...]
    attachments: tuple[PublicAttachmentLink, ...]


@dataclass(frozen=True, slots=True)
class PublicBookCatalog:
    books: tuple[PublicBookLink, ...]
    next_page: int | None


@dataclass(slots=True)
class _OpenAnchor:
    attrs: dict[str, str]
    href: str | None
    text_parts: list[str]
    name_parts: list[str]
    name_depth: int | None
    inside_attachments: bool
    inside_main: bool
    inside_catalogue_listing: bool
    inside_book_contents: bool


@dataclass(frozen=True, slots=True)
class _Anchor:
    attrs: dict[str, str]
    href: str | None
    text: str
    name: str | None
    inside_attachments: bool
    inside_main: bool
    inside_catalogue_listing: bool
    inside_book_contents: bool


class _DocumentParser(HTMLParser):
    def __init__(self, html: str) -> None:
        super().__init__(convert_charrefs=True)
        self.anchors: list[_Anchor] = []
        self.saw_main = False
        self.main_classes: set[str] = set()
        self.saw_entity_list = False
        self.saw_catalogue_listing = False
        self.saw_book_content = False
        self.saw_book_contents = False
        self.saw_page_content_class = False
        self.page_id: int | None = None
        self.title: str | None = None
        self.page_content_html: str | None = None
        self.image_srcs: list[str] = []

        self._html = html
        self._line_starts = _line_starts(html)
        self._stack: list[tuple[str, dict[str, str]]] = []
        self._open_anchors: list[_OpenAnchor] = []
        self._h1_depth: int | None = None
        self._h1_parts: list[str] = []
        self._title_depth: int | None = None
        self._title_parts: list[str] = []
        self._page_display_start: int | None = None
        self._page_display_depth: int | None = None
        self._page_display_end: int | None = None

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        attributes = {key: value or "" for key, value in attrs}
        classes = _classes(attributes)
        depth = len(self._stack)

        if tag == "main":
            self.saw_main = True
            self.main_classes = classes
        if tag == "div":
            self._record_div_markers(classes)
            if attributes.get("component") == "page-display":
                self._start_page_display(attributes, classes, depth)
        if tag == "a":
            self._open_anchor(attributes)
        self._maybe_mark_anchor_name(tag, classes, depth)
        if tag == "h1" and attributes.get("id") == "bkmrk-page-title":
            self._h1_depth = depth
            self._h1_parts = []
        if tag == "title":
            self._title_depth = depth
            self._title_parts = []
        if tag == "img":
            self._record_page_image(attributes)
        if tag not in _VOID_TAGS:
            self._stack.append((tag, attributes))

    def _record_div_markers(self, classes: set[str]) -> None:
        if "entity-list" in classes:
            self.saw_entity_list = True
        if classes & {"entity-list", "grid"} and self._stack_has("main"):
            self.saw_catalogue_listing = True
        if "book-content" in classes:
            self.saw_book_content = True
        if {"book-contents", "entity-list"} <= classes:
            self.saw_book_contents = True

    def _open_anchor(self, attributes: dict[str, str]) -> None:
        self._open_anchors.append(
            _OpenAnchor(
                attrs=attributes,
                href=attributes.get("href"),
                text_parts=[],
                name_parts=[],
                name_depth=None,
                inside_attachments=self._inside_attachments(),
                inside_main=self._stack_has("main"),
                inside_catalogue_listing=self._stack_has_container({"entity-list", "grid"}),
                inside_book_contents=self._stack_has_container(
                    {"book-contents", "entity-list"}, require_all=True
                ),
            )
        )

    def _maybe_mark_anchor_name(self, tag: str, classes: set[str], depth: int) -> None:
        if not self._open_anchors:
            return
        anchor = self._open_anchors[-1]
        if anchor.name_depth is not None:
            return
        if (
            "entity-list-item-name" in classes
            or "text-limit-lines-2" in classes
            or (tag == "div" and "label" in classes)
        ):
            anchor.name_depth = depth

    def _start_page_display(
        self, attributes: dict[str, str], classes: set[str], depth: int
    ) -> None:
        page_id = _positive_int(attributes.get("option:page-display:page-id", ""))
        if page_id is None:
            raise PublicHtmlError("BookStack page display has no positive page id")
        if self.page_id is not None or not self._stack_has("main"):
            raise PublicHtmlError("BookStack page display is not unique inside main content")
        self.page_id = page_id
        self.saw_page_content_class = "page-content" in classes
        self._page_display_start = self._abs_pos()
        self._page_display_depth = depth
        self._page_display_end = None

    def _record_page_image(self, attributes: dict[str, str]) -> None:
        if self._page_display_start is None or self._page_display_end is not None:
            return
        source = attributes.get("src", "")
        if source:
            self.image_srcs.append(source)

    def handle_startendtag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        # A self-closing element has no text; only its marker attributes matter.
        self.handle_starttag(tag, attrs)
        if tag not in _VOID_TAGS:
            self.handle_endtag(tag)

    def handle_endtag(self, tag: str) -> None:
        depth = len(self._stack) - 1
        if tag == "h1" and self._h1_depth == depth:
            self.title = _collapse(" ".join(self._h1_parts)) or self.title
            self._h1_depth = None
        if tag == "title" and self._title_depth == depth:
            fallback = _collapse(" ".join(self._title_parts))
            if fallback:
                self.title = fallback.split(" | ", 1)[0].strip()
            self._title_depth = None
        self._close_anchor(tag, depth)
        if tag == "div":
            self._close_page_display(depth)
        if self._stack and self._stack[-1][0] == tag:
            self._stack.pop()

    def _close_anchor(self, tag: str, depth: int) -> None:
        if not self._open_anchors:
            return
        if self._open_anchors[-1].name_depth == depth:
            self._open_anchors[-1].name_depth = None
        if tag == "a":
            self.anchors.append(_finished_anchor(self._open_anchors.pop()))

    def _close_page_display(self, depth: int) -> None:
        if (
            self._page_display_start is None
            or self._page_display_end is not None
            or self._page_display_depth != depth
        ):
            return
        close = _DIV_END.match(self._html, self._abs_pos())
        if close is None:
            raise PublicHtmlError("BookStack page display has no matching closing tag")
        self._page_display_end = close.end()
        self.page_content_html = self._html[self._page_display_start : close.end()]

    def handle_data(self, data: str) -> None:
        if self._h1_depth is not None:
            self._h1_parts.append(data)
        if self._title_depth is not None:
            self._title_parts.append(data)
        for anchor in self._open_anchors:
            anchor.text_parts.append(data)
            if anchor.name_depth is not None:
                anchor.name_parts.append(data)

    def _abs_pos(self) -> int:
        line, column = self.getpos()
        return self._line_starts[line - 1] + column

    def _inside_attachments(self) -> bool:
        return any(attributes.get("id") in _ATTACHMENT_SECTION_IDS for _, attributes in self._stack)

    def _stack_has(self, tag: str) -> bool:
        return any(open_tag == tag for open_tag, _ in self._stack)

    def _stack_has_container(self, required: set[str], *, require_all: bool = False) -> bool:
        for tag, attributes in self._stack:
            if tag != "div":
                continue
            classes = _classes(attributes)
            matches = required <= classes if require_all else bool(classes & required)
            if matches:
                return True
        return False


def _record_catalog_book(
    anchor: _Anchor,
    normalized: str,
    slug: str,
    is_book_path: bool,
    books: dict[str, PublicBookLink],
) -> None:
    if not is_book_path:
        raise PublicHtmlError(f"BookStack catalogue has an unexpected book path: {normalized}")
    book_id = _positive_int(anchor.attrs.get("data-entity-id", ""))
    if book_id is None:
        raise PublicHtmlError("BookStack catalogue card has no positive book id")
    existing = books.get(slug)
    if existing is not None and existing.book_id != book_id:
        raise PublicHtmlError(f"BookStack catalogue gives book {slug!r} two ids")
    if existing is None:
        books[slug] = PublicBookLink(
            book_id=book_id,
            slug=slug,
            name=anchor.name or anchor.text or None,
            path=normalized,
        )


def _record_catalog_anchor(
    anchor: _Anchor,
    origin: Origin,
    base_url: str,
    books: dict[str, PublicBookLink],
    page_numbers: set[int],
) -> None:
    prefix = "/books/"
    parts = _same_origin_parts(origin, base_url, anchor.href)
    entity_type = anchor.attrs.get("data-entity-type")
    is_card = anchor.inside_catalogue_listing and _is_bookstack_listing_item(anchor.attrs)
    if parts is None:
        if is_card or entity_type == "book":
            raise PublicHtmlError("BookStack catalogue links a book to an invalid origin")
        return
    normalized = parts.path.rstrip("/")
    if normalized == "/books" and not is_card:
        page_numbers.update(_page_numbers(parts.query))
        return
    if not anchor.inside_catalogue_listing:
        return
    slug = normalized.removeprefix(prefix)
    is_book_path = normalized.startswith(prefix) and bool(slug) and "/" not in slug
    if entity_type != "book":
        if is_card or is_book_path:
            raise PublicHtmlError("BookStack catalogue card has no BookStack book marker")
        return
    _record_catalog_book(anchor, normalized, slug, is_book_path, books)


def parse_public_book_catalog(
    html: str, *, base_url: str, current_page: int = 1
) -> PublicBookCatalog:
    parser = _parse_document(html)
    _require_main(parser, "catalogue")
    if not parser.saw_entity_list or not parser.saw_catalogue_listing:
        raise PublicHtmlError(
            "BookStack catalogue has no entity-list listing; refusing to treat it as empty"
        )
    origin = _origin(base_url)
    books: dict[str, PublicBookLink] = {}
    page_numbers: set[int] = set()
    for anchor in parser.anchors:
        if anchor.inside_main:
            _record_catalog_anchor(anchor, origin, base_url, books, page_numbers)

    later_pages = {number for number in page_numbers if number > current_page}
    if later_pages and current_page + 1 not in page_numbers:
        raise PublicHtmlError("BookStack catalogue pagination skips the next page")
    next_page = current_page + 1 if current_page + 1 in page_numbers else None
    return PublicBookCatalog(books=tuple(books.values()), next_page=next_page)


def _parse_toc_entity(
    anchor: _Anchor,
    *,
    path: str,
    prefix: str,
    book_slug: str,
    entity_kind: str,
) -> tuple[int, str]:
    entity_id = _positive_int(anchor.attrs.get("data-entity-id", ""))
    if entity_id is None or not path.startswith(prefix):
        raise PublicHtmlError(f"BookStack book {book_slug!r} has a malformed {entity_kind} link")
    slug = path[len(prefix) :]
    if not slug or "/" in slug:
        raise PublicHtmlError(f"BookStack book {book_slug!r} has a malformed {entity_kind} slug")
    return entity_id, slug


def _record_toc_page(
    anchor: _Anchor,
    *,
    path: str,
    page_prefix: str,
    book_slug: str,
    current_chapter: tuple[int, str] | None,
    pages: dict[int, PublicPageLink],
    routes: dict[str, int],
) -> None:
    page_id, slug = _parse_toc_entity(
        anchor,
        path=path,
        prefix=page_prefix,
        book_slug=book_slug,
        entity_kind="page",
    )
    chapter_id, chapter_slug = current_chapter if current_chapter else (None, None)
    existing = pages.get(page_id)
    if existing is not None:
        if existing.path != path:
            raise PublicHtmlError(
                f"BookStack page {page_id} appears under two paths in book {book_slug!r}"
            )
        if existing.chapter_id is None and chapter_id is not None:
            pages[page_id] = PublicPageLink(
                page_id=page_id,
                slug=slug,
                name=existing.name,
                path=path,
                chapter_id=chapter_id,
                chapter_slug=chapter_slug,
            )
        return
    other_id = routes.get(path)
    if other_id is not None and other_id != page_id:
        raise PublicHtmlError(f"BookStack book {book_slug!r} gives page path {path!r} two ids")
    routes[path] = page_id
    pages[page_id] = PublicPageLink(
        page_id=page_id,
        slug=slug,
        name=anchor.name or anchor.text or None,
        path=path,
        chapter_id=chapter_id,
        chapter_slug=chapter_slug,
    )


def _record_toc_book_id(
    anchor: _Anchor, *, path: str, book_prefix: str, book_ids: set[int]
) -> None:
    if path == book_prefix:
        book_id = _positive_int(anchor.attrs.get("data-entity-id", ""))
        if book_id is not None:
            book_ids.add(book_id)


def _process_toc_anchor(
    anchor: _Anchor,
    *,
    origin: Origin,
    base_url: str,
    book_slug: str,
    current_chapter: tuple[int, str] | None,
    book_ids: set[int],
    pages: dict[int, PublicPageLink],
    routes: dict[str, int],
) -> tuple[int, str] | None:
    book_prefix = f"/books/{book_slug}"
    page_prefix = f"{book_prefix}/page/"
    chapter_prefix = f"{book_prefix}/chapter/"
    parts = _same_origin_parts(origin, base_url, anchor.href)
    entity_type = anchor.attrs.get("data-entity-type")
    if parts is None:
        if entity_type in {"page", "chapter"}:
            raise PublicHtmlError(
                f"BookStack book {book_slug!r} links a {entity_type} on a foreign origin"
            )
        return current_chapter
    path = parts.path.rstrip("/")
    if entity_type == "book":
        _record_toc_book_id(anchor, path=path, book_prefix=book_prefix, book_ids=book_ids)
        return current_chapter
    if not anchor.inside_book_contents:
        return current_chapter
    if entity_type == "chapter":
        return _parse_toc_entity(
            anchor,
            path=path,
            prefix=chapter_prefix,
            book_slug=book_slug,
            entity_kind="chapter",
        )
    if entity_type == "page":
        _record_toc_page(
            anchor,
            path=path,
            page_prefix=page_prefix,
            book_slug=book_slug,
            current_chapter=current_chapter,
            pages=pages,
            routes=routes,
        )
        return current_chapter
    if path.startswith(page_prefix) and _is_bookstack_listing_item(anchor.attrs):
        raise PublicHtmlError(
            f"BookStack book {book_slug!r} has a page link without a BookStack page marker"
        )
    return current_chapter


def parse_public_book_toc(html: str, *, base_url: str, book_slug: str) -> PublicBookToc:
    parser = _parse_document(html)
    _require_main(parser, f"book {book_slug!r}")
    if not parser.saw_book_content or not parser.saw_book_contents:
        raise PublicHtmlError(
            f"BookStack book {book_slug!r} has no book-content/book-contents structure"
        )
    origin = _origin(base_url)
    book_ids: set[int] = set()
    pages: dict[int, PublicPageLink] = {}
    routes: dict[str, int] = {}
    current_chapter: tuple[int, str] | None = None
    for anchor in parser.anchors:
        current_chapter = _process_toc_anchor(
            anchor,
            origin=origin,
            base_url=base_url,
            book_slug=book_slug,
            current_chapter=current_chapter,
            book_ids=book_ids,
            pages=pages,
            routes=routes,
        )
    if len(book_ids) > 1:
        raise PublicHtmlError(f"BookStack book {book_slug!r} carries two book ids")
    return PublicBookToc(
        book_id=next(iter(book_ids), None),
        book_slug=book_slug,
        pages=tuple(pages.values()),
    )


def _collect_page_attachments(
    anchors: list[_Anchor], origin: Origin, page_url: str
) -> dict[int, PublicAttachmentLink]:
    attachments: dict[int, PublicAttachmentLink] = {}
    attachment_prefix = "/attachments/"
    for anchor in anchors:
        if not anchor.inside_attachments:
            continue
        parts = _same_origin_parts(origin, page_url, anchor.href)
        if parts is None:
            # An external attachment is a link an author pasted, not content
            # BookStack serves. The authenticated mode skips it for the same
            # reason (IRG-96).
            continue
        path = parts.path.rstrip("/")
        if not path.startswith(attachment_prefix):
            continue
        remainder = path[len(attachment_prefix) :].removesuffix("/download")
        attachment_id = _positive_int(remainder)
        if attachment_id is None:
            raise PublicHtmlError("BookStack attachment section has a malformed attachment link")
        if attachment_id in attachments:
            continue
        attachments[attachment_id] = PublicAttachmentLink(
            attachment_id=attachment_id,
            name=anchor.name or anchor.text or f"attachment-{attachment_id}",
            path=path,
        )
    return attachments


def parse_public_page(html: str, *, page_url: str, expected_page_id: int) -> PublicPageDocument:
    parser = _parse_document(html)
    _require_main(parser, "public page")
    origin = _origin(page_url)
    if parser.page_id is None:
        raise PublicHtmlError("public BookStack response is not a page document")
    if parser.page_id != expected_page_id:
        raise PublicHtmlError(
            f"public BookStack page id {parser.page_id} does not match {expected_page_id}"
        )
    if not parser.saw_page_content_class or parser.page_content_html is None:
        raise PublicHtmlError("public BookStack page has no page-content subtree")

    images: dict[str, None] = {}
    for source in parser.image_srcs:
        absolute = public_upload_image_url(origin, page_url, source)
        if absolute is not None:
            images.setdefault(absolute, None)

    attachments = _collect_page_attachments(parser.anchors, origin, page_url)
    return PublicPageDocument(
        page_id=parser.page_id,
        title=parser.title,
        content_html=parser.page_content_html,
        images=tuple(images),
        attachments=tuple(attachments.values()),
    )


def _parse_document(html: str) -> _DocumentParser:
    parser = _DocumentParser(html)
    parser.feed(html)
    parser.close()
    return parser


def _finished_anchor(anchor: _OpenAnchor) -> _Anchor:
    return _Anchor(
        attrs=anchor.attrs,
        href=anchor.href,
        text=_collapse(" ".join(anchor.text_parts)),
        name=_collapse(" ".join(anchor.name_parts)) or None,
        inside_attachments=anchor.inside_attachments,
        inside_main=anchor.inside_main,
        inside_catalogue_listing=anchor.inside_catalogue_listing,
        inside_book_contents=anchor.inside_book_contents,
    )


def _classes(attributes: dict[str, str]) -> set[str]:
    return set(attributes.get("class", "").split())


def _line_starts(html: str) -> list[int]:
    # HTMLParser counts LF, not every Unicode line separator.
    return [0, *(offset + 1 for offset, char in enumerate(html) if char == "\n")]


def _require_main(parser: _DocumentParser, surface: str) -> None:
    if not parser.saw_main:
        raise PublicHtmlError(f"BookStack {surface} has no main content")
    if not {"content-wrap", "card"} <= parser.main_classes:
        raise PublicHtmlError(f"BookStack {surface} main content has an unexpected layout")


def _origin(base_url: str) -> Origin:
    try:
        return Origin.of(base_url)
    except DownloadPolicyError as exc:
        raise PublicHtmlError(f"BookStack base URL is not a usable origin: {exc}") from exc


def public_upload_image_url(origin: Origin, page_url: str, href: str) -> str | None:
    parts = _same_origin_parts(origin, page_url, href)
    if parts is None or not parts.path.startswith(_IMAGE_PATH_PREFIX):
        return None
    for raw in parts.path.removeprefix(_IMAGE_PATH_PREFIX).split("/"):
        segment = unquote(raw)
        if (
            segment in {"", ".", ".."}
            or any(char in segment for char in "/\\%")
            or any(ord(char) < 32 or ord(char) == 127 for char in segment)
        ):
            return None
    return parts._replace(fragment="").geturl()


def _same_origin_parts(origin: Origin, base_url: str, href: str | None) -> SplitResult | None:
    if not href:
        return None
    stripped = href.strip()
    if not stripped or stripped.startswith(("#", "mailto:", "javascript:")):
        return None
    try:
        absolute = urljoin(base_url, stripped)
        parts = urlsplit(absolute)
        if parts.scheme not in {"http", "https"} or parts.username is not None:
            return None
        target = Origin.of(absolute)
    except (DownloadPolicyError, ValueError):
        return None
    if target != origin:
        return None
    return parts


def _page_numbers(query: str) -> set[int]:
    numbers: set[int] = set()
    for raw in parse_qs(query).get("page", []):
        page = _positive_int(raw)
        if page is not None:
            numbers.add(page)
    return numbers


def _positive_int(raw: str) -> int | None:
    text = raw.strip()
    if not text.isdigit():
        return None
    value = int(text)
    return value if value > 0 else None


def _is_bookstack_listing_item(attrs: dict[str, str]) -> bool:
    classes = set(attrs.get("class", "").split())
    return bool(classes & {"entity-list-item", "grid-card"})


def _collapse(text: str) -> str:
    return " ".join(text.split())
