//! Neutral chunk mapping and evidence-text policy shared by retrieval and answer stages.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use chrono::{DateTime, Utc};
use unicode_segmentation::UnicodeSegmentation;
use uuid::Uuid;

use crate::infra::knowledge_rows::{
    KnowledgeChunkRow, KnowledgeDocumentRow, KnowledgeStructuredBlockRow,
};
use crate::shared::extraction::{
    record_jsonl::{focused_record_unit_excerpt, record_field_pairs},
    text_render::{matches_block_layout, repair_technical_layout_noise},
};

use super::command_shape::content_is_command_dense;
use super::technical_answer_identity::preferred_keyword_match;
use super::technical_literals::{
    extract_config_assignment_literals, extract_config_section_literals,
    extract_explicit_path_literals, extract_package_command_literals, extract_parameter_literals,
};
use super::types::{RuntimeChunkScoreKind, RuntimeMatchedChunk};

const CONFIG_PATH_EXTENSIONS: [&str; 8] =
    [".conf", ".ini", ".cfg", ".properties", ".yaml", ".yml", ".toml", ".json"];

/// Largest single evidence source handed to generation or verification.
///
/// The unit is UTF-8 bytes on purpose. The verifier aggregates evidence in
/// bytes (`MAX_EVIDENCE_UTF8_BYTES`), so a character cap here let one Cyrillic
/// chunk exceed the whole verifier budget on its own.
pub(crate) const MAX_EVIDENCE_SOURCE_UTF8_BYTES: usize = 16_000;

/// Longest prefix of `text` that fits `max_bytes` without splitting a code
/// point. Callers that need a closing marker add it themselves.
pub(crate) fn bounded_utf8_prefix(text: &str, max_bytes: usize) -> &str {
    &text[..text.floor_char_boundary(max_bytes)]
}

fn without_cut_tail<'a>(prefix: &'a str, rest: &str) -> &'a str {
    if rest.starts_with(|c: char| !c.is_whitespace()) {
        prefix.trim_end_matches(|c: char| !c.is_whitespace())
    } else {
        prefix
    }
}

/// Canonical bounded evidence text for one selected source. Generation and the
/// semantic verifier both read exactly this value.
pub(crate) fn bounded_evidence_text(text: &str) -> &str {
    let prefix = bounded_utf8_prefix(text, MAX_EVIDENCE_SOURCE_UTF8_BYTES);
    let complete = without_cut_tail(prefix, &text[prefix.len()..]);
    let tail = &prefix[complete.len()..];
    // A whole line of prose can have word boundaries but no spaces. Never
    // split a technical token such as a path or assignment at punctuation.
    if !tail.is_empty()
        && complete.rsplit(['\n', '\r']).next().is_none_or(|line| line.trim().is_empty())
        && !tail.contains(|c: char| c.is_ascii_punctuation())
    {
        let next = text.ceil_char_boundary(prefix.len() + 1);
        let line = &text[complete.len()..next];
        if let Some((end, _)) = line.split_word_bound_indices().next_back() {
            if end == 0 && complete.is_empty() && tail.chars().all(char::is_alphabetic) {
                return prefix;
            }
            return text[..complete.len() + end].trim_end();
        }
    }
    complete.trim_end()
}

/// Maps a stored knowledge chunk into answer evidence.
pub(crate) fn map_chunk_hit(
    chunk: KnowledgeChunkRow,
    score: f32,
    document_index: &HashMap<Uuid, KnowledgeDocumentRow>,
    keywords: &[String],
) -> Option<RuntimeMatchedChunk> {
    let document = document_index.get(&chunk.document_id)?;
    if !document_has_exact_readable_revision(document, chunk.revision_id) {
        return None;
    }
    let source_text = chunk_answer_source_text(&chunk);
    let excerpt = if chunk.chunk_kind.as_deref() == Some(super::SOURCE_UNIT_CHUNK_KIND) {
        focused_record_unit_excerpt(&source_text, keywords, 280)
            .unwrap_or_else(|| focused_excerpt_for(&source_text, keywords, 280))
    } else {
        focused_excerpt_for(&source_text, keywords, 280)
    };
    Some(RuntimeMatchedChunk {
        chunk_id: chunk.chunk_id,
        document_id: chunk.document_id,
        revision_id: chunk.revision_id,
        chunk_index: chunk.chunk_index,
        chunk_kind: chunk.chunk_kind.clone(),
        document_label: document
            .title
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| document.external_key.clone()),
        excerpt,
        score_kind: RuntimeChunkScoreKind::Relevance,
        score: Some(score),
        source_text,
    })
}

