use crate::shared::extraction::{
    ExtractionLineHint, ExtractionLineSignal, ExtractionStructureHints,
    build_text_layout_from_content,
};

fn first_token(text: &str) -> Option<&str> {
    text.split_whitespace().next()
}

fn last_token(text: &str) -> Option<&str> {
    text.split_whitespace().last()
}

fn is_protocol_split(left: &str, right: &str) -> bool {
    matches!(left, "http" | "https") && right.starts_with("://")
}

fn is_path_continuation(left: &str, right: &str) -> bool {
    (left.starts_with('/') || left.contains("://")) && right.starts_with('/')
}

fn is_ascii_fragment_split(left: &str, right: &str, isolated: bool) -> bool {
    if !left.is_ascii() || !right.is_ascii() {
        return false;
    }
    if left.len() > 32 || right.len() > 32 {
        return false;
    }

    let Some(left_last) = left.chars().last() else {
        return false;
    };
    let Some(right_first) = right.chars().next() else {
        return false;
    };

    let left_joinable = left_last.is_ascii_lowercase()
        || left_last.is_ascii_digit()
        || matches!(left_last, '_' | '/' | ':' | '.');
    let right_joinable =
        right_first.is_ascii_lowercase() || right_first.is_ascii_digit() || right_first == '_';
    if !left_joinable || !right_joinable {
        return false;
    }

    if left.chars().all(|ch| !ch.is_ascii_lowercase()) {
        return false;
    }

    // Short lowercase tokens alone are not evidence of a split inside prose.
    // Inline identifiers need an underscore or a camel-case boundary.
    let camel_tail = left
        .rfind(|ch: char| ch.is_ascii_uppercase())
        .is_some_and(|index| index > 0 && left.len() - index <= 3);
    let left_all_lower_or_digits =
        left.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    if right_first == '_' {
        return left_all_lower_or_digits || camel_tail;
    }
    let short_head = left_all_lower_or_digits && left.len() <= 4;
    let right_camel_boundary = right
        .find(|ch: char| ch.is_ascii_uppercase())
        .filter(|_| right.len() <= 8 && right_first.is_ascii_lowercase());
    let short_fragment =
        right.len() <= 5 && right.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    if camel_tail || (isolated && short_head) {
        return short_fragment || right_camel_boundary.is_some();
    }
    short_head && right_camel_boundary == Some(1)
}

fn line_has_structural_boundary_signal(line: &ExtractionLineHint) -> bool {
    line.signals.iter().any(|signal| {
        matches!(
            signal,
            ExtractionLineSignal::EndpointCandidate
                | ExtractionLineSignal::TableRow
                | ExtractionLineSignal::MetadataCandidate
                | ExtractionLineSignal::ListItem
        )
    })
}

fn line_has_ascii_structural_action_shape(text: &str) -> bool {
    let mut tokens = text.split_whitespace();
    let Some(first) = tokens.next() else {
        return false;
    };
    let Some(_) = tokens.next() else {
        return false;
    };
    let first = first
        .trim_matches(|ch: char| ch.is_ascii_punctuation() && !matches!(ch, '/' | '.' | '-' | '_'));
    if first.is_empty() || !first.is_ascii() {
        return false;
    }
    let first_action_like = first.starts_with('/')
        || first.starts_with("./")
        || first.contains('-')
        || first.contains('.')
        || first.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    first_action_like && text.split_whitespace().skip(1).any(is_structural_argument_token)
}

fn is_structural_argument_token(token: &str) -> bool {
    token.contains("://")
        || token.starts_with('/')
        || token.starts_with("./")
        || token.starts_with('-')
        || token.starts_with('+')
        || token.contains('=')
}

fn is_independent_structural_line_boundary(
    previous: &ExtractionLineHint,
    current: &ExtractionLineHint,
) -> bool {
    line_has_structural_boundary_signal(previous)
        || line_has_structural_boundary_signal(current)
        || line_has_ascii_structural_action_shape(previous.text.trim())
        || line_has_ascii_structural_action_shape(current.text.trim())
}

fn should_join_without_separator(
    previous: &ExtractionLineHint,
    current: &ExtractionLineHint,
) -> bool {
    if previous.signals.iter().chain(&current.signals).any(|signal| {
        matches!(
            signal,
            ExtractionLineSignal::CodeFence
                | ExtractionLineSignal::CodeLine
                | ExtractionLineSignal::Heading
        )
    }) {
        return false;
    }
    let previous_text = previous.text.trim();
    let current_text = current.text.trim();
    let Some(left) = last_token(previous_text) else {
        return false;
    };
    let Some(right) = first_token(current_text) else {
        return false;
    };

    if is_protocol_split(left, right) || is_path_continuation(left, right) {
        return true;
    }
    if is_independent_structural_line_boundary(previous, current) {
        return false;
    }
    is_ascii_fragment_split(left, right, previous_text == left && current_text == right)
}

