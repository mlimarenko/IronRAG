use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use super::super::companions::{append_profile_source_row, load_source_profile_rows_by_revision};
use super::super::types::SOURCE_CONTEXT_SELECTED_PROFILE_BONUS;
use super::*;

#[tokio::test]
async fn profile_lookup_batches_unique_candidate_revisions_in_one_call() {
    let revision_a = Uuid::now_v7();
    let revision_b = Uuid::now_v7();
    let document_a = Uuid::now_v7();
    let document_b = Uuid::now_v7();
    let first_profile_id = Uuid::now_v7();
    let mut first_profile =
        chunk_row(document_a, revision_a, 0, "metadata_block", "[source_profile unit_count=3]");
    first_profile.chunk_id = first_profile_id;
    let later_duplicate =
        chunk_row(document_a, revision_a, 0, "source_profile", "later source profile candidate");
    let second_profile =
        chunk_row(document_b, revision_b, 0, "source_profile", "second source profile");
    let second_profile_id = second_profile.chunk_id;
    let non_profile = chunk_row(document_a, revision_a, 0, "paragraph", "plain opening");

    let calls = Arc::new(AtomicUsize::new(0));
    let requested_windows = Arc::new(Mutex::new(Vec::new()));
    let loader_calls = Arc::clone(&calls);
    let loader_windows = Arc::clone(&requested_windows);

    let profiles = load_source_profile_rows_by_revision(
        [revision_a, revision_b, revision_a].into_iter(),
        |windows| async move {
            loader_calls.fetch_add(1, Ordering::SeqCst);
            *loader_windows.lock().expect("window log") = windows;
            Ok(vec![non_profile, first_profile, later_duplicate, second_profile])
        },
    )
    .await
    .expect("batch profile rows");

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *requested_windows.lock().expect("window log"),
        vec![(revision_a, 0, 0), (revision_b, 0, 0)]
    );
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[&revision_a].chunk_id, first_profile_id);
    assert_eq!(profiles[&revision_b].chunk_id, second_profile_id);
}

#[tokio::test]
async fn profile_lookup_skips_loader_without_candidates() {
    let calls = Arc::new(AtomicUsize::new(0));
    let loader_calls = Arc::clone(&calls);

    let profiles = load_source_profile_rows_by_revision(std::iter::empty(), |_| async move {
        loader_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    })
    .await
    .expect("empty profile lookup");

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(profiles.is_empty());
}

#[test]
fn promoted_profile_focus_filter_controls_profile_and_neighbors() {
    let document_id = Uuid::now_v7();
    let revision_id = Uuid::now_v7();
    let document_index = HashMap::from([(document_id, document_row(document_id, revision_id))]);
    let profile = chunk_row(
        document_id,
        revision_id,
        0,
        "metadata_block",
        "[source_profile unit_count=3] alpha source",
    );
    let candidate = SourceContextCandidate {
        document_id,
        revision_id,
        first_rank: 0,
        best_score: 2.0,
        anchors: Vec::new(),
    };

    let mut companions = Vec::new();
    assert!(!append_profile_source_row(
        &candidate,
        Some(&profile),
        true,
        &document_index,
        &["beta".to_string()],
        &[],
        &mut companions,
    ));
    assert!(companions.is_empty());

    assert!(append_profile_source_row(
        &candidate,
        Some(&profile),
        true,
        &document_index,
        &["alpha".to_string()],
        &[],
        &mut companions,
    ));
    assert_eq!(companions.len(), 1);
    assert_eq!(companions[0].kind, StructuredSourceCompanionKind::SourceProfile);
    assert_eq!(companions[0].chunk.score, Some(structured_inventory_source_profile_score(2.0, 0)));

    let mut selected = Vec::new();
    assert!(append_profile_source_row(
        &candidate,
        Some(&profile),
        false,
        &document_index,
        &["beta".to_string()],
        &[],
        &mut selected,
    ));
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].chunk.score, Some(2.0 + SOURCE_CONTEXT_SELECTED_PROFILE_BONUS));

    let mut missing = Vec::new();
    assert!(append_profile_source_row(
        &candidate,
        None,
        true,
        &document_index,
        &["alpha".to_string()],
        &[],
        &mut missing,
    ));
    assert!(missing.is_empty());
}