pub(crate) fn current_document_revision_id(document: &KnowledgeDocumentRow) -> Option<Uuid> {
    document.readable_revision_id.or(document.active_revision_id)
}

/// Returns whether a revision is the document's currently query-readable head.
pub(super) fn document_has_exact_readable_revision(
    document: &KnowledgeDocumentRow,
    revision_id: Uuid,
) -> bool {
    document.is_query_readable() && document.readable_revision_id == Some(revision_id)
}

// Rendered record fields are not prose with broken line wraps.
pub(super) fn source_unit_text<'a>(content: &'a str, normalized: &'a str) -> &'a str {
    if content.trim().is_empty() { normalized } else { content }
}

/// A split chunk can carry a valid-looking `fields: key=` prefix but not the
/// complete value. Only a whole, attributable block can supply a direct answer.
pub(super) fn complete_source_unit_text<'a>(
    row: &'a KnowledgeChunkRow,
    block: &KnowledgeStructuredBlockRow,
) -> Option<&'a str> {
    if row.chunk_kind.as_deref() != Some(super::SOURCE_UNIT_CHUNK_KIND)
        || block.block_kind != super::SOURCE_UNIT_CHUNK_KIND
        || row.workspace_id != block.workspace_id
        || row.library_id != block.library_id
        || row.document_id != block.document_id
        || row.revision_id != block.revision_id
        || !row.support_block_ids.contains(&block.block_id)
    {
        return None;
    }
    let text = source_unit_text(&row.content_text, &row.normalized_text);
    if text.trim().is_empty()
        || text.len() > MAX_EVIDENCE_SOURCE_UTF8_BYTES
        || text.trim() != source_unit_text(&block.text, &block.normalized_text).trim()
    {
        return None;
    }
    // Older projections clipped scalars at 240 or 8,000 characters before
    // building both copies. Inline arrays can put the marker before a comma.
    if text.contains("...")
        && record_field_pairs(text).any(|(_, value)| {
            (value.ends_with("...") || value.contains("..., ")) && value.chars().count() >= 243
        })
    {
        return None;
    }
    Some(text.trim_end())
}

/// The chunk's own text, shared by both answer generation and semantic
/// verification. Neighboring `window_text` cannot be attributed to this ID.
pub(super) fn chunk_answer_source_text(chunk: &KnowledgeChunkRow) -> String {
    let kind = chunk.chunk_kind.as_deref();
    if kind == Some(super::SOURCE_UNIT_CHUNK_KIND) {
        return bounded_evidence_text(source_unit_text(
            &chunk.content_text,
            &chunk.normalized_text,
        ))
        .to_owned();
    }
    if kind == Some("table_row") || chunk.content_text.trim().is_empty() {
        return bounded_evidence_text(&repair_technical_layout_noise(&chunk.normalized_text))
            .to_owned();
    }
    // A window can begin inside a code block, with no opening fence to parse.
    let content = if kind == Some("code_block") {
        std::borrow::Cow::Borrowed(chunk.content_text.as_str())
    } else {
        std::borrow::Cow::Owned(repair_technical_layout_noise(&chunk.content_text))
    };
    let combined = chunk_literal_preserving_source_text(&content, &chunk.normalized_text);
    bounded_evidence_text(combined.as_deref().unwrap_or(&content)).to_owned()
}

fn chunk_literal_preserving_source_text(content: &str, normalized: &str) -> Option<String> {
    if normalized.trim().is_empty() || matches_block_layout(content, normalized) {
        return None;
    }
    let repaired = repair_technical_layout_noise(normalized);
    if content.split_whitespace().eq(repaired.split_whitespace()) {
        return None;
    }
    // Normalization can drop the marker before a bracketed code attribute.
    // This is a lossy copy, not a second source of literals.
    let without_attribute_markers = content.lines().map(str::trim).map(|line| {
        if crate::shared::extraction::is_bracket_attribute(line) { &line[1..] } else { line }
    });
    if without_attribute_markers.eq(repaired.lines().map(str::trim)) {
        return None;
    }
    if !chunk_text_preserves_missing_structured_literals(&repaired, content) {
        return None;
    }
    Some(format!("{}\n{}", content.trim_end(), repaired.trim_end()))
}

