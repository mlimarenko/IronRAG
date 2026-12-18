use crate::domains::query_ir::SourceSliceFilter;
use crate::shared::extraction::{
    record_jsonl::record_unit_parts,
    table_summary::{TableSummaryValueKind, format_numeric_value, parse_table_column_summary},
};

use super::{
    HashMap, HashSet, QueryIR, QueryTargetKind, RuntimeChunkScoreKind, RuntimeMatchedChunk,
    is_source_unit_runtime_chunk, source_slice_requested_count,
};

pub(crate) struct OrderedSourceSliceAnswer {
    pub(crate) answer: String,
    pub(crate) unit_count: usize,
}

pub(crate) fn build_ordered_source_slice_answer(
    query_ir: &QueryIR,
    source_units: &[RuntimeMatchedChunk],
    context_chunks: &[RuntimeMatchedChunk],
) -> Option<OrderedSourceSliceAnswer> {
    let slice = query_ir.source_slice.as_ref()?;
    // Release comparisons require synthesis, not a positional record list.
    if matches!(slice.filter, SourceSliceFilter::ReleaseMarker)
        || query_ir.targets_any(&[
            QueryTargetKind::Changelog,
            QueryTargetKind::Release,
            QueryTargetKind::Version,
        ])
    {
        return None;
    }
    let top = context_chunks.first()?;
    let first = source_units.first()?;
    let requested = source_slice_requested_count(query_ir)?;
    let mut ids = HashSet::new();
    let mut units = source_units.iter().collect::<Vec<_>>();
    if units.len() > requested
        || units.iter().any(|unit| {
            unit.document_id != top.document_id
                || unit.revision_id != top.revision_id
                || unit.score_kind != RuntimeChunkScoreKind::OrderedSourceSlice
                || !is_source_unit_runtime_chunk(unit)
                || !ids.insert(unit.chunk_id)
        })
    {
        return None;
    }
    // Equal text at two positions can represent two different events.
    units.sort_by_key(|unit| unit.chunk_index);
    if units.windows(2).any(|pair| pair[0].chunk_index == pair[1].chunk_index) {
        return None;
    }
    let label = first.document_label.trim();
    let unit_count = units.len();
    let mut lines =
        vec![format!("`{label}` - {unit_count}/{requested} source units returned."), String::new()];
    for (index, unit) in units.into_iter().enumerate() {
        let (header, body) = record_unit_parts(&unit.source_text);
        let fields = header?
            .split_whitespace()
            .filter_map(|token| token.split_once('='))
            .filter(|(_, value)| !value.is_empty())
            .collect::<HashMap<_, _>>();
        let mut heading = Vec::new();
        if let Some(timestamp) = fields.get("occurred_at") {
            heading.push(format!("**{timestamp}**"));
        }
        if let Some(actor) =
            ["actor_label", "actor_id", "actor_role"].iter().find_map(|key| fields.get(key))
        {
            heading.push(format!("`{actor}`"));
        } else if let Some(id) = fields.get("unit_id") {
            heading.push(format!("`unit_id={id}`"));
        }
        if heading.is_empty() {
            heading.push(format!("`ordinal={}`", fields.get("unit_ordinal")?));
        }
        lines.push(format!("{}. {}", index + 1, heading.join(" - ")));
        if body.starts_with("Table Summary | ") {
            lines.push(format!("   {}", human_table_summary_body(body)?));
        } else {
            lines.extend(body.lines().map(|line| format!("   {line}")));
        }
    }
    Some(OrderedSourceSliceAnswer { answer: lines.join("\n"), unit_count })
}

fn human_table_summary_body(body: &str) -> Option<String> {
    let summary = parse_table_column_summary(body)?;
    let mut segments = Vec::<String>::new();
    if let Some(sheet_name) = summary.sheet_name {
        segments.push(format!("Sheet: {sheet_name}"));
    }
    if let Some(table_name) = summary.table_name {
        segments.push(format!("Table: {table_name}"));
    }
    segments.push(format!("Column: {}", summary.column_name));
    match summary.value_kind {
        TableSummaryValueKind::Numeric => {
            if let Some(average) = summary.average {
                segments.push(format!("Average: {}", format_numeric_value(average)));
            }
            if let Some(minimum) = summary.min {
                segments.push(format!("Min: {}", format_numeric_value(minimum)));
            }
            if let Some(maximum) = summary.max {
                segments.push(format!("Max: {}", format_numeric_value(maximum)));
            }
        }
        TableSummaryValueKind::Categorical if !summary.most_frequent_values.is_empty() => {
            segments
                .push(format!("Most Frequent Values: {}", summary.most_frequent_values.join("; ")));
        }
        TableSummaryValueKind::Categorical => {}
    }
    Some(segments.join(" | "))
}
