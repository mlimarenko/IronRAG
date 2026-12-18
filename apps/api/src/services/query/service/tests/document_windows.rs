use uuid::Uuid;

use crate::{
    domains::content::{ContentSourceAccess, ContentSourceAccessKind},
    infra::repositories::content_revision_repository::PublishedContentTextWindow,
    services::query::assistant_grounding::AssistantGroundingDocumentReference,
};

use super::super::context::{document_window_address, document_window_reference};

fn grounding_reference(
    document_id: Uuid,
    revision_id: Option<Uuid>,
    start: usize,
    end: usize,
    excerpt: &str,
) -> AssistantGroundingDocumentReference {
    AssistantGroundingDocumentReference {
        exact_chunk_window: None,
        document_id,
        revision_id,
        document_title: "Runbook".to_string(),
        source_uri: Some("urn:stored:runbook".to_string()),
        source_access: Some(ContentSourceAccess {
            kind: ContentSourceAccessKind::StoredDocument,
            href: "urn:stored:runbook".to_string(),
        }),
        slice_start_offset: start,
        slice_end_offset: end,
        excerpt: excerpt.to_string(),
        rank: 1,
    }
}

fn published_excerpt(excerpt: &str) -> PublishedContentTextWindow {
    PublishedContentTextWindow {
        ordinal: 1,
        start_byte: None,
        excerpt: excerpt.to_string(),
        content_source_kind: "upload".to_string(),
        title: Some("Runbook".to_string()),
        source_uri: Some("https://example.test/old-source".to_string()),
        storage_key: None,
    }
}

#[test]
fn window_keeps_the_real_document_revision_and_character_range() {
    let document_id = Uuid::from_u128(10);
    let revision_id = Uuid::from_u128(11);
    let reference = grounding_reference(document_id, Some(revision_id), 2, 5, "αβγ");
    let address = document_window_address(&reference).expect("canonical character address");

    let window = document_window_reference(
        Uuid::from_u128(12),
        address,
        &reference,
        published_excerpt("αβγ"),
        &[],
    )
    .expect("canonical window");

    assert_eq!(window.document_id, document_id);
    assert_eq!(window.revision_id, revision_id);
    assert_eq!(window.slice_start_offset, 2);
    assert_eq!(window.slice_end_offset, 5);
    assert_eq!(window.excerpt, "αβγ");
    assert_eq!(window.source_access, None, "old metadata cannot supply a missing original");
}

#[test]
fn window_without_a_revision_fails_closed_even_with_source_metadata() {
    let reference = grounding_reference(Uuid::from_u128(20), None, 0, 3, "abc");

    assert_eq!(document_window_address(&reference), None);
}

#[test]
fn window_rejects_an_excerpt_that_no_longer_matches_the_canonical_range() {
    let reference =
        grounding_reference(Uuid::from_u128(30), Some(Uuid::from_u128(31)), 0, 3, "xyz");

    let address = document_window_address(&reference).expect("well-formed character address");
    assert!(
        document_window_reference(
            Uuid::from_u128(32),
            address,
            &reference,
            published_excerpt("abc"),
            &[],
        )
        .is_none()
    );
}

#[test]
fn window_rejects_byte_offsets_and_empty_excerpts() {
    let reference = grounding_reference(Uuid::from_u128(40), Some(Uuid::from_u128(41)), 2, 6, "βγ");
    assert_eq!(document_window_address(&reference), None);

    let reference = grounding_reference(Uuid::from_u128(40), Some(Uuid::from_u128(41)), 2, 3, " ");
    assert_eq!(document_window_address(&reference), None);
}
