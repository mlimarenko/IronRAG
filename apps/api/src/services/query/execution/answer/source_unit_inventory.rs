use crate::shared::extraction::record_jsonl::record_field_pairs;

use super::source_unit_focus::source_unit_document_label_key;
use super::{
    BTreeSet, HashMap, HashSet, LiteralKind, QueryAct, QueryIR, QueryScope, QueryTargetKind,
    RuntimeMatchedChunk, StructuredSourceUnitFocus, Uuid,
    expand_structured_source_unit_sibling_fields, is_source_profile_runtime_chunk,
    is_source_unit_runtime_chunk, query_requests_latest_versions, score_value,
    source_unit_inventory_focused_document_ids,
    structured_source_unit_compact_root_inventory_score,
    structured_source_unit_field_overlap_score, structured_source_unit_inventory_focus_terms,
    structured_source_unit_inventory_matches_specific_terms,
    structured_source_unit_inventory_too_broad,
};

const STRUCTURED_SOURCE_UNIT_INVENTORY_TARGETS: &[QueryTargetKind] = &[
    QueryTargetKind::Attribute,
    QueryTargetKind::BaseUrl,
    QueryTargetKind::ConfigKey,
    QueryTargetKind::Connection,
    QueryTargetKind::Credential,
    QueryTargetKind::Endpoint,
    QueryTargetKind::Entry,
    QueryTargetKind::EnvVar,
    QueryTargetKind::ErrorCode,
    QueryTargetKind::Event,
    QueryTargetKind::Field,
    QueryTargetKind::Flag,
    QueryTargetKind::Group,
    QueryTargetKind::Item,
    QueryTargetKind::Parameter,
    QueryTargetKind::Port,
    QueryTargetKind::Record,
    QueryTargetKind::Service,
    QueryTargetKind::State,
    QueryTargetKind::Status,
    QueryTargetKind::TableRow,
    QueryTargetKind::TableSummary,
    QueryTargetKind::Url,
    QueryTargetKind::Value,
];

pub(in super::super) fn has_complete_record_chunks(
    evidence: &super::AuthoritativeAnswerEvidence,
    chunks: &[RuntimeMatchedChunk],
) -> bool {
    chunks.iter().filter(|c| is_source_unit_runtime_chunk(c)).all(|chunk| {
        evidence.chunk_rows.iter().any(|row| {
            row.chunk_id == chunk.chunk_id
                && row.document_id == chunk.document_id
                && row.revision_id == chunk.revision_id
                && evidence.structured_blocks.iter().any(|block| {
                    super::super::chunk_support::complete_source_unit_text(row, block)
                        == Some(chunk.source_text.as_str())
                })
        })
    })
}

pub(super) fn build_structured_source_unit_inventory_answer(
    question: &str,
    query_ir: &QueryIR,
    chunks: &[RuntimeMatchedChunk],
) -> Option<String> {
    if !query_ir_allows_structured_source_unit_inventory(query_ir) {
        return None;
    }
    let fields = collect_source_unit_fields_for_question(chunks, question, query_ir);
    if fields.is_empty() {
        return None;
    }
    if query_ir.act == QueryAct::RetrieveValue {
        return exact_field_value_answer(query_ir, &fields);
    }
    build_structured_source_unit_overlap_inventory_answer(question, query_ir, &fields)
}

// A document name or a service identifies where to look, not which setting
// answers the question. Leave paraphrases and ambiguous keys to synthesis.
fn exact_field_value_answer(query_ir: &QueryIR, fields: &[SourceUnitField]) -> Option<String> {
    let first = fields.first()?;
    if fields.iter().any(|field| field.source != first.source) {
        return None;
    }
    let filename = super::super::document_target::explicit_focus_filename(query_ir);
    let mut selected = Vec::new();
    for literal in &query_ir.literal_constraints {
        let key = literal.text.trim();
        match literal.kind {
            LiteralKind::Path if filename == Some(key) && key == first.document_label => continue,
            LiteralKind::Identifier | LiteralKind::Other => {}
            _ => return None,
        }
        let mut matches = fields.iter().filter(|field| field.matches_key(key, query_ir, filename));
        let field = matches.next()?;
        // Historical projections replaced semicolons with commas. A quoted
        // JSON string also cannot be copied verbatim as the decoded value.
        if matches.next().is_some() || field.value.contains(',') || field.value.starts_with('"') {
            return None;
        }
        if !selected.contains(&field) {
            selected.push(field);
        }
    }
    render_field_inventory(query_ir.act, selected)
}

