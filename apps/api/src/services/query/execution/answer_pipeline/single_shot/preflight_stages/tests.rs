use super::super::super::evidence_reproduction_tests::verification_stage;
use super::{
    FastPathReuseOutcome, PreflightAnswerCandidate, answer_needs_literal_revision,
    evaluate_fast_path_draft_against_preflight, has_formal_blocker, select_preflight_candidate,
    verify_generated_answer,
};

const QUESTION: &str = "When did the station open?";
const EARLIER: &str = "The selected excerpt does not say when the station opened.";
const UNSUPPORTED: &str = "The station opened in 2099.";
const PREFLIGHT_EVIDENCE: &str = "The station has an operator console and two platforms.";

async fn candidate(answer: &str, evidence: &str) -> PreflightAnswerCandidate {
    let mut generation = verification_stage(answer.into(), evidence.into()).generation;
    generation.intent_profile.exact_literal_technical = true;
    generation.primary_answer_chunks[0].excerpt = evidence.into();
    generation.primary_answer_chunks[0].source_text = evidence.into();
    PreflightAnswerCandidate {
        verification_stage: verify_generated_answer(uuid::Uuid::nil(), QUESTION, generation)
            .await
            .unwrap(),
    }
}

#[tokio::test]
async fn preflight_preserves_a_verified_fence_around_the_same_quoted_lines() {
    let fenced = "```hcl\nsection \"one\" {\nsection \"two\" {\n```";
    let bare = "section \"one\" {\n\nsection \"two\" {";
    let evidence = "section \"one\" {\n  count = 4\n}\nsection \"two\" {\n  count = 9\n}";
    let earlier = candidate(fenced, evidence).await;
    let later = candidate(bare, evidence).await;
    assert!(has_formal_blocker(&later.verification_stage.verification));
    let chunk_id = later.verification_stage.generation.primary_answer_chunks[0].chunk_id;
    let selected = select_preflight_candidate(uuid::Uuid::nil(), QUESTION, Some(earlier), later)
        .await
        .unwrap()
        .verification_stage;
    assert_eq!(selected.generation.answer, fenced);
    assert_eq!(selected.generation.primary_answer_chunks[0].chunk_id, chunk_id);
    assert!(!has_formal_blocker(&selected.verification));
    assert!(selected.verification.semantic_verification.is_none());
}

#[tokio::test]
async fn a_fence_cannot_restore_changed_lines_or_missing_evidence() {
    let fenced = "```\nsection \"one\" {\nsection \"two\" {\n```";
    let bare = "section \"one\" {\nsection \"two\" {";
    let reversed = "section \"two\" {\nsection \"one\" {";
    for (answer, evidence) in [
        (reversed, bare),
        ("section \"one\" {\nsection \"Two\" {", bare),
        (bare, reversed),
        (bare, "section \"one\" {"),
        (bare, "section \"one\" {\nsection \"two\" { changed"),
    ] {
        let earlier = candidate(fenced, bare).await;
        let later = candidate(answer, evidence).await;
        let selected =
            select_preflight_candidate(uuid::Uuid::nil(), QUESTION, Some(earlier), later)
                .await
                .unwrap()
                .verification_stage;
        assert_eq!(selected.generation.answer, answer);
        assert!(has_formal_blocker(&selected.verification));
    }
}

#[tokio::test]
async fn earlier_draft_must_clear_formal_verification_with_preflight_evidence() {
    let earlier = candidate(EARLIER, "An operator manual mentions the station.").await;
    let later = candidate(UNSUPPORTED, PREFLIGHT_EVIDENCE).await;
    assert!(answer_needs_literal_revision(&later.verification_stage));
    let chunk_id = later.verification_stage.generation.primary_answer_chunks[0].chunk_id;

    let selected = select_preflight_candidate(uuid::Uuid::nil(), QUESTION, Some(earlier), later)
        .await
        .unwrap()
        .verification_stage;
    assert_eq!(selected.generation.answer, EARLIER);
    assert_eq!(selected.generation.primary_answer_chunks[0].chunk_id, chunk_id);
    assert_eq!(selected.generation.prompt_context, PREFLIGHT_EVIDENCE);
    assert!(!has_formal_blocker(&selected.verification));
    assert!(selected.verification.semantic_verification.is_none());
}

#[tokio::test]
async fn support_in_the_earlier_corpus_cannot_clear_a_preflight_block() {
    let earlier = candidate("The station opened in 2031.", "Opening year: 2031.").await;
    assert!(!has_formal_blocker(&earlier.verification_stage.verification));
    let later = candidate(UNSUPPORTED, PREFLIGHT_EVIDENCE).await;

    let selected = select_preflight_candidate(uuid::Uuid::nil(), QUESTION, Some(earlier), later)
        .await
        .unwrap()
        .verification_stage;
    assert_eq!(selected.generation.answer, UNSUPPORTED);
    assert!(has_formal_blocker(&selected.verification));
}

#[tokio::test]
async fn preflight_draft_without_a_literal_block_stays_selected() {
    let earlier = candidate(EARLIER, "An operator manual mentions the station.").await;
    let later = candidate("The opening date is recorded as 2031.", "Opening year: 2031.").await;
    assert!(!answer_needs_literal_revision(&later.verification_stage));

    let selected = select_preflight_candidate(uuid::Uuid::nil(), QUESTION, Some(earlier), later)
        .await
        .unwrap();
    assert_eq!(
        selected.verification_stage.generation.answer,
        "The opening date is recorded as 2031."
    );
}

#[tokio::test]
async fn fast_path_draft_that_clears_preflight_evidence_is_accepted_without_regeneration() {
    let draft = "Backups use daily snapshots stored in Postgres tables for all core clusters with retention verified.";
    let evidence = "Backups use daily snapshots stored in Postgres tables for all core clusters with retention verified and monitored by ops.";
    let mut generation = verification_stage(draft.into(), evidence.into()).generation;
    generation.primary_answer_chunks[0].excerpt = evidence.into();
    generation.primary_answer_chunks[0].source_text = evidence.into();

    let outcome = evaluate_fast_path_draft_against_preflight(
        uuid::Uuid::nil(),
        QUESTION,
        1,
        draft,
        generation,
    )
    .await
    .unwrap();
    assert!(matches!(outcome, FastPathReuseOutcome::Accepted(_)));
}

#[tokio::test]
async fn fast_path_draft_with_unsupported_literal_requests_revision_or_fallback() {
    let draft = UNSUPPORTED;
    let mut generation = verification_stage(draft.into(), PREFLIGHT_EVIDENCE.into()).generation;
    generation.intent_profile.exact_literal_technical = true;
    generation.primary_answer_chunks[0].excerpt = PREFLIGHT_EVIDENCE.into();
    generation.primary_answer_chunks[0].source_text = PREFLIGHT_EVIDENCE.into();

    let outcome = evaluate_fast_path_draft_against_preflight(
        uuid::Uuid::nil(),
        QUESTION,
        1,
        draft,
        generation,
    )
    .await
    .unwrap();
    assert!(matches!(outcome, FastPathReuseOutcome::NeedsLiteralRevision(_)));
}
