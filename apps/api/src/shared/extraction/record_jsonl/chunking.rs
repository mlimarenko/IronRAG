use super::rendering::{record_field_separator, split_record_fields};
use super::*;

const FIELDS_MARKER: &str = "fields: ";

/// Splits over-budget rendered record source units into multiple source-unit
/// blocks while keeping the record grammar owned by this module.
///
/// Chunking treats every `SourceUnit` as an atomic chunk. Wide structured
/// records therefore need to spill into multiple source units before chunk
/// windows are built; otherwise a single vector is forced to represent a large
/// heterogeneous object and late fields become harder to retrieve.
#[must_use]
pub fn split_large_record_units(
    blocks: &[StructuredBlockData],
    max_chars: usize,
) -> Vec<StructuredBlockData> {
    let max_chars = max_chars.max(1);
    let mut result = Vec::<StructuredBlockData>::with_capacity(blocks.len());
    for block in blocks {
        if block.block_kind != StructuredBlockKind::SourceUnit
            || block.normalized_text.chars().count() <= max_chars
        {
            result.push(block.clone());
            continue;
        }
        let segments = split_record_unit_segments(&block.text, &block.normalized_text, max_chars);
        if segments.len() < 2 {
            result.push(block.clone());
            continue;
        }
        for segment in segments {
            if segment.text.trim().is_empty() && segment.normalized_text.trim().is_empty() {
                continue;
            }
            result.push(StructuredBlockData {
                block_id: uuid::Uuid::now_v7(),
                ordinal: 0,
                block_kind: StructuredBlockKind::SourceUnit,
                text: segment.text,
                normalized_text: segment.normalized_text,
                heading_trail: block.heading_trail.clone(),
                section_path: block.section_path.clone(),
                page_number: block.page_number,
                // Segments repeat the record header rather than remaining a
                // contiguous substring. Provenance verifies the field-aware
                // excerpt against this original record anchor.
                source_span: block.source_span.clone(),
                parent_block_id: block.parent_block_id,
                table_coordinates: None,
                code_language: None,
                is_boilerplate: block.is_boilerplate,
            });
        }
    }
    for (index, block) in result.iter_mut().enumerate() {
        block.ordinal = i32::try_from(index).unwrap_or(i32::MAX);
    }
    result
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordUnitSegment {
    text: String,
    normalized_text: String,
}

fn split_record_unit_segments(
    text: &str,
    normalized_text: &str,
    max_chars: usize,
) -> Vec<RecordUnitSegment> {
    let Some((header, fields_body)) = text.split_once(FIELDS_MARKER) else {
        return vec![RecordUnitSegment {
            text: text.to_string(),
            normalized_text: normalized_text.to_string(),
        }];
    };
    let Some((normalized_header, normalized_fields_body)) =
        normalized_text.split_once(FIELDS_MARKER)
    else {
        return vec![RecordUnitSegment {
            text: text.to_string(),
            normalized_text: normalized_text.to_string(),
        }];
    };

    let fields = split_record_fields(fields_body);
    let normalized_fields = split_record_fields(normalized_fields_body);
    if fields.len() < 2 || normalized_fields.len() != fields.len() {
        return vec![RecordUnitSegment {
            text: text.to_string(),
            normalized_text: normalized_text.to_string(),
        }];
    }

    let segment = |range: std::ops::Range<usize>| RecordUnitSegment {
        text: render_record_unit_segment_text(header, &fields[range.clone()]),
        normalized_text: render_record_unit_segment_text(
            normalized_header,
            &normalized_fields[range],
        ),
    };
    let mut segments = Vec::new();
    let header_chars = header.chars().count() + FIELDS_MARKER.len();
    let mut start = 0;
    let mut field_chars = 0;
    let mut multiline = false;
    for (index, field) in fields.iter().enumerate() {
        let chars = field.chars().count();
        let has_newline = field.contains('\n');
        // A multiline field changes every separator in its segment.
        let separators = (index - start) * record_field_separator(multiline || has_newline).len();
        if index > start && header_chars + field_chars + chars + separators > max_chars {
            segments.push(segment(start..index));
            start = index;
            field_chars = 0;
            multiline = false;
        }
        field_chars += chars;
        multiline |= has_newline;
    }
    segments.push(segment(start..fields.len()));
    segments
}

fn render_record_unit_segment_text(header: &str, fields: &[&str]) -> String {
    let separator = record_field_separator(fields.iter().any(|field| field.contains('\n')));
    format!("{header}{FIELDS_MARKER}{}", fields.join(separator))
}

#[test]
fn multiline_field_changes_all_separators_at_character_boundary() {
    let source = "[unit_ordinal=0] fields: a=ж\n;\nb=д\n;\nc=в\n# примечание";
    let normalized = source.replace('ж', "Ж");
    let segments = split_record_unit_segments(source, &normalized, source.chars().count() - 1);
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].normalized_text, "[unit_ordinal=0] fields: a=Ж; b=д");
    assert_eq!(segments[1].text, "[unit_ordinal=0] fields: c=в\n# примечание");
    assert!(segments.iter().all(|segment| is_record_unit_excerpt(source, &segment.text)));
    let exact = split_record_unit_segments(source, &normalized, source.chars().count());
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].text, source);
}