pub(super) fn query_ir_allows_structured_source_unit_inventory(query_ir: &QueryIR) -> bool {
    if query_ir.source_slice.is_some()
        || query_ir_has_typed_table_column_inventory_intent(query_ir)
        || query_requests_latest_versions(query_ir)
        || query_ir_is_named_document_overview(query_ir)
    {
        return false;
    }

    if query_ir.act == QueryAct::RetrieveValue {
        return query_ir.scope == QueryScope::SingleDocument
            && query_ir.comparison.is_none()
            && !query_ir.is_follow_up()
            && query_ir_has_inventory_field_literals(query_ir);
    }

    if query_ir_has_inventory_field_literals(query_ir) || query_ir.comparison.is_some() {
        return true;
    }

    matches!(
        query_ir.act,
        QueryAct::Enumerate | QueryAct::Compare | QueryAct::Describe | QueryAct::ConfigureHow
    ) && query_ir.targets_any(STRUCTURED_SOURCE_UNIT_INVENTORY_TARGETS)
}

fn query_ir_is_named_document_overview(query_ir: &QueryIR) -> bool {
    if query_ir.source_slice.is_some() || query_ir.comparison.is_some() {
        return false;
    }
    let only_document = query_ir.target_types.is_empty()
        || query_ir.target_types.iter().all(|kind| matches!(kind, QueryTargetKind::Document));
    if !only_document {
        return false;
    }
    let has_document_name =
        query_ir.document_focus.as_ref().is_some_and(|focus| !focus.hint.trim().is_empty())
            || query_ir.target_entities.iter().any(|entity| !entity.label.trim().is_empty());
    has_document_name && !query_ir_has_inventory_field_literals(query_ir)
}

fn query_ir_has_inventory_field_literals(query_ir: &QueryIR) -> bool {
    query_ir
        .literal_constraints
        .iter()
        .any(|literal| !matches!(literal.kind, LiteralKind::Path | LiteralKind::Url))
}

