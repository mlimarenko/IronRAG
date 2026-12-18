use std::collections::{BTreeSet, HashMap};

use uuid::Uuid;

use crate::domains::query_ir::QueryIR;
use crate::shared::extraction::technical_facts::TechnicalFactKind;

use super::AuthoritativeAnswerEvidence;
use super::concise_document_subject_label;
use super::fact_lookup::build_document_labels;
use super::question_intent::{
    QuestionIntent, classify_question_or_ir_intents, has_question_intent,
};
use super::technical_literal_focus::chunks_by_document;
use super::technical_literals::{
    technical_chunk_selection_score, technical_literal_focus_keyword_segments,
    technical_literal_focus_keywords,
};
use super::types::RuntimeMatchedChunk;

fn fact_kind_matches(
    fact: &crate::infra::knowledge_rows::KnowledgeTechnicalFactRow,
    kind: TechnicalFactKind,
) -> bool {
    fact.fact_kind.parse::<TechnicalFactKind>().ok() == Some(kind)
}

fn select_segment_document(
    ordered_document_ids: &[Uuid],
    per_document_chunks: &HashMap<Uuid, Vec<&RuntimeMatchedChunk>>,
    segment_keywords: &[String],
) -> Option<Uuid> {
    ordered_document_ids
        .iter()
        .enumerate()
        .filter_map(|(rank, document_id)| {
            let document_chunks = per_document_chunks.get(document_id)?;
            let best_chunk_score = document_chunks
                .iter()
                .map(|chunk| technical_chunk_selection_score(&chunk.source_text, segment_keywords))
                .max()
                .unwrap_or_default();
            (best_chunk_score > 0).then_some((
                best_chunk_score,
                std::cmp::Reverse(rank),
                *document_id,
            ))
        })
        .max()
        .map(|(_, _, document_id)| document_id)
}

fn collect_document_fact_values(
    evidence: &AuthoritativeAnswerEvidence,
    document_id: Uuid,
    kind: TechnicalFactKind,
) -> Vec<String> {
    evidence
        .technical_facts
        .iter()
        .filter(|fact| fact.document_id == document_id && fact_kind_matches(fact, kind))
        .map(|fact| fact.display_value.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn unique_document_protocol(
    evidence: &AuthoritativeAnswerEvidence,
    document_id: Uuid,
) -> Option<String> {
    let protocols =
        collect_document_fact_values(evidence, document_id, TechnicalFactKind::Protocol);
    // Multiple protocols can describe different layers of the same interface
    // (for example, an application protocol over a transport protocol).  Their
    // names do not encode a domain-neutral precedence rule.  Yield to grounded
    // synthesis instead of maintaining a handwritten protocol ranking.
    (protocols.len() == 1).then(|| protocols[0].to_ascii_uppercase())
}

fn port_fact_score(port: &str, question_keywords: &[String]) -> usize {
    let lowered_port = port.to_ascii_lowercase();
    question_keywords.iter().filter(|keyword| lowered_port.contains(keyword.as_str())).count()
}

pub(super) fn build_port_and_protocol_answer_from_facts(
    question: &str,
    query_ir: &QueryIR,
    evidence: &AuthoritativeAnswerEvidence,
    chunks: &[RuntimeMatchedChunk],
) -> Option<String> {
    let intents = classify_question_or_ir_intents(question, query_ir);
    if !has_question_intent(&intents, QuestionIntent::Port)
        || !has_question_intent(&intents, QuestionIntent::Protocol)
        || chunks.is_empty()
    {
        return None;
    }

    let focus_segments = technical_literal_focus_keyword_segments(question, Some(query_ir))
        .into_iter()
        .filter(|keywords| !keywords.is_empty())
        .collect::<Vec<_>>();
    if focus_segments.len() < 2 {
        return None;
    }

    let (ordered_document_ids, per_document_chunks) = chunks_by_document(chunks);
    let document_labels = build_document_labels(chunks);
    let mut port_line = None;
    let mut port_document_id = None;
    let mut protocol_line = None;
    let mut fallback_protocol_line = None;

    for segment_keywords in focus_segments {
        let Some(document_id) =
            select_segment_document(&ordered_document_ids, &per_document_chunks, &segment_keywords)
        else {
            continue;
        };
        let document_label =
            document_labels.get(&document_id).map(String::as_str).unwrap_or_default();
        let subject = concise_document_subject_label(document_label);

        if port_line.is_none()
            && let Some(port) =
                collect_document_fact_values(evidence, document_id, TechnicalFactKind::Port)
                    .into_iter()
                    .next()
        {
            port_line = Some(format!("{subject}: port `{port}`"));
            port_document_id = Some(document_id);
        }

        if (protocol_line.is_none() || Some(document_id) == port_document_id)
            && let Some(protocol) = unique_document_protocol(evidence, document_id)
        {
            let line = format!("{subject}: protocol `{protocol}`");
            if Some(document_id) == port_document_id {
                fallback_protocol_line.get_or_insert(line);
            } else {
                protocol_line = Some(line);
            }
        }
    }

    if protocol_line.is_none() {
        protocol_line = fallback_protocol_line;
    }

    match (port_line, protocol_line) {
        (Some(port), Some(protocol)) => Some(format!("{port}. {protocol}.")),
        _ => None,
    }
}

pub(super) fn build_port_answer_from_facts(
    question: &str,
    query_ir: &QueryIR,
    evidence: &AuthoritativeAnswerEvidence,
    chunks: &[RuntimeMatchedChunk],
) -> Option<String> {
    let intents = classify_question_or_ir_intents(question, query_ir);
    if !has_question_intent(&intents, QuestionIntent::Port)
        || has_question_intent(&intents, QuestionIntent::Protocol)
    {
        return None;
    }

    let question_keywords = technical_literal_focus_keywords(question, Some(query_ir));
    let focus_segments = technical_literal_focus_keyword_segments(question, Some(query_ir));
    if focus_segments.len() > 1 {
        return None;
    }
    let (ordered_document_ids, per_document_chunks) = chunks_by_document(chunks);
    let document_labels = build_document_labels(chunks);
    let focused_document_id = focus_segments.first().and_then(|terms| {
        select_segment_document(&ordered_document_ids, &per_document_chunks, terms)
    });
    let scoped_document_ids = match &focused_document_id {
        Some(id) => std::slice::from_ref(id),
        None => ordered_document_ids.as_slice(),
    };

    for &document_id in scoped_document_ids {
        let document_label =
            document_labels.get(&document_id).map(String::as_str).unwrap_or_default();
        let mut ports =
            collect_document_fact_values(evidence, document_id, TechnicalFactKind::Port);
        ports.sort_by(|left, right| {
            port_fact_score(right, &question_keywords)
                .cmp(&port_fact_score(left, &question_keywords))
                .then_with(|| left.cmp(right))
        });

        let subject = concise_document_subject_label(document_label);
        if ports.is_empty() {
            continue;
        }
        if ports.len() == 1 {
            return Some(format!("{subject}: port `{}`.", ports[0]));
        }

        let rendered_ports =
            ports.iter().map(|port| format!("`{port}`")).collect::<Vec<_>>().join(", ");
        return Some(format!("{subject}: ports {rendered_ports}."));
    }

    None
}