/// Verifies a generated record segment against its covering source unit.
/// Only a repeated header and contiguous, verbatim fields are accepted.
pub(crate) fn is_record_unit_excerpt(source: &str, excerpt: &str) -> bool {
    let Some((header, fields)) = source.trim().split_once(FIELDS_MARKER) else {
        return false;
    };
    let Some((excerpt_header, excerpt_fields)) = excerpt.trim().split_once(FIELDS_MARKER) else {
        return false;
    };
    if header != excerpt_header {
        return false;
    }
    let fields = split_record_fields(fields);
    let excerpt_fields = split_record_fields(excerpt_fields);
    !excerpt_fields.is_empty()
        && excerpt_fields.len() <= fields.len()
        && fields.windows(excerpt_fields.len()).any(|window| window == excerpt_fields)
}

/// Returns a bounded, field-aware excerpt for the shared `render_record_unit`
/// grammar. Matching fields stay verbatim; no field name or corpus term is
/// special-cased.
#[must_use]
pub fn focused_record_unit_excerpt(
    text: &str,
    focus_terms: &[String],
    max_chars: usize,
) -> Option<String> {
    let trimmed = text.trim();
    let (header, fields, normalized_focus) =
        prepare_focused_excerpt(trimmed, focus_terms, max_chars)?;
    if trimmed.chars().count() <= max_chars {
        return Some(trimmed.to_string());
    }
    let scored = score_record_fields(&fields, &normalized_focus);
    let selected = select_excerpt_fields(header, &fields, &scored, max_chars);
    fit_excerpt_to_budget(header, &fields, &scored, selected, max_chars)
}

/// Header, matching field lines, and normalized focus terms prepared for
/// excerpt scoring. The tuple keeps the three borrowed pieces together under one
/// name because they are produced and consumed as a unit.
type FocusedExcerptFields<'text> = (&'text str, Vec<&'text str>, Vec<String>);

fn prepare_focused_excerpt<'text>(
    trimmed: &'text str,
    focus_terms: &[String],
    max_chars: usize,
) -> Option<FocusedExcerptFields<'text>> {
    if trimmed.is_empty() || max_chars == 0 {
        return None;
    }
    if trimmed.chars().count() <= max_chars {
        return Some((trimmed, Vec::new(), Vec::new()));
    }
    let (header, fields_body) = trimmed.split_once(FIELDS_MARKER)?;
    let fields = split_record_fields(fields_body)
        .into_iter()
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .collect::<Vec<_>>();
    let normalized_focus = focus_terms
        .iter()
        .map(|term| term.trim().to_lowercase())
        .filter(|term| term.chars().count() >= 2)
        .collect::<Vec<_>>();
    (!fields.is_empty() && !normalized_focus.is_empty()).then_some((
        header,
        fields,
        normalized_focus,
    ))
}

fn score_record_fields(fields: &[&str], normalized_focus: &[String]) -> Vec<(usize, usize)> {
    let mut scored = fields
        .iter()
        .enumerate()
        .filter_map(|(index, field)| {
            let lowered = field.to_lowercase();
            let score = normalized_focus
                .iter()
                .filter(|term| lowered.contains(term.as_str()))
                .map(|term| term.chars().count().min(24))
                .sum::<usize>();
            (score > 0).then_some((index, score))
        })
        .collect::<Vec<_>>();
    scored.sort_by(|(left_index, left_score), (right_index, right_score)| {
        right_score.cmp(left_score).then_with(|| left_index.cmp(right_index))
    });
    scored
}

fn select_excerpt_fields(
    header: &str,
    fields: &[&str],
    scored: &[(usize, usize)],
    max_chars: usize,
) -> BTreeSet<usize> {
    let mut selected = BTreeSet::new();
    for (index, _) in scored {
        selected.insert(*index);
        selected.extend(index.checked_sub(1));
        selected.extend((index + 1 < fields.len()).then_some(index + 1));
        if render_record_unit_excerpt_text(header, fields, &selected).chars().count() >= max_chars {
            break;
        }
    }
    selected
}

fn fit_excerpt_to_budget(
    header: &str,
    fields: &[&str],
    scored: &[(usize, usize)],
    mut selected: BTreeSet<usize>,
    max_chars: usize,
) -> Option<String> {
    while !selected.is_empty() {
        let rendered = render_record_unit_excerpt_text(header, fields, &selected);
        if rendered.chars().count() <= max_chars {
            return Some(rendered);
        }
        selected.remove(&lowest_priority_selected_field(&selected, scored)?);
    }
    None
}

fn lowest_priority_selected_field(
    selected: &BTreeSet<usize>,
    scored: &[(usize, usize)],
) -> Option<usize> {
    selected
        .iter()
        .copied()
        .rfind(|index| !scored.iter().any(|(scored_index, _)| scored_index == index))
        .or_else(|| selected.iter().next_back().copied())
}

fn render_record_unit_excerpt_text(
    header: &str,
    fields: &[&str],
    selected: &BTreeSet<usize>,
) -> String {
    let selected_fields =
        selected.iter().filter_map(|index| fields.get(*index).copied()).collect::<Vec<_>>();
    render_record_unit_segment_text(header, &selected_fields)
}