fn chunk_line_has_key_value_literal_surface(line: &str) -> bool {
    let Some((key, value)) = line.split_once('=') else {
        return false;
    };
    let key = key.trim().trim_start_matches(['-', '*']).trim();
    let value = value.trim();
    key.chars().any(char::is_alphabetic)
        && key.chars().filter(|ch| ch.is_alphanumeric() || *ch == '_' || *ch == '-').count() >= 2
        && !value.is_empty()
        && !key.contains("==")
}

fn chunk_line_has_table_like_literal_surface(line: &str) -> bool {
    let alphanumeric_count = line.chars().filter(|ch| ch.is_alphanumeric()).count();
    alphanumeric_count >= 3
        && (line.matches('|').count() >= 2
            || line.split('\t').filter(|cell| !cell.trim().is_empty()).count() >= 3)
}

fn chunk_text_preserves_missing_structured_literals(candidate: &str, fallback: &str) -> bool {
    let existing = fallback.lines().map(str::trim).collect::<HashSet<_>>();
    if candidate.lines().map(str::trim).any(|line| {
        !existing.contains(line)
            && (chunk_line_has_key_value_literal_surface(line)
                || chunk_line_has_table_like_literal_surface(line))
    }) {
        return true;
    }
    // A route such as /items is not covered by a reference to /items/123.
    [
        extract_config_assignment_literals,
        extract_config_section_literals,
        extract_explicit_path_literals,
        extract_package_command_literals,
        extract_parameter_literals,
    ]
    .into_iter()
    .any(|extract| {
        let literals = extract(candidate, usize::MAX);
        if literals.is_empty() {
            return false;
        }
        let known = extract(fallback, usize::MAX).into_iter().collect::<HashSet<_>>();
        literals.iter().any(|literal| !known.contains(literal))
    })
}

/// Returns true when a chunk contains both an executable package command and
/// an explicit configuration-file path.
pub(crate) fn chunk_is_setup_focus_command_path_anchor(chunk: &RuntimeMatchedChunk) -> bool {
    !extract_package_command_literals(&chunk.source_text, 1).is_empty()
        && extract_explicit_path_literals(&chunk.source_text, 8).into_iter().any(|path| {
            let path = path.to_ascii_lowercase();
            CONFIG_PATH_EXTENSIONS.iter().any(|extension| path.ends_with(extension))
        })
}

/// The omitted-text marker belongs to the display, not to the source passage.
pub(super) struct ContextExcerpt<'a> {
    pub(super) source: &'a str,
    truncated: bool,
}

impl<'a> ContextExcerpt<'a> {
    pub(super) fn new(content: &'a str, max_chars: usize) -> Self {
        let text = content.trim();
        match text.char_indices().nth(max_chars) {
            Some((end, _)) => Self { source: &text[..end], truncated: true },
            None => Self { source: text, truncated: false },
        }
    }
}

impl std::fmt::Display for ContextExcerpt<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.source)?;
        if self.truncated { f.write_str("...") } else { Ok(()) }
    }
}

pub(crate) fn excerpt_for(content: &str, max_chars: usize) -> String {
    ContextExcerpt::new(content, max_chars).to_string()
}

/// Selects a bounded line window centered on the strongest keyword match.
pub(crate) fn focused_excerpt_for(content: &str, keywords: &[String], max_chars: usize) -> String {
    focused_window(content, keywords, max_chars).display()
}

pub(super) struct FocusedWindow<'a> {
    text: Cow<'a, str>,
    range: Range<usize>,
}

impl FocusedWindow<'_> {
    pub(super) fn display(&self) -> String {
        ContextExcerpt {
            source: &self.text[self.range.clone()],
            truncated: self.range.end < self.text.len(),
        }
        .to_string()
    }

    /// Literal parsers must never see a cut token or a display ellipsis.
    pub(super) fn literal_source(&self) -> &str {
        let mut text = &self.text[self.range.clone()];
        if self.text[..self.range.start].ends_with(|c: char| !c.is_whitespace()) {
            text = text.trim_start_matches(|c: char| !c.is_whitespace());
        }
        without_cut_tail(text, &self.text[self.range.end..]).trim()
    }
}

