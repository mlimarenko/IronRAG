use super::super::{
    FactCandidate, StructuredBlockData, StructuredBlockKind, TechnicalFactKind, build_candidate,
};
use crate::shared::ast_extraction::{AstIdentifier, extract_ast_identifiers};

pub(crate) fn code_identifiers(block: &StructuredBlockData) -> Vec<AstIdentifier> {
    match (block.block_kind, block.code_language.as_deref()) {
        (StructuredBlockKind::CodeBlock, Some(lang)) => {
            extract_ast_identifiers(&block.text, lang).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

pub(crate) fn extract_code_identifier_candidates(
    block: &StructuredBlockData,
    line: &str,
    identifiers: &[AstIdentifier],
) -> impl Iterator<Item = FactCandidate> {
    identifiers.iter().filter(move |id| line.contains(&id.name)).filter_map(move |id| {
        build_candidate(
            block,
            TechnicalFactKind::CodeIdentifier,
            &id.name,
            Vec::new(),
            line,
            "ast_node",
        )
    })
}
