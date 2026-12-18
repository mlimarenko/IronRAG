use super::*;

/// Shared renderer over the common record stream. Every wire format funnels
/// here so JSON/YAML/JSONL all get identical field-aware rendering, the
/// cross-record schema profile, and temporal bounds. No second renderer.
pub(super) fn render_record_stream(
    records: &[Map<String, Value>],
    comment_context: Option<(&str, ConfigSyntax, &[config_comments::ConfigCommentRun])>,
) -> Result<ExtractionOutput> {
    if records.is_empty() {
        return Err(anyhow!("record stream payload contains no records"));
    }
    let mut profile = RecordSourceProfile::default();
    let mut remaining = MAX_PROJECTED_FIELD_BYTES;
    let mut fields_by_record = Vec::with_capacity(records.len());
    let mut timestamps = Vec::with_capacity(records.len());
    for object in records {
        let (fields, shape) = render_generic_fields(object, &mut remaining)?;
        timestamps.push(shape.occurred_at);
        profile.observe(object, shape);
        fields_by_record.push(fields);
    }
    let document_header_text = comment_context
        .and_then(|(raw_text, syntax, runs)| extract_document_header_text(raw_text, syntax, runs));
    let comments_by_field =
        comment_context.filter(|(_, _, runs)| !runs.is_empty()).map(|(raw_text, syntax, runs)| {
            anchor_comment_runs(raw_text, syntax, runs, &fields_by_record)
        });

    let mut rendered_lines = Vec::<String>::with_capacity(
        records.len() + 1 + usize::from(document_header_text.is_some()),
    );
    let mut hints = Vec::<ExtractionLineHint>::new();
    let mut offset = 0_i32;

    push_rendered_line(
        &mut rendered_lines,
        &mut hints,
        &mut offset,
        profile.render_header(),
        Vec::new(),
        vec![ExtractionLineSignal::SourceProfile, ExtractionLineSignal::MetadataCandidate],
    );
    if let Some(document_header_text) = document_header_text {
        push_rendered_line(
            &mut rendered_lines,
            &mut hints,
            &mut offset,
            document_header_text,
            Vec::new(),
            Vec::new(),
        );
    }
    for (index, (occurred_at, mut fields)) in
        timestamps.into_iter().zip(fields_by_record).enumerate()
    {
        if let Some(comments) = &comments_by_field {
            for (field, lines) in fields.iter_mut().zip(&comments[index]) {
                for line in lines {
                    field.push('\n');
                    field.push_str(line);
                }
            }
        }
        push_rendered_line(
            &mut rendered_lines,
            &mut hints,
            &mut offset,
            render_record_unit_from_fields(occurred_at, index, &fields)?,
            vec![i32::try_from(index).unwrap_or(i32::MAX)],
            vec![ExtractionLineSignal::SourceUnit],
        );
    }

    Ok(ExtractionOutput {
        extraction_kind: RECORD_JSONL_SOURCE_FORMAT.to_string(),
        content_text: rendered_lines.join("\n"),
        page_count: None,
        warnings: Vec::new(),
        source_metadata: ExtractionSourceMetadata {
            source_format: RECORD_JSONL_SOURCE_FORMAT.to_string(),
            page_count: None,
            line_count: i32::try_from(hints.len()).unwrap_or(i32::MAX),
        },
        structure_hints: ExtractionStructureHints { lines: hints },
        source_map: serde_json::json!({
            "adapter": RECORD_JSONL_SOURCE_FORMAT,
            "recordCount": profile.record_count,
            "sourceProfile": profile.to_json(),
        }),
        provider_kind: None,
        model_name: None,
        usage_json: serde_json::json!({}),
        extracted_images: Vec::new(),
    })
}

/// Shape-based, key-agnostic profile across a heterogeneous record stream.
///
/// Records may come from any system with arbitrary, irregular, deeply-nested
/// schemas. The profile never assumes a key name: it counts records, tracks
/// how often each top-level key path appears (so heterogeneous schemas are
/// observable), counts records carrying free text, and aggregates the temporal
/// span from value-shaped timestamps detected anywhere in each record.
#[derive(Debug, Default)]
struct RecordSourceProfile {
    record_count: usize,
    text_record_count: usize,
    key_coverage: BTreeMap<String, usize>,
    time_start: Option<DateTime<Utc>>,
    time_end: Option<DateTime<Utc>>,
}

impl RecordSourceProfile {
    fn observe(&mut self, record: &Map<String, Value>, shape: RecordShape) {
        self.record_count += 1;
        if shape.has_free_text {
            self.text_record_count += 1;
        }
        for key in record.keys() {
            *self.key_coverage.entry(sanitize_field_path_segment(key)).or_default() += 1;
        }
        if let Some(occurred_at) = shape.occurred_at {
            self.time_start = Some(self.time_start.map_or(occurred_at, |c| c.min(occurred_at)));
            self.time_end = Some(self.time_end.map_or(occurred_at, |c| c.max(occurred_at)));
        }
    }

