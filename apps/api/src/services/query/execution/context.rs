mod answer_context;
mod assembly;
mod chunk_ranking;
mod document_rendering;
mod entity_context;
mod library_context;
mod references;

pub(crate) use answer_context::{assemble_answer_context, load_retrieved_document_briefs};
pub(crate) use assembly::{
    BoundedContextInventoryQuery, assemble_bounded_context_for_query_with_inventory_candidates,
    declaration_inventory_document_id, query_requests_declaration_inventory,
};
#[cfg(test)]
pub(crate) use assembly::{
    BoundedContextQuery, assemble_bounded_context, assemble_bounded_context_for_query,
};
pub(super) use document_rendering::{
    context_label, preferred_chunk_text, source_slice_content, source_slice_direction_label,
};
pub(crate) use entity_context::{
    should_prioritize_retrieved_context_for_query, target_entity_context_lines,
};
pub(crate) use library_context::load_query_execution_library_context;
#[cfg(test)]
pub(crate) use references::build_references;
pub(crate) use references::{
    apply_query_execution_warning, assemble_context_metadata_for_query,
    build_grouped_reference_candidates, build_structured_query_diagnostics,
    group_visible_references_for_query,
};

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;