pub(super) fn focused_window<'a>(
    content: &'a str,
    keywords: &[String],
    max_chars: usize,
) -> FocusedWindow<'a> {
    if max_chars == 0 {
        return FocusedWindow { text: Cow::Borrowed(""), range: 0..0 };
    }
    let trimmed = content.trim();
    let normalized_keywords = keywords
        .iter()
        .map(|keyword| keyword.trim())
        .filter(|keyword| keyword.chars().count() >= 3)
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    let prefix = |text: Cow<'a, str>| {
        let end = ContextExcerpt::new(&text, max_chars).source.len();
        FocusedWindow { text, range: 0..end }
    };
    if normalized_keywords.is_empty() {
        return prefix(Cow::Borrowed(trimmed));
    }
    let lines = trimmed.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>();
    let Some((center_index, anchor)) =
        strongest_keyword_line(&lines, &normalized_keywords, max_chars)
    else {
        return prefix(Cow::Borrowed(trimmed));
    };
    let line = lines[center_index];
    let Some(mut remaining) = max_chars.checked_sub(line.chars().count()) else {
        return FocusedWindow {
            text: Cow::Borrowed(line),
            range: lowercase_match_window(line, anchor, max_chars),
        };
    };

    // Keep the entire match line. Spend only the remaining space on neighbors.
    let mut start = center_index;
    let end = (center_index + 3).max(5).min(lines.len());
    while start > end.saturating_sub(5) {
        let Some(left) = remaining.checked_sub(lines[start - 1].chars().count() + 1) else {
            break;
        };
        remaining = left;
        start -= 1;
    }
    prefix(Cow::Owned(lines[start..end].join(" ")))
}

fn strongest_keyword_line(
    lines: &[&str],
    keywords: &[String],
    max_chars: usize,
) -> Option<(usize, Range<usize>)> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let lowered = line.to_lowercase();
            let mut score = 0;
            let mut exact_score = 0;
            let ((fits, ..), span) = keywords
                .iter()
                .filter_map(|keyword| {
                    let hit = preferred_keyword_match(&lowered, keyword)?;
                    let length = keyword.chars().count();
                    score += length.min(24);
                    if hit.exact {
                        exact_score += length.min(24);
                    }
                    let fits = lowercase_match_fits(line, &hit.span, length, max_chars);
                    let rank = (fits, hit.exact, length, Reverse(hit.span.start));
                    Some((rank, hit.span))
                })
                .max_by_key(|(rank, _)| *rank)?;
            Some(((fits, score, exact_score, Reverse(index)), span))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|((.., Reverse(index)), span)| (index, span))
}

pub(crate) fn lowercase_match_fits(
    text: &str,
    span: &Range<usize>,
    lowercase_chars: usize,
    max_chars: usize,
) -> bool {
    // Lowercasing can expand a scalar (İ → i + combining dot), never erase it.
    lowercase_chars <= max_chars
        || (!text.is_ascii() && original_character_span(text, span).len() <= max_chars)
}

fn original_character_span(text: &str, span: &Range<usize>) -> Range<usize> {
    let mut folded = 0;
    let mut first = 0;
    let mut last = 0;
    for ch in text.chars() {
        folded += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        last += 1;
        if folded <= span.start {
            first = last;
        }
        if folded >= span.end {
            break;
        }
    }
    first..last
}

/// Map the byte span of a lowercase match back to a byte window in the original text.
pub(crate) fn lowercase_match_window(
    text: &str,
    span: Range<usize>,
    max_chars: usize,
) -> Range<usize> {
    if text.is_ascii() {
        let before = max_chars.saturating_sub(span.len()) / 2;
        let start = span.start.saturating_sub(before).min(text.len().saturating_sub(max_chars));
        return start..start.saturating_add(max_chars).min(text.len());
    }
    let original = original_character_span(text, &span);
    let before = max_chars.saturating_sub(original.len()) / 2;
    let offset =
        original.start.saturating_sub(before).min(text.chars().count().saturating_sub(max_chars));
    let start = text.char_indices().nth(offset).map_or(text.len(), |(byte, _)| byte);
    let end =
        text[start..].char_indices().nth(max_chars).map_or(text.len(), |(byte, _)| start + byte);
    start..end
}