#[derive(Debug, Clone)]
pub struct PreStructuringNormalization {
    pub normalized_text: String,
    pub normalization_profile: String,
    pub structure_hints: ExtractionStructureHints,
}

fn normalize_line_text(mut line: ExtractionLineHint) -> ExtractionLineHint {
    line.text =
        if line.text.trim().is_empty() { String::new() } else { line.text.trim_end().to_string() };
    line
}

fn merge_line_into_previous(previous: &mut ExtractionLineHint, current: ExtractionLineHint) {
    previous.text.push_str(current.text.trim());
    previous.source_ordinals.extend(current.source_ordinals);
    previous.source_ordinals.sort_unstable();
    previous.source_ordinals.dedup();
    previous.signals.extend(current.signals);
    previous.signals.sort_unstable_by_key(|signal| *signal as u8);
    previous.signals.dedup();
}

fn repair_structured_lines(
    source_hints: ExtractionStructureHints,
) -> (Vec<ExtractionLineHint>, usize) {
    let mut repaired_lines = Vec::<ExtractionLineHint>::new();
    let mut joined_line_count = 0_usize;

    for line in source_hints.lines {
        let current = normalize_line_text(line);
        if current.text.is_empty() {
            repaired_lines.push(current);
            continue;
        }

        let should_join = repaired_lines.last().is_some_and(|previous| {
            previous.page_number == current.page_number
                && should_join_without_separator(previous, &current)
        });
        if should_join && let Some(previous) = repaired_lines.last_mut() {
            merge_line_into_previous(previous, current);
            joined_line_count = joined_line_count.saturating_add(1);
        } else {
            repaired_lines.push(current);
        }
    }
    (repaired_lines, joined_line_count)
}

fn render_normalized_lines(lines: &mut [ExtractionLineHint]) -> String {
    let mut normalized_text = String::new();
    let mut offset = 0_i32;
    for (index, line) in lines.iter_mut().enumerate() {
        if index > 0 {
            normalized_text.push('\n');
            offset = offset.saturating_add(1);
        }
        let start_offset = offset;
        normalized_text.push_str(&line.text);
        offset =
            offset.saturating_add(i32::try_from(line.text.chars().count()).unwrap_or(i32::MAX));
        line.ordinal = i32::try_from(index).unwrap_or(i32::MAX);
        line.start_offset = Some(start_offset);
        line.end_offset = Some(offset);
    }
    normalized_text
}

#[must_use]
pub fn normalize_for_structured_preparation(
    content: &str,
    structure_hints: Option<&ExtractionStructureHints>,
) -> PreStructuringNormalization {
    let source_hints = structure_hints
        .cloned()
        .unwrap_or_else(|| build_text_layout_from_content(content).structure_hints);
    let (mut repaired_lines, joined_line_count) = repair_structured_lines(source_hints);
    let normalized_text = render_normalized_lines(&mut repaired_lines);

    PreStructuringNormalization {
        normalized_text,
        normalization_profile: if joined_line_count == 0 {
            "pre_structuring_verbatim_v1".to_string()
        } else {
            "pre_structuring_layout_repair_v1".to_string()
        },
        structure_hints: ExtractionStructureHints { lines: repaired_lines },
    }
}

#[must_use]
pub fn repair_technical_layout_noise(content: &str) -> String {
    let (lines, _) =
        repair_structured_lines(build_text_layout_from_content(content).structure_hints);
    let mut rendered = String::with_capacity(content.len());
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            rendered.push('\n');
        }
        if line.signals.contains(&ExtractionLineSignal::CodeLine)
            || line.signals.contains(&ExtractionLineSignal::CodeFence)
        {
            rendered.push_str(&line.text);
        } else {
            rendered.push_str(&repair_structural_display_line(&line.text));
        }
    }
    if rendered.ends_with('\n') {
        rendered.pop();
    }
    rendered
}

