use super::super::super::evidence_reproduction_tests::verification_stage;
use super::{
    PreflightAnswerCandidate, answer_needs_literal_revision, has_formal_blocker,
    select_preflight_candidate, verify_generated_answer,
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
