use super::rendering::{parse_value_timestamp_string, split_record_fields};
use super::*;

/// Inclusive bounds of the rendered record headers. A field or a quoted
/// example in the body can contain `occurred_at=` without dating the record.
#[must_use]
pub fn extract_chunk_temporal_bounds(text: &str) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let mut times = text.lines().filter_map(|line| {
        let (header, _) = line.trim_start().strip_prefix('[')?.split_once(']')?;
        header
            .split(|c: char| c.is_whitespace() || c == '|')
            .find_map(|field| parse_value_timestamp_string(field.strip_prefix("occurred_at=")?))
    });
    let first = times.next()?;
    Some(times.fold((first, first), |(min, max), ts| (min.min(ts), max.max(ts))))
}

/// Projects a rendered `source_unit` line into a values-only, scaffolding-free
/// text suitable for graph extraction. Search and embeddings keep the full
/// field-aware rendered text; only the graph LLM is fed this projection, so the
/// knowledge graph anchors on real record VALUES (names, identifiers, paths,
/// places) instead of the renderer's machine scaffolding.
///
/// Dropped, because they are bookkeeping rather than knowledge: the
/// `[unit_ordinal=N occurred_at=ISO]` header, the dotted-path field KEYS (the
/// `key.path=` left-hand side of each leaf — already structural metadata, not
/// content), and any timestamp-shaped VALUE (already captured as the chunk's
/// normalized `occurred_at`/`occurred_until` temporal bounds, so it must not also
/// become an entity node).
///
/// Fully format- and schema-agnostic: it keys off the structural shape
/// guaranteed by `render_record_unit` — the literal `fields: ` boundary, the
/// field separator (`; ` normally, or a standalone `;` line when annotations
/// are present), and the first `=` per field. Values that contain the field
/// delimiter `; `, newlines, edge whitespace, control characters or ambiguous
/// quotes are serialized as JSON strings with Unicode-escaped delimiters;
/// simple values pass through verbatim. Path segments are sanitized to
/// alnum/`_`/`-`, so a key never contains `=`, and a value's own `=`, e.g. in
/// a URL, survives. No field name is ever special-cased.
///
/// Returns `None` when the projection has no non-timestamp value left (e.g. a
/// record whose only leaves were timestamps), so the caller skips an empty graph
/// chunk rather than feeding bare scaffolding.
#[must_use]
pub fn project_record_unit_values_for_graph(text: &str) -> Option<String> {
    if text.contains("\n;\n") {
        return project_record_field_values(text);
    }
    let value_lines = text.lines().filter_map(project_record_field_values).collect::<Vec<_>>();
    (!value_lines.is_empty()).then(|| value_lines.join("\n"))
}

pub(crate) fn record_unit_parts(unit: &str) -> (Option<&str>, &str) {
    let unit = unit.trim();
    unit.strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .map_or((None, unit), |(header, body)| (Some(header.trim()), body.trim_start()))
}

/// Scalar values occupy the first line; subsequent lines are config comments.
pub(crate) fn record_field_pairs(unit: &str) -> impl Iterator<Item = (&str, &str)> {
    let (_, body) = record_unit_parts(unit);
    split_record_fields(body.strip_prefix("fields: ").unwrap_or_default())
        .into_iter()
        .filter_map(|field| field.lines().next())
        .filter_map(|field| field.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
        .filter(|(key, value)| !key.is_empty() && !value.is_empty())
}

fn project_record_field_values(unit: &str) -> Option<String> {
    let values = record_field_pairs(unit)
        .map(|(_, value)| value)
        .filter(|value| parse_value_timestamp_string(value).is_none())
        .collect::<Vec<_>>();
    (!values.is_empty()).then(|| values.join("; "))
}