/// Ignore only layout that the block builder removes. Never use this comparison
/// to infer offsets: the caller must already have the source interval.
pub(crate) fn matches_block_layout(source: &str, prepared: &str) -> bool {
    let mut expected = prepared.lines().map(str::trim).filter(|line| !line.is_empty());
    for line in source.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if super::is_code_fence_line(line) {
            continue;
        }
        let Some(next) = expected.next() else { return false };
        if line != next {
            let body = line.trim_start_matches('#');
            if !(1..=6).contains(&(line.len() - body.len()))
                || !body.starts_with(char::is_whitespace)
                || body.trim_start() != next
            {
                return false;
            }
        }
    }
    expected.next().is_none()
}

fn repair_structural_display_line(line: &str) -> String {
    let tokens = line.split_whitespace().collect::<Vec<_>>();
    let mut repaired = Vec::<String>::new();
    let mut changed = false;
    for (index, token) in tokens.iter().copied().enumerate() {
        let previous = index.checked_sub(1).and_then(|previous| tokens.get(previous)).copied();
        let next = tokens.get(index + 1).copied();
        let expanded = expand_concatenated_display_token(token, previous, next);
        changed |= expanded.len() != 1 || expanded.first().is_none_or(|value| value != token);
        repaired.extend(expanded);
    }
    if changed { repaired.join(" ") } else { line.to_string() }
}

fn expand_concatenated_display_token(
    token: &str,
    previous: Option<&str>,
    next: Option<&str>,
) -> Vec<String> {
    if let Some((left, right)) = split_repeated_short_prefix_token(token, previous, next) {
        return vec![left, right];
    }
    if let Some((left, right)) = split_concatenated_path_like_token(token) {
        return vec![left, right];
    }
    vec![token.to_string()]
}

fn split_repeated_short_prefix_token(
    token: &str,
    previous: Option<&str>,
    next: Option<&str>,
) -> Option<(String, String)> {
    let previous = previous?
        .trim_matches(|ch: char| ch.is_ascii_punctuation() && !matches!(ch, '/' | '.' | '-' | '_'));
    let next = next?;
    if !is_structural_argument_token(next)
        || previous.chars().count() > 4
        || !ascii_lower_alnum(previous)
        || !ascii_lower_alnum(token)
    {
        return None;
    }

    for prefix_len in (2..=3).rev() {
        let prefix = token.get(..prefix_len)?;
        let suffix = token.get(prefix_len..)?;
        if previous.starts_with(prefix) && suffix.chars().count() >= 3 {
            return Some((prefix.to_string(), suffix.to_string()));
        }
    }
    None
}

fn split_concatenated_path_like_token(token: &str) -> Option<(String, String)> {
    if token.contains("://") {
        return None;
    }
    for (index, character) in token.char_indices().skip(1) {
        if character != '/' {
            continue;
        }
        let (left, right) = token.split_at(index);
        if path_segment_has_file_marker(left)
            && right.get(1..).is_some_and(|suffix| suffix.contains('/'))
            && path_segment_has_file_marker(right)
        {
            return Some((left.to_string(), right.to_string()));
        }
    }
    None
}

fn path_segment_has_file_marker(token: &str) -> bool {
    token
        .rsplit('/')
        .next()
        .is_some_and(|segment| segment.contains('.') && segment.chars().any(char::is_alphanumeric))
}