/// Builds a bounded command-dense excerpt through the shared evidence policy.
pub(crate) fn command_dense_excerpt_for(content: &str, max_chars: usize) -> Option<String> {
    if !content_is_command_dense(content) {
        return None;
    }
    let repaired = repair_technical_layout_noise(content);
    let excerpt = excerpt_for(&repaired, max_chars);
    (!excerpt.trim().is_empty()).then_some(excerpt)
}

/// A chunk's first and last event form a closed interval that must overlap `[start, end)`.
pub(super) fn row_matches_temporal_bounds(
    row: &KnowledgeChunkRow,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> bool {
    row.occurred_at.is_some_and(|occurred_at| {
        row.occurred_until.unwrap_or(occurred_at) >= start && occurred_at < end
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk_row(kind: &str, content: &str, normalized: &str) -> KnowledgeChunkRow {
        KnowledgeChunkRow {
            chunk_id: Uuid::from_u128(1),
            workspace_id: Uuid::from_u128(2),
            library_id: Uuid::from_u128(3),
            document_id: Uuid::from_u128(4),
            revision_id: Uuid::from_u128(5),
            chunk_index: 0,
            chunk_kind: Some(kind.to_string()),
            content_text: content.to_string(),
            normalized_text: normalized.to_string(),
            span_start: None,
            span_end: None,
            token_count: None,
            support_block_ids: Vec::new(),
            section_path: Vec::new(),
            heading_trail: Vec::new(),
            literal_digest: None,
            chunk_state: "ready".to_string(),
            text_generation: Some(1),
            vector_generation: Some(1),
            quality_score: Some(1.0),
            window_text: None,
            occurred_at: None,
            occurred_until: None,
        }
    }

    fn assert_within_bound(text: &str) {
        assert!(
            text.len() <= MAX_EVIDENCE_SOURCE_UTF8_BYTES,
            "evidence text must stay within the UTF-8 byte bound"
        );
        assert!(text.is_char_boundary(text.len()));
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());
    }

    #[test]
    fn markdown_chunk_keeps_literal_paths_in_fenced_and_split_code() {
        let path = "cat /etc/app.d/conf/main.toml";
        let body = format!("## Read\n```sh\n  {path}\n```");
        let mixed = chunk_row("heading", &body, &format!("Read\n\n{path}"));
        let split = chunk_row("code_block", &format!("  {path}"), path);
        for row in [mixed, split] {
            let source = crate::services::query::execution::semantic_verification::admitted_source_from_chunk_row(&row);
            assert_eq!(source.text, row.content_text);
        }
    }

    #[test]
    fn markdown_chunk_retains_fences_and_indentation_without_repeating_literals() {
        let body = "## Settings\nExample:\n\n```toml\nmode = \"fast\"\n  limit = 2\n```\n\nDone.";
        let normalized = "Settings\n\nExample:\n\nmode = \"fast\"\n  limit = 2\n\nDone.";
        let row = chunk_row("code_block", body, normalized);
        assert_eq!(chunk_answer_source_text(&row), body);
        let extra = chunk_row("code_block", body, &format!("{normalized}\npath=/srv/data"));
        assert!(chunk_answer_source_text(&extra).contains("path=/srv/data"));
    }

    #[test]
    fn heading_markup_does_not_duplicate_the_published_chunk() {
        let body = "### Client\n\nUse HTTP/2 with /status.\n\n## Server\n\nSet mode=fast.";
        let normalized = "Client\n\nUse HTTP/2 with /status.\n\nServer\n\nSet mode=fast.";
        let row = chunk_row("heading", body, normalized);
        assert_eq!(chunk_answer_source_text(&row), body);
        let extra = chunk_row("heading", body, &format!("{normalized}\npath=/private/health"));
        assert!(chunk_answer_source_text(&extra).contains("path=/private/health"));
    }

    #[test]
    fn code_attributes_do_not_duplicate_source_but_new_literals_are_retained() {
        let body = "```rust\n#[derive(Debug)]\nfn run() { let path = \"/srv/data\"; }\n```";
        let normalized = "```rust\n[derive(Debug)]\nfn run() { let path = \"/srv/data\"; }\n```";
        assert_eq!(chunk_answer_source_text(&chunk_row("code_block", body, normalized)), body);
        let extra = format!("{normalized}\npath=/private/health");
        assert_eq!(
            chunk_answer_source_text(&chunk_row("code_block", body, &extra)),
            format!("{body}\n{extra}")
        );
        let table = chunk_row("paragraph", "| one | two |", "| three | four |");
        assert_eq!(chunk_answer_source_text(&table), "| one | two |\n| three | four |");
        let value = chunk_row("code_block", "pattern=#[x]", "pattern=[x]");
        assert_eq!(chunk_answer_source_text(&value), "pattern=#[x]\npattern=[x]");
    }

    #[test]
    fn shorter_route_is_not_covered_by_a_longer_route() {
        for original in ["GET /items/123", "GET   /items/123"] {
            let row = chunk_row("code_block", original, "GET /items");
            assert_eq!(chunk_answer_source_text(&row), format!("{original}\nGET /items"));
        }
        let routes = (0..32).map(|i| format!("GET /items/{i}")).collect::<Vec<_>>().join("\n");
        let extended = format!("{routes}\nGET /items");
        let row = chunk_row("code_block", &routes, &extended);
        assert!(chunk_answer_source_text(&row).ends_with("\nGET /items"));
    }

    #[test]
    fn long_russian_source_is_bounded_by_utf8_bytes_not_characters() {
        let russian = "Привет, мир! Это длинный русский источник. ".repeat(800);
        assert!(russian.len() > MAX_EVIDENCE_SOURCE_UTF8_BYTES * 2);
        let text = chunk_answer_source_text(&chunk_row("paragraph", &russian, &russian));
        assert_within_bound(&text);
        assert!(!text.is_empty());
        // A character cap would leave 16,000 chars = 32,000 bytes here.
        assert!(text.chars().count() < MAX_EVIDENCE_SOURCE_UTF8_BYTES);
    }

    #[test]
    fn long_ascii_source_is_bounded_by_utf8_bytes() {
        let ascii = "a".repeat(MAX_EVIDENCE_SOURCE_UTF8_BYTES * 2);
        let text = chunk_answer_source_text(&chunk_row("paragraph", &ascii, &ascii));
        assert_within_bound(&text);
        assert_eq!(text.len(), MAX_EVIDENCE_SOURCE_UTF8_BYTES);
    }

    #[test]
    fn byte_limit_preserves_unspaced_prose_but_not_partial_technical_tokens() {
        for (heading, prose) in [("説明:\n", "界"), ("説明:\n  ", "東京。"), ("", "東京。")]
        {
            let text = format!("{heading}{}", prose.repeat(6000));
            let prefix = bounded_utf8_prefix(&text, MAX_EVIDENCE_SOURCE_UTF8_BYTES);
            assert_eq!(bounded_evidence_text(&text), prefix);
        }
        for start in ["GET /", "NAME=", "NAME = "] {
            let text = format!("見出し\n{start}{}", "東京".repeat(3000));
            assert!(!bounded_evidence_text(&text).contains("東京"));
        }
    }

    #[test]
    fn source_unit_and_table_row_cannot_bypass_the_evidence_bound() {
        let russian = "Строка таблицы: значение параметра. ".repeat(1_000);
        for kind in ["source_unit", "table_row"] {
            let text = chunk_answer_source_text(&chunk_row(kind, &russian, &russian));
            assert_within_bound(&text);
            assert!(!text.is_empty(), "{kind} source must not be dropped by the bound");
        }
        // The table_row path reads normalized_text even when content is empty.
        let table = chunk_answer_source_text(&chunk_row("table_row", "", &russian));
        assert_within_bound(&table);
        assert!(!table.is_empty());
    }

    #[test]
    fn bounded_prefix_never_splits_a_code_point() {
        let text = "ё".repeat(10_000);
        let prefix = bounded_utf8_prefix(&text, MAX_EVIDENCE_SOURCE_UTF8_BYTES);
        assert!(prefix.len() <= MAX_EVIDENCE_SOURCE_UTF8_BYTES);
        assert!(text.is_char_boundary(prefix.len()));
        assert_eq!(prefix.len() % 2, 0);
    }
}
