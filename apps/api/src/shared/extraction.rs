use serde::{Deserialize, Serialize};

use self::table_markdown::parse_markdown_table_row;

pub mod chunking;
pub mod document_summary;
pub mod file_extract;
pub mod html_main_content;
pub mod image;
pub mod record_jsonl;
pub mod structured_document;
pub mod table_graph;
pub mod table_logical;
pub mod table_markdown;
pub mod table_summary;
pub mod tabular;
pub mod technical_facts;
pub mod text_like;
pub mod text_quality;
pub mod text_render;

/// An image extracted from a document (PDF, DOCX) during content parsing.
#[derive(Debug, Clone)]
pub struct ExtractedImage {
    pub page: usize,
    pub image_bytes: Vec<u8>,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExtractionLineSignal {
    Heading,
    ListItem,
    CodeFence,
    CodeLine,
    TableRow,
    EndpointCandidate,
    MetadataCandidate,
    SourceProfile,
    SourceUnit,
    Quote,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionLineHint {
    pub ordinal: i32,
    pub source_ordinals: Vec<i32>,
    pub page_number: Option<i32>,
    pub text: String,
    pub start_offset: Option<i32>,
    pub end_offset: Option<i32>,
    pub signals: Vec<ExtractionLineSignal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionStructureHints {
    pub lines: Vec<ExtractionLineHint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionSourceMetadata {
    pub source_format: String,
    pub page_count: Option<u32>,
    pub line_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ExtractionOutput {
    pub extraction_kind: String,
    pub content_text: String,
    pub page_count: Option<u32>,
    pub warnings: Vec<String>,
    pub source_metadata: ExtractionSourceMetadata,
    pub structure_hints: ExtractionStructureHints,
    pub source_map: serde_json::Value,
    pub provider_kind: Option<String>,
    pub model_name: Option<String>,
    pub usage_json: serde_json::Value,
    /// Images extracted from the document (PDF, DOCX). Empty for non-document formats.
    #[serde(skip)]
    pub extracted_images: Vec<ExtractedImage>,
}

#[derive(Debug, Clone)]
pub struct RawExtractionPage {
    pub page_number: Option<i32>,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ExtractionTextLayout {
    pub content_text: String,
    pub structure_hints: ExtractionStructureHints,
}

#[must_use]
pub fn build_text_layout(pages: &[RawExtractionPage]) -> ExtractionTextLayout {
    let mut content_text = String::new();
    let mut line_hints = Vec::<ExtractionLineHint>::new();
    let mut ordinal = 0_i32;
    let mut offset = 0_i32;

    for (page_index, page) in pages.iter().enumerate() {
        let mut in_code_fence = false;
        let mut in_canonical_table = false;
        if page_index > 0 && !content_text.is_empty() {
            content_text.push('\n');
            content_text.push('\n');
            offset = offset.saturating_add(2);
        }

        for (line_index, line) in page.lines.iter().enumerate() {
            if line_index > 0 {
                content_text.push('\n');
                offset = offset.saturating_add(1);
            }
            let start_offset = offset;
            content_text.push_str(line);
            offset = offset.saturating_add(i32::try_from(line.chars().count()).unwrap_or(i32::MAX));
            let code_fence = is_code_fence_line(line.trim());
            let indented_code = line.starts_with("    ") || line.starts_with('\t');
            let mut signals = infer_line_signals(line);
            if in_code_fence || indented_code || code_fence {
                signals.retain(|signal| *signal != ExtractionLineSignal::TableRow);
                if in_code_fence
                    && !code_fence
                    && !signals.contains(&ExtractionLineSignal::CodeLine)
                {
                    signals.push(ExtractionLineSignal::CodeLine);
                }
            } else {
                in_canonical_table |= is_canonical_table_start(line);
                if in_canonical_table && !signals.contains(&ExtractionLineSignal::TableRow) {
                    signals.push(ExtractionLineSignal::TableRow);
                }
            }
            line_hints.push(ExtractionLineHint {
                ordinal,
                source_ordinals: vec![ordinal],
                page_number: page.page_number,
                text: line.clone(),
                start_offset: Some(start_offset),
                end_offset: Some(offset),
                signals,
            });
            if in_canonical_table && line.trim() == "</table>" {
                in_canonical_table = false;
            }
            if code_fence {
                in_code_fence = !in_code_fence;
            }
            ordinal = ordinal.saturating_add(1);
        }
    }

    ExtractionTextLayout {
        content_text,
        structure_hints: ExtractionStructureHints { lines: line_hints },
    }
}

/// Removes NUL from extracted text and keeps every line hint's offsets aligned.
///
/// PostgreSQL text and JSONB cannot store NUL, and the structured chunker
/// compares line offsets with the normalized text. Removing NUL from one side
/// only would reject the revision as unsupported, so the text and its hints
/// are sanitized in one place before normalization.
pub fn sanitize_nul_text_and_hints(
    content_text: &mut String,
    structure_hints: &mut ExtractionStructureHints,
) {
    let has_nul = content_text.contains('\0')
        || structure_hints.lines.iter().any(|line| line.text.contains('\0'));
    if !has_nul {
        return;
    }

    let original = std::mem::take(content_text);
    let mut sanitized = String::with_capacity(original.len());
    let mut removed_before = Vec::with_capacity(original.chars().count() + 1);
    let mut removed = 0_i32;
    removed_before.push(0);
    for character in original.chars() {
        if character == '\0' {
            removed = removed.saturating_add(1);
        } else {
            sanitized.push(character);
        }
        removed_before.push(removed);
    }
    *content_text = sanitized;
    for line in &mut structure_hints.lines {
        line.text = line.text.replace('\0', "");
        line.start_offset = line.start_offset.map(|offset| shifted_offset(offset, &removed_before));
        line.end_offset = line.end_offset.map(|offset| shifted_offset(offset, &removed_before));
    }
}

fn shifted_offset(offset: i32, removed_before: &[i32]) -> i32 {
    let index =
        usize::try_from(offset).unwrap_or(usize::MAX).min(removed_before.len().saturating_sub(1));
    offset.saturating_sub(removed_before[index])
}

#[must_use]
pub fn build_text_layout_from_content(content_text: &str) -> ExtractionTextLayout {
    let pages = vec![RawExtractionPage {
        page_number: None,
        lines: content_text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .split('\n')
            .map(str::to_string)
            .collect(),
    }];
    build_text_layout(&pages)
}

#[must_use]
pub fn infer_line_signals(line: &str) -> Vec<ExtractionLineSignal> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut signals = Vec::<ExtractionLineSignal>::new();
    if is_heading_line(trimmed) {
        signals.push(ExtractionLineSignal::Heading);
    }
    if is_list_item_line(trimmed) {
        signals.push(ExtractionLineSignal::ListItem);
    }
    if is_code_fence_line(trimmed) {
        signals.push(ExtractionLineSignal::CodeFence);
    }
    if is_code_content_line(line, trimmed) {
        signals.push(ExtractionLineSignal::CodeLine);
    }
    if is_table_row_line(trimmed) && !line.starts_with("    ") && !line.starts_with('\t') {
        signals.push(ExtractionLineSignal::TableRow);
    }
    if is_endpoint_candidate_line(trimmed) {
        signals.push(ExtractionLineSignal::EndpointCandidate);
    }
    if is_metadata_candidate_line(trimmed) {
        signals.push(ExtractionLineSignal::MetadataCandidate);
    }
    if is_quote_line(trimmed) {
        signals.push(ExtractionLineSignal::Quote);
    }
    signals
}

fn is_heading_line(line: &str) -> bool {
    if is_table_row_line(line) || is_bracket_attribute(line) || slash_comment_body(line).is_some() {
        return false;
    }
    if line.starts_with('#') {
        return true;
    }
    // Punctuation-only code lines such as ");" or "}" carry no heading text.
    let has_letter = line.chars().any(|ch| ch.is_alphabetic());
    let word_count = line.split_whitespace().count();
    word_count > 0
        && word_count <= 12
        && !line.ends_with('.')
        && has_letter
        && line
            .chars()
            .all(|ch| !ch.is_alphabetic() || ch.is_uppercase() || ch.is_numeric() || ch == ' ')
}

fn is_list_item_line(line: &str) -> bool {
    line.starts_with("- ")
        || line.starts_with("* ")
        || line.starts_with("+ ")
        || line.split_once(' ').is_some_and(|(prefix, _)| {
            prefix.ends_with('.')
                && prefix[..prefix.len().saturating_sub(1)].chars().all(|ch| ch.is_ascii_digit())
        })
}

fn is_code_fence_line(line: &str) -> bool {
    line.starts_with("```")
}

fn is_code_content_line(original: &str, trimmed: &str) -> bool {
    original.starts_with("    ")
        || original.starts_with('\t')
        || is_bracket_attribute(trimmed)
        || slash_comment_body(trimmed).is_some()
        || trimmed.contains(" = ")
        || trimmed.contains(" => ")
        || trimmed.contains("::")
        || (trimmed.contains('{') && trimmed.contains('}'))
        || trimmed.ends_with(';')
}

fn is_table_row_line(line: &str) -> bool {
    is_markdown_table_line(line) || is_canonical_table_start(line)
}

/// True only for the declared canonical HTML-in-Markdown opening tag.
///
/// Arbitrary HTML tables in prose are not a consumer contract; they stay text.
#[must_use]
pub fn is_canonical_table_start(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with("<table data-irg-header-policy=\"")
        && trimmed.strip_suffix('>').is_some_and(|opening| !opening[1..].contains(['<', '>']))
}

fn is_markdown_table_line(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('|') || !trimmed.ends_with('|') {
        return false;
    }

    !parse_markdown_table_row(trimmed).is_empty()
}

pub(crate) fn is_bracket_attribute(line: &str) -> bool {
    (line.starts_with("#[") || line.starts_with("#![")) && line.ends_with(']')
}

pub(crate) fn slash_comment_body(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let tail = line.strip_prefix("//")?;
    if tail.split_whitespace().next().is_some_and(|token| {
        !tail.starts_with(char::is_whitespace)
            && !token.starts_with(['/', '!'])
            && token.contains('/')
    }) {
        return None;
    }
    Some(tail.strip_prefix('!').unwrap_or_else(|| tail.trim_start_matches('/')).trim_start())
}

pub(crate) fn address_tokens(line: &str) -> impl Iterator<Item = &str> {
    let mut after_method = false;
    slash_comment_body(line).unwrap_or(line).split_whitespace().filter(move |token| {
        let literal = technical_facts::trim_address_literal(token);
        let is_target = after_method && literal == "//";
        after_method = technical_facts::HTTP_METHODS.contains(&literal);
        is_target || slash_comment_body(literal).is_none()
    })
}

fn is_endpoint_candidate_line(line: &str) -> bool {
    if slash_comment_body(line).is_some() {
        return address_tokens(line).any(|token| {
            let token = technical_facts::trim_address_literal(token);
            token.starts_with('/') || token.starts_with("http://") || token.starts_with("https://")
        });
    }
    line.split_once(char::is_whitespace)
        .is_some_and(|(verb, _)| technical_facts::HTTP_METHODS.contains(&verb))
        || line.contains("http://")
        || line.contains("https://")
        || line.starts_with('/')
}

fn is_metadata_candidate_line(line: &str) -> bool {
    line.split_once(": ").is_some_and(|(label, value)| {
        !label.trim().is_empty()
            && label.trim().chars().count() <= 40
            && !value.trim().is_empty()
            && !label.contains("://")
    })
}

fn is_quote_line(line: &str) -> bool {
    line.starts_with('>')
        || ((line.starts_with('"') || line.starts_with('«'))
            && (line.ends_with('"') || line.ends_with('»')))
}

#[cfg(test)]
mod tests {
    use super::{
        ExtractionLineSignal, build_text_layout_from_content, infer_line_signals,
        sanitize_nul_text_and_hints,
    };

    #[test]
    fn nul_bytes_are_removed_from_text_and_hint_offsets() {
        let mut text = "a\0b\nc\0d".to_string();
        let mut hints = build_text_layout_from_content(&text).structure_hints;

        sanitize_nul_text_and_hints(&mut text, &mut hints);

        assert_eq!(text, "ab\ncd");
        assert_eq!(hints.lines[0].text, "ab");
        assert_eq!((hints.lines[0].start_offset, hints.lines[0].end_offset), (Some(0), Some(2)));
        assert_eq!(hints.lines[1].text, "cd");
        assert_eq!((hints.lines[1].start_offset, hints.lines[1].end_offset), (Some(3), Some(5)));
    }

    #[test]
    fn slash_comments_require_an_address_to_signal_an_endpoint() {
        let endpoint =
            |line| infer_line_signals(line).contains(&ExtractionLineSignal::EndpointCandidate);
        for line in [
            "//",
            "///",
            "//comment",
            "//!docs",
            "/// Describe the action.",
            "    // input/output",
            "//! Overview",
        ] {
            assert!(!endpoint(line), "{line}");
        }
        for line in [
            "/",
            "/health",
            "//host/path",
            "// GET /ready",
            "/// | GET | `/status` |",
            "// https://example.test",
        ] {
            assert!(endpoint(line), "{line}");
        }
    }

    #[test]
    fn single_column_markdown_table_lines_are_not_headings() {
        let header_signals = infer_line_signals("| col_1 |");
        let separator_signals = infer_line_signals("| --- |");
        let row_signals = infer_line_signals("| value |");

        assert!(header_signals.contains(&ExtractionLineSignal::TableRow));
        assert!(separator_signals.contains(&ExtractionLineSignal::TableRow));
        assert!(row_signals.contains(&ExtractionLineSignal::TableRow));

        assert!(!header_signals.contains(&ExtractionLineSignal::Heading));
        assert!(!separator_signals.contains(&ExtractionLineSignal::Heading));
        assert!(!row_signals.contains(&ExtractionLineSignal::Heading));
    }
}