fn ascii_lower_alnum(token: &str) -> bool {
    !token.is_empty() && token.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use crate::shared::extraction::{ExtractionLineHint, ExtractionStructureHints};

    use super::{normalize_for_structured_preparation, repair_technical_layout_noise};

    #[test]
    fn markdown_chunk_preserves_line_breaks_inside_code_and_after_headings() {
        let text = "# mode\nfast\n\n```python\nimport time\nfrom app import run\n/a\n/b\n  cat /etc/app.d/conf/main.toml\n```\npageNu\nmber";
        let expected = text.replace("pageNu\nmber", "pageNumber");
        let result = normalize_for_structured_preparation(text, None);
        assert_eq!(result.normalized_text, expected);
        assert_eq!(repair_technical_layout_noise(text), expected);
        let line = &result.structure_hints.lines[5];
        assert_eq!(line.text, "from app import run");
        assert_eq!(line.start_offset, Some(expected.find("from").unwrap() as i32));
    }

    #[test]
    fn wrapped_prose_preserves_words_and_source_line_offsets() {
        let text = "The purpose of\nthe test is to\nkeep words apart. The\ngoal is clarity.";
        let normalized = normalize_for_structured_preparation(text, None);
        assert_eq!(normalized.normalized_text, text);
        assert_eq!(repair_technical_layout_noise(text), text);
        assert_eq!(normalized.structure_hints.lines[1].start_offset, Some(15));
        assert_eq!(normalized.structure_hints.lines[2].source_ordinals, [2]);
        assert_eq!(
            repair_technical_layout_noise("Read pageNu\nmber before number\n_starting here."),
            "Read pageNumber before number_starting here."
        );
        assert_eq!(
            repair_technical_layout_noise(
                "Read pag\neNumber and pageNu\nmberId before you use\ngetUser here."
            ),
            "Read pageNumber and pageNumberId before you use\ngetUser here."
        );
    }

    #[test]
    fn repair_technical_layout_noise_joins_ascii_identifier_fragments() {
        let repaired = repair_technical_layout_noise(
            "pageNu\nmber\nwithCar\nds\nnumber\n_starting\ninte\nger\nboo\nlean",
        );

        assert!(repaired.contains("pageNumber"));
        assert!(repaired.contains("withCards"));
        assert!(repaired.contains("number_starting"));
        assert!(repaired.contains("integer"));
        assert!(repaired.contains("boolean"));
    }

    #[test]
    fn slash_comments_are_not_wrapped_path_fragments() {
        let text = "//!\n//! # Overview\n///\n/// GET /items\n// GET /reports\n// GET /users";
        assert_eq!(normalize_for_structured_preparation(text, None).normalized_text, text);
        assert_eq!(repair_technical_layout_noise(text), text);
    }

    #[test]
    fn repair_technical_layout_noise_joins_protocol_and_paths() {
        let repaired = repair_technical_layout_noise(
            "http\n://example.invalid:8080/records-api/rest/v1/items\n/bypage\n/system/info",
        );

        assert!(repaired.contains("http://example.invalid:8080/records-api/rest/v1/items/bypage"));
        assert!(repaired.contains("/system/info"));
    }

    #[test]
    fn repair_technical_layout_noise_does_not_join_uppercase_headings() {
        let repaired = repair_technical_layout_noise("REST\nAPI\nGET");

        assert_eq!(repaired, "REST\nAPI\nGET");
    }

    #[test]
    fn repair_technical_layout_noise_preserves_independent_structural_lines() {
        let repaired = repair_technical_layout_noise(
            "axis ax\nbeta https://example.invalid/group/item.ext -p /tmp/item.ext",
        );

        assert!(repaired.contains("axis ax\nbeta "));
        assert!(!repaired.contains("axbeta"));
    }

    #[test]
    fn repair_technical_layout_noise_splits_fused_structural_tokens() {
        let repaired = repair_technical_layout_noise(
            "axis axbeta https://example.invalid/group/item.ext -p /tmp/item.ext\n\
             mark +x /tmp/item.ext/tmp/item.ext",
        );

        assert!(repaired.contains("axis ax beta "));
        assert!(repaired.contains("mark +x /tmp/item.ext /tmp/item.ext"));
    }

    fn line_hint(ordinal: i32, page_number: i32, text: &str) -> ExtractionLineHint {
        ExtractionLineHint {
            ordinal,
            source_ordinals: vec![ordinal],
            page_number: Some(page_number),
            text: text.to_string(),
            start_offset: None,
            end_offset: None,
            signals: Vec::new(),
        }
    }

    #[test]
    fn normalize_for_structured_preparation_records_layout_repair_metadata() {
        let normalized = normalize_for_structured_preparation(
            "",
            Some(&ExtractionStructureHints {
                lines: vec![line_hint(0, 1, "pageNu"), line_hint(1, 1, "mber")],
            }),
        );

        assert_eq!(normalized.normalization_profile, "pre_structuring_layout_repair_v1");
        assert_eq!(normalized.structure_hints.lines[0].ordinal, 0);
        assert_eq!(normalized.structure_hints.lines[0].start_offset, Some(0));
        assert_eq!(normalized.structure_hints.lines[0].end_offset, Some(10));
    }

    #[test]
    fn normalize_for_structured_preparation_preserves_page_boundaries() {
        let normalized = normalize_for_structured_preparation(
            "",
            Some(&ExtractionStructureHints {
                lines: vec![
                    line_hint(0, 1, "pageNu"),
                    line_hint(1, 1, "mber"),
                    line_hint(2, 2, "withCar"),
                    line_hint(3, 2, "ds"),
                ],
            }),
        );

        assert_eq!(normalized.normalized_text, "pageNumber\nwithCards");
        assert_eq!(normalized.structure_hints.lines[0].page_number, Some(1));
        assert_eq!(normalized.structure_hints.lines[1].page_number, Some(2));
        assert_eq!(normalized.structure_hints.lines[0].source_ordinals, vec![0, 1]);
        assert_eq!(normalized.structure_hints.lines[1].source_ordinals, vec![2, 3]);
    }
}