    fn render_header(&self) -> String {
        let mut parts = vec![
            format!("source_format={RECORD_JSONL_SOURCE_FORMAT}"),
            "sequence_kind=record_stream".to_string(),
            format!("unit_count={}", self.record_count),
            format!("text_unit_count={}", self.text_record_count),
            format!("distinct_key_count={}", self.key_coverage.len()),
        ];
        if !self.key_coverage.is_empty() {
            parts.push(format!("top_keys={}", render_count_map(&self.key_coverage, 12)));
        }
        if let Some(time_start) = self.time_start {
            parts.push(format!("time_start={}", time_start.to_rfc3339()));
        }
        if let Some(time_end) = self.time_end {
            parts.push(format!("time_end={}", time_end.to_rfc3339()));
        }
        format!("[source_profile {}]", parts.join(" "))
    }

    fn to_json(&self) -> Value {
        serde_json::json!({
            "sourceFormat": RECORD_JSONL_SOURCE_FORMAT,
            "unitCount": self.record_count,
            "textUnitCount": self.text_record_count,
            "distinctKeyCount": self.key_coverage.len(),
            "keyCoverage": self.key_coverage,
            "timeStart": self.time_start.map(|value| value.to_rfc3339()),
            "timeEnd": self.time_end.map(|value| value.to_rfc3339()),
        })
    }
}

fn push_rendered_line(
    rendered_lines: &mut Vec<String>,
    hints: &mut Vec<ExtractionLineHint>,
    offset: &mut i32,
    text: String,
    source_ordinals: Vec<i32>,
    signals: Vec<ExtractionLineSignal>,
) {
    if !rendered_lines.is_empty() {
        *offset = offset.saturating_add(1);
    }
    let start_offset = *offset;
    *offset = offset.saturating_add(i32::try_from(text.chars().count()).unwrap_or(i32::MAX));
    hints.push(ExtractionLineHint {
        ordinal: i32::try_from(hints.len()).unwrap_or(i32::MAX),
        source_ordinals,
        page_number: None,
        text: text.clone(),
        start_offset: Some(start_offset),
        end_offset: Some(*offset),
        signals,
    });
    rendered_lines.push(text);
}

fn render_count_map(counts: &BTreeMap<String, usize>, limit: usize) -> String {
    counts
        .iter()
        .take(limit)
        .map(|(key, count)| format!("{key}:{count}"))
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
pub(super) fn render_record_unit(
    record: &Map<String, Value>,
    record_index: usize,
) -> Result<String> {
    let mut remaining = MAX_PROJECTED_FIELD_BYTES;
    let (fields, shape) = render_generic_fields(record, &mut remaining)?;
    render_record_unit_from_fields(shape.occurred_at, record_index, &fields)
}

fn render_record_unit_from_fields(
    occurred_at: Option<DateTime<Utc>>,
    record_index: usize,
    fields: &[String],
) -> Result<String> {
    if fields.is_empty() {
        return Err(anyhow!(
            "record {} must contain at least one non-null scalar value",
            record_index + 1
        ));
    }

    let mut header_parts = vec![format!("unit_ordinal={record_index}")];
    if let Some(occurred_at) = occurred_at {
        header_parts.push(format!("occurred_at={}", occurred_at.to_rfc3339()));
    }

    let mut rendered = format!("[{}]", header_parts.join(" "));
    rendered.push(' ');
    rendered.push_str("fields: ");
    rendered.push_str(
        &fields.join(record_field_separator(fields.iter().any(|field| field.contains('\n')))),
    );
    Ok(rendered)
}

const MULTILINE_SEPARATOR: &str = "\n;\n";

pub(super) fn record_field_separator(multiline: bool) -> &'static str {
    if multiline { MULTILINE_SEPARATOR } else { "; " }
}

pub(super) fn split_record_fields(fields_body: &str) -> Vec<&str> {
    let separator = record_field_separator(fields_body.contains('\n'));
    fields_body.split(separator).filter(|field| !field.trim().is_empty()).collect()
}

/// The profile and unit header use the same earliest timestamp, independent of field names.
#[derive(Default)]
struct RecordShape {
    occurred_at: Option<DateTime<Utc>>,
    has_free_text: bool,
}

impl RecordShape {
    fn render_scalar(&mut self, value: &Value) -> Option<String> {
        let timestamp = match value {
            Value::String(text) => {
                self.has_free_text |= value_is_free_text(text);
                parse_value_timestamp_string(text)
            }
            Value::Number(number) => parse_value_timestamp_epoch(number),
            Value::Bool(_) => None,
            _ => return None,
        };
        if let Some(ts) = timestamp {
            self.occurred_at = Some(self.occurred_at.map_or(ts, |current| current.min(ts)));
        }
        match value {
            Value::String(text) => render_leaf_value(text),
            _ => Some(value.to_string()),
        }
    }
}