pub(super) fn query_ir_has_typed_table_column_inventory_intent(query_ir: &QueryIR) -> bool {
    if query_ir.source_slice.is_some()
        || !matches!(
            query_ir.act,
            QueryAct::Describe | QueryAct::Enumerate | QueryAct::RetrieveValue
        )
    {
        return false;
    }
    query_ir.targets(QueryTargetKind::TableRow) && query_ir.targets(QueryTargetKind::TableSummary)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SourceUnitField {
    pub(super) source: (Uuid, Uuid),
    pub(super) document_label: String,
    pub(super) path: String,
    pub(super) value: String,
}

impl SourceUnitField {
    fn matches_key(&self, key: &str, ir: &QueryIR, filename: Option<&str>) -> bool {
        if key.is_empty()
            || !self.path.strip_suffix(key).is_some_and(|p| p.is_empty() || p.ends_with('.'))
        {
            return false;
        }
        ir.target_entities.iter().all(|entity| {
            let label = entity.label.trim();
            Some(label) == filename
                || label == key
                || self.path.split('.').any(|part| part == label)
        })
    }
}

fn collect_source_unit_fields_for_question(
    chunks: &[RuntimeMatchedChunk],
    question: &str,
    query_ir: &QueryIR,
) -> Vec<SourceUnitField> {
    collect_source_unit_fields_with_document_filter(
        chunks,
        source_unit_inventory_primary_document_ids(chunks, question, query_ir).as_ref(),
    )
}

fn collect_source_unit_fields_with_document_filter(
    chunks: &[RuntimeMatchedChunk],
    document_filter: Option<&HashSet<(Uuid, Uuid)>>,
) -> Vec<SourceUnitField> {
    let mut fields = Vec::<SourceUnitField>::new();
    let mut seen = HashSet::new();
    for chunk in chunks.iter().filter(|chunk| is_source_unit_runtime_chunk(chunk)) {
        let source = (chunk.document_id, chunk.revision_id);
        if document_filter.is_some_and(|sources| !sources.contains(&source)) {
            continue;
        }
        for (path, value) in record_field_pairs(&chunk.source_text) {
            if !seen.insert((source, path.to_owned(), value.to_owned())) {
                continue;
            }
            fields.push(SourceUnitField {
                source,
                document_label: chunk.document_label.trim().to_string(),
                path: path.to_string(),
                value: value.to_string(),
            });
        }
    }
    fields
}

fn source_unit_inventory_primary_document_ids(
    chunks: &[RuntimeMatchedChunk],
    question: &str,
    query_ir: &QueryIR,
) -> Option<HashSet<(Uuid, Uuid)>> {
    let focus_terms = structured_source_unit_inventory_focus_terms(question, query_ir);
    if focus_terms.is_empty() {
        return None;
    }
    let ordinary_best_score = chunks
        .iter()
        .filter(|chunk| {
            !is_source_unit_runtime_chunk(chunk) && !is_source_profile_runtime_chunk(chunk)
        })
        .filter(|chunk| source_unit_ordinary_chunk_focus_score(chunk, &focus_terms) > 0)
        .map(|chunk| score_value(chunk.score))
        .filter(|score| score.is_finite())
        .max_by(|left, right| left.total_cmp(right));
    if let Some(best_score) = ordinary_best_score {
        let document_ids = chunks
            .iter()
            .filter(|chunk| {
                !is_source_unit_runtime_chunk(chunk) && !is_source_profile_runtime_chunk(chunk)
            })
            .filter(|chunk| source_unit_ordinary_chunk_focus_score(chunk, &focus_terms) > 0)
            .filter(|chunk| (score_value(chunk.score) - best_score).abs() <= f32::EPSILON)
            .map(|chunk| (chunk.document_id, chunk.revision_id))
            .collect::<HashSet<_>>();
        if !document_ids.is_empty() {
            return Some(document_ids);
        }
    }

    None
}

fn source_unit_ordinary_chunk_focus_score(
    chunk: &RuntimeMatchedChunk,
    focus_terms: &BTreeSet<String>,
) -> usize {
    let text = format!("{}\n{}\n{}", chunk.document_label, chunk.excerpt, chunk.source_text)
        .to_lowercase();
    focus_terms
        .iter()
        .filter(|term| term.chars().count() >= 3)
        .filter(|term| text.contains(term.as_str()))
        .count()
}

fn build_structured_source_unit_overlap_inventory_answer(
    question: &str,
    query_ir: &QueryIR,
    fields: &[SourceUnitField],
) -> Option<String> {
    let focus = StructuredSourceUnitFocus::new(question, query_ir, fields);
    if focus.is_empty() {
        return None;
    }
    let focused_fields;
    let fields =
        if let Some(document_ids) = source_unit_inventory_focused_document_ids(fields, &focus) {
            focused_fields = fields
                .iter()
                .filter(|field| document_ids.contains(&field.source))
                .cloned()
                .collect::<Vec<_>>();
            if focused_fields.is_empty() {
                return None;
            }
            focused_fields.as_slice()
        } else {
            fields
        };
    let focus = StructuredSourceUnitFocus::new(question, query_ir, fields);
    if focus.is_empty() {
        return None;
    }
    let mut selected = fields
        .iter()
        .filter_map(|field| {
            let score = structured_source_unit_field_overlap_score(field, &focus)
                .max(structured_source_unit_compact_root_inventory_score(field, &focus));
            (score > 0).then_some((score, field))
        })
        .collect::<Vec<_>>();
    expand_structured_source_unit_sibling_fields(fields, &mut selected, &focus);
    if structured_source_unit_inventory_too_broad(&selected, &focus)
        || !structured_source_unit_inventory_matches_specific_terms(&selected, &focus)
    {
        return None;
    }
    selected.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| left.document_label.cmp(&right.document_label))
            .then_with(|| left.path.cmp(&right.path))
            .then_with(|| left.value.cmp(&right.value))
    });
    render_field_inventory(query_ir.act, selected.into_iter().map(|(_, field)| field).collect())
}

fn render_field_inventory(act: QueryAct, selected: Vec<&SourceUnitField>) -> Option<String> {
    if selected.is_empty() || selected.len() > 16 {
        return None;
    }
    let mut owners = HashMap::new();
    let mut lines = Vec::with_capacity(selected.len());
    for field in selected {
        if field.path.contains('`')
            || field.value.contains('`')
            || owners
                .insert(source_unit_document_label_key(&field.document_label), field.source)
                .is_some_and(|source| source != field.source)
        {
            return None;
        }
        let value = format!("`{}={}`", field.path, field.value);
        lines.push(if act == QueryAct::RetrieveValue {
            value
        } else {
            format!("`{}`: {value}", field.document_label)
        });
    }
    Some(lines.join("\n"))
}
