use super::metadata_search_terms;

#[test]
fn metadata_search_terms_extracts_filename_token_from_mixed_query() {
    let terms = metadata_search_terms("audit_repository.rs filters events");
    assert!(terms.generic.iter().any(|term| term == "audit_repository.rs"));
    assert!(terms.generic.iter().any(|term| term == "filters"));
    assert!(terms.generic.iter().any(|term| term == "events"));
}

#[test]
fn metadata_search_terms_normalizes_unicode_and_deduplicates() {
    let terms = metadata_search_terms("AUDIT_REPOSITORY.RS CAFÉ café");
    assert!(terms.generic.iter().any(|term| term == "audit_repository.rs"));
    assert_eq!(terms.generic.iter().filter(|term| term.as_str() == "café").count(), 1);
}

#[test]
fn metadata_search_terms_extracts_version_prefix_with_word_context() {
    let terms = metadata_search_terms("\"Version 7.8.\" \"Alpha Suite Administrator Guide\"");
    assert!(terms.version.iter().any(|term| term == "7.8"));
}

#[test]
fn metadata_search_terms_keeps_an_exact_identifier_stem_apart_from_ordinary_words() {
    let terms = metadata_search_terms(
        "IRG-524 живая проверка тот же поиск MCP до после исправления Taskonaut таймаут пайплайн выложили исправление",
    );
    assert_eq!(
        terms.identifier_stems,
        vec!["irg-524"],
        "only the separator-and-digit identifier is a filename-stem candidate; ordinary words and the MCP acronym are not"
    );
}

#[test]
fn metadata_search_terms_strips_a_sentence_period_from_the_identifier_stem_only() {
    let terms = metadata_search_terms("IRG-524. IRG-524-old 0.6.5");
    assert_eq!(
        terms.identifier_stems,
        vec!["irg-524", "irg-524-old", "0.6.5"],
        "the sentence period is removed, while the prefix decoy and interior dots stay intact"
    );
    assert!(
        terms.generic.iter().any(|term| term == "irg-524."),
        "generic dotted matching keeps the sentence period unchanged"
    );
}

#[test]
fn metadata_search_terms_does_not_reduce_a_longer_identifier_to_its_prefix() {
    let terms = metadata_search_terms("IRG-524-old живая проверка");
    assert!(!terms.identifier_stems.iter().any(|term| term == "irg-524"));
    assert!(terms.identifier_stems.iter().any(|term| term == "irg-524-old"));
}

#[test]
fn metadata_search_terms_requires_context_for_two_part_numbers() {
    let terms = metadata_search_terms("1.2");
    assert!(terms.version.is_empty());
    let terms = metadata_search_terms("Alpha 1.2");
    assert_eq!(terms.version, vec!["1.2"]);
}
