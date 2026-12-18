use super::*;
use crate::services::query::execution::preflight::setup_structured_stage::{
    merge_setup_preflight_structured_blocks, setup_preflight_document_ids,
};
use crate::services::query::execution::preflight::{
    TechnicalLiteralSelection, extend_setup_preflight_chunks_from_setup_lanes,
    extend_setup_preflight_chunks_from_structured_context, preflight_exact_literal_document_scope,
    query_ir_requests_low_confidence_setup_preflight, query_ir_requests_setup_literal_context,
    question_prefers_single_exact_literal_scope, select_technical_literal_chunks,
};

mod authoritative_evidence;
mod broad_setup;
mod comparison;
mod exact_literal_scope;
mod literal_selection;
mod preflight_answers;

fn single_endpoint_fixture() -> (AuthoritativeAnswerEvidence, RuntimeMatchedChunk) {
    let mut evidence = AuthoritativeAnswerEvidence {
        bundle: None,
        chunk_rows: Vec::new(),
        structured_blocks: Vec::new(),
        technical_facts: Vec::new(),
    };
    let chunk = add_get_endpoint(
        &mut evidence,
        (Uuid::now_v7(), Uuid::now_v7(), "checkout_runtime_contract.md"),
        1,
        0.99,
        "/system/info",
        "http://demo.local:8080/checkout-api/rest/system/info\nGET\n/system/info\nGet current checkout server information.",
    );
    (evidence, chunk)
}