/// Parses an RFC3339 / ISO-8601 instant from a string value. Key-agnostic: the
/// string itself must look like a timestamp; the key it lives under is
/// irrelevant.
pub(super) fn parse_value_timestamp_string(value: &str) -> Option<DateTime<Utc>> {
    let trimmed = value.trim();
    if trimmed.len() < 10 {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed).ok().map(|parsed| parsed.with_timezone(&Utc))
}

/// Parses a plausible epoch timestamp from a numeric value, bounded hard to
/// avoid mis-stamping ids/counts/amounts. Only 10-digit (seconds) and 13-digit
/// (milliseconds) integers within a sane calendar range are accepted.
fn parse_value_timestamp_epoch(number: &serde_json::Number) -> Option<DateTime<Utc>> {
    match number.as_i64()? {
        seconds @ 1_000_000_000..=9_999_999_999 => DateTime::from_timestamp(seconds, 0),
        millis @ 1_000_000_000_000..=9_999_999_999_999 => DateTime::from_timestamp_millis(millis),
        _ => None,
    }
}

fn render_generic_fields(
    record: &Map<String, Value>,
    remaining: &mut usize,
) -> Result<(Vec<String>, RecordShape)> {
    let mut fields = RecordFields { values: Vec::new(), shape: RecordShape::default(), remaining };
    let mut path = Vec::<String>::new();
    for (key, value) in record {
        path.push(sanitize_field_path_segment(key));
        collect_leaf_fields(value, &mut path, &mut fields)?;
        path.pop();
    }
    Ok((fields.values, fields.shape))
}

struct RecordFields<'a> {
    values: Vec<String>,
    shape: RecordShape,
    remaining: &'a mut usize,
}

impl RecordFields<'_> {
    fn push(&mut self, path: &[String], value: &str) -> Result<()> {
        // Charge the repeated parent path for each item before allocating the field.
        let bytes = path.iter().map(|part| part.len() + 1).sum::<usize>() + value.len();
        *self.remaining = self
            .remaining
            .checked_sub(bytes + size_of::<String>())
            .ok_or_else(|| anyhow!("structured field projection exceeds byte limit"))?;
        self.values.push(format!("{}={value}", path.join(".")));
        Ok(())
    }
}

fn collect_leaf_fields(
    value: &Value,
    path: &mut Vec<String>,
    fields: &mut RecordFields<'_>,
) -> Result<()> {
    match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) => {
            if let Some(rendered) = fields.shape.render_scalar(value) {
                fields.push(path, &rendered)?;
            }
        }
        Value::Array(_) | Value::Object(_) if path.len() > RECORD_JSONL_OBJECT_DEPTH_LIMIT => {
            return Err(anyhow!("structured field projection exceeds depth limit"));
        }
        Value::Array(items)
            if items.len() <= INLINE_ARRAY_ITEMS
                && items.iter().all(|item| !item.is_array() && !item.is_object()) =>
        {
            let scalar_values = items
                .iter()
                .filter_map(|item| fields.shape.render_scalar(item))
                .collect::<Vec<_>>();
            if !scalar_values.is_empty() {
                fields.push(path, &scalar_values.join(", "))?;
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                path.push(index.to_string());
                collect_leaf_fields(item, path, fields)?;
                path.pop();
            }
        }
        Value::Object(object) => {
            for (key, nested) in object {
                path.push(sanitize_field_path_segment(key));
                collect_leaf_fields(nested, path, fields)?;
                path.pop();
            }
        }
        Value::Null => {}
    }
    Ok(())
}

/// A leaf string is "free text" when it contains internal whitespace, i.e. it
/// reads as prose/message body rather than a single token/identifier.
fn value_is_free_text(value: &str) -> bool {
    value.split_whitespace().nth(1).is_some()
}

/// Keep scalar text verbatim unless it could change the field boundaries.
fn render_leaf_value(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    if value.contains(record_field_separator(false))
        || value.trim() != value
        || value.chars().any(|c| c.is_control() || matches!(c, '"' | '\\'))
    {
        let json = serde_json::to_string(value).expect("string serialization is infallible");
        return Some(json.replace(';', r"\u003b"));
    }
    Some(value.to_string())
}

pub(super) fn sanitize_field_path_segment(value: &str) -> String {
    let rendered = value
        .chars()
        .map(|ch| if ch.is_alphanumeric() || ch == '_' || ch == '-' { ch } else { '_' })
        .collect::<String>();
    if rendered.is_empty() { "_".to_string() } else { rendered }
}

#[test]
fn repeated_paths_share_one_projection_budget_across_records() {
    let input = serde_json::json!({"entries": [{"code": 1}, {"code": 2}]});
    let record = input.as_object().unwrap();
    let mut budget = 3 * ("entries.0.code=1".len() + size_of::<String>());
    assert_eq!(render_generic_fields(record, &mut budget).unwrap().0.len(), 2);
    assert!(render_generic_fields(record, &mut budget).is_err());
}
