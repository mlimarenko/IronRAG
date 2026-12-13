use super::*;

#[test]
fn verify_answer_rejects_inline_identifier_substrings_and_joined_words() {
    for (literal, source) in [
        ("Data", "Metadata is stored here."),
        ("query_turn", "query_turns stores conversation messages."),
        ("token", "Use access_token for authentication."),
        ("MetaData", "Meta Data is described here."),
        ("данные", "Здесь описаны метаданные."),
    ] {
        let answer = format!("The documented identifier is `{literal}`.");
        let verification =
            verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
                question: "Which identifier is documented?",
                answer: &answer,
                intent_profile: &QueryIntentProfile::default(),
                evidence: &empty_authoritative_evidence(),
                chunks: &[runtime_chunk(source)],
                assistant_grounding: &AssistantGroundingEvidence::default(),
            });
        assert_eq!(
            verification.state,
            QueryVerificationState::InsufficientEvidence,
            "{literal} from {source}"
        );
        assert_eq!(verification.unsupported_literals, vec![literal], "{source}");
    }
}

#[test]
fn verify_answer_preserves_supported_inline_identifier_boundaries() {
    for (literal, source) in [
        ("Data", "The Data field holds the result."),
        ("Data", "Metadata differs from Data."),
        ("query_turn", "Select from public.query_turn;"),
        ("query_turn", "The `query_turn` table is documented."),
        ("query_turn", "The query\\_turn table is documented."),
        ("Data", "The &#68;ata field is documented."),
        ("данные", "Здесь описаны данные."),
    ] {
        let answer = format!("The documented identifier is `{literal}`.");
        let verification =
            verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
                question: "Which identifier is documented?",
                answer: &answer,
                intent_profile: &QueryIntentProfile::default(),
                evidence: &empty_authoritative_evidence(),
                chunks: &[runtime_chunk(source)],
                assistant_grounding: &AssistantGroundingEvidence::default(),
            });
        assert_eq!(
            verification.state,
            QueryVerificationState::PartiallySupported,
            "{literal} from {source}"
        );
        assert!(
            verification.unsupported_literals.is_empty(),
            "{source}: {:?}",
            verification.unsupported_literals
        );
    }
}

#[test]
fn verify_answer_deduplication_preserves_word_boundaries_in_both_orders() {
    for (supported, unsupported, source) in [
        ("Meta Data", "MetaData", "Meta Data is described here."),
        ("ALLOW ACCESS=true", "ALLOWACCESS=true", "ALLOW ACCESS=true"),
    ] {
        for (first, second) in [(supported, unsupported), (unsupported, supported)] {
            let answer = format!("The documented names are `{first}` and `{second}`.");
            let verification =
                verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
                    question: "Which names are documented?",
                    answer: &answer,
                    intent_profile: &QueryIntentProfile::default(),
                    evidence: &empty_authoritative_evidence(),
                    chunks: &[runtime_chunk(source)],
                    assistant_grounding: &AssistantGroundingEvidence::default(),
                });
            assert_eq!(
                verification.state,
                QueryVerificationState::InsufficientEvidence,
                "{answer}"
            );
            assert_eq!(verification.unsupported_literals, vec![unsupported], "{answer}");
        }
    }
}

#[test]
fn verify_answer_allows_user_supplied_scope_literals() {
    let verification = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: "Which `alpha-*` modules exist?",
        answer: "For `alpha-*`, the grounded context mentions Alpha Sync.",
        intent_profile: &QueryIntentProfile::default(),
        evidence: &empty_authoritative_evidence(),
        chunks: &[runtime_chunk("The grounded context mentions Alpha Sync.")],
        assistant_grounding: &AssistantGroundingEvidence::default(),
    });

    assert_eq!(verification.state, QueryVerificationState::NotRun);
    assert!(verification.warnings.iter().all(|warning| warning.code != "unsupported_literal"));
}

#[test]
fn verify_answer_does_not_ground_non_wildcard_literals_from_question() {
    let verification = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: "Is `/not-grounded` configured?",
        answer: "The configured endpoint is `/not-grounded`.",
        intent_profile: &QueryIntentProfile::default(),
        evidence: &empty_authoritative_evidence(),
        chunks: &[runtime_chunk("The docs mention a stable endpoint but do not name it.")],
        assistant_grounding: &AssistantGroundingEvidence::default(),
    });

    assert_eq!(verification.state, QueryVerificationState::InsufficientEvidence);
    assert!(
        verification.warnings.iter().any(|warning| warning.code == "unsupported_literal"),
        "{:?}",
        verification.warnings
    );
}

#[test]
fn verify_answer_accepts_method_path_literal_when_method_and_path_are_grounded() {
    let verification = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: "Which endpoints are needed?",
        answer: "The endpoint is `GET /system/info`.",
        intent_profile: &QueryIntentProfile {
            exact_literal_technical: true,
            ..QueryIntentProfile::default()
        },
        evidence: &AuthoritativeAnswerEvidence {
            bundle: None,
            chunk_rows: vec![KnowledgeChunkRow {
                chunk_id: Uuid::now_v7(),
                workspace_id: Uuid::now_v7(),
                library_id: Uuid::now_v7(),
                document_id: Uuid::now_v7(),
                revision_id: Uuid::now_v7(),
                chunk_index: 0,
                chunk_kind: Some("paragraph".to_string()),
                content_text:
                    "Send a GET request to /system/info to fetch the current checkout server status"
                        .to_string(),
                normalized_text:
                    "Send a GET request to /system/info to fetch the current checkout server status"
                        .to_string(),
                span_start: Some(0),
                span_end: Some(80),
                token_count: Some(12),
                support_block_ids: vec![],
                section_path: vec![],
                heading_trail: vec![],
                literal_digest: None,
                chunk_state: "active".to_string(),
                text_generation: Some(1),
                vector_generation: Some(1),
                quality_score: None,

                window_text: None,

                occurred_at: None,
                occurred_until: None,
            }],
            structured_blocks: Vec::new(),
            technical_facts: Vec::new(),
        },
        chunks: &[],
        assistant_grounding: &AssistantGroundingEvidence::default(),
    });

    assert_eq!(verification.state, QueryVerificationState::PartiallySupported);
    assert!(
        verification
            .warnings
            .iter()
            .any(|warning| { warning.code == "semantic_verification_partial" })
    );
}

#[test]
fn verify_answer_rejects_method_path_literal_spread_across_fragments() {
    let verification = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: "Which endpoints are needed?",
        answer: "The endpoint is `GET /system/info`.",
        intent_profile: &QueryIntentProfile {
            exact_literal_technical: true,
            ..QueryIntentProfile::default()
        },
        evidence: &empty_authoritative_evidence(),
        chunks: &[
            runtime_chunk("The method GET is used for status requests."),
            runtime_chunk("The path /system/info is mentioned in an unrelated example."),
        ],
        assistant_grounding: &AssistantGroundingEvidence::default(),
    });

    assert_eq!(verification.state, QueryVerificationState::InsufficientEvidence);
    assert_eq!(verification.unsupported_literals, vec!["GET /system/info"]);
}

#[test]
fn generated_grounded_answer_cannot_support_its_own_literal() {
    let grounding = AssistantGroundingEvidence {
        word_counts: Vec::new(),
        verification_corpus: vec![
            "[MCP tool result: grounded_answer]\ncontent:\nRun `democtl invented --flag`.\nstructuredContent:\n{\"answerBody\":\"Run `democtl invented --flag`.\"}".to_owned(),
        ],
        document_references: Vec::new(),
    };
    let verification = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: "Which command is required?",
        answer: "Run `democtl invented --flag`.",
        intent_profile: &QueryIntentProfile::default(),
        evidence: &empty_authoritative_evidence(),
        chunks: &[runtime_chunk("Run democtl present --flag.")],
        assistant_grounding: &grounding,
    });
    assert_ne!(verification.state, QueryVerificationState::Verified);
    assert!(verification.warnings.iter().any(|warning| warning.code == "unsupported_literal"));
}

#[test]
fn verify_answer_accepts_literals_grounded_by_runtime_corpus() {
    let verification = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: "what is the logic in the code",
        answer: "These files show backend logic in Rust. `query_repository.rs` stores `query_conversation`, `query_turn`, and `query_execution`. `audit_repository.rs` filters audit by `action_kind` and writes `iam.bootstrap.claim`.",
        intent_profile: &QueryIntentProfile::default(),
        evidence: &empty_authoritative_evidence(),
        chunks: &[],
        assistant_grounding: &AssistantGroundingEvidence {
            word_counts: Vec::new(),
            verification_corpus: vec![
                "query_repository.rs: from query_conversation and query_turn joined to query_execution"
                    .to_string(),
                "audit_repository.rs: append_audit_event filters by action_kind and writes iam.bootstrap.claim"
                    .to_string(),
            ],
            document_references: Vec::new(),
        },
    });

    assert_eq!(verification.state, QueryVerificationState::PartiallySupported);
    assert!(verification.warnings.iter().all(|warning| warning.code != "unsupported_literal"));
}

#[test]
fn verify_answer_rejects_source_metadata_literals_without_excerpt_support() {
    let verification = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: "Which source was cited?",
        answer: "Use `configSecret` from `https://example.test/docs/alpha`.",
        intent_profile: &QueryIntentProfile::default(),
        evidence: &empty_authoritative_evidence(),
        chunks: &[],
        assistant_grounding: &AssistantGroundingEvidence {
            word_counts: Vec::new(),
            verification_corpus: Vec::new(),
            document_references: vec![
                crate::services::query::assistant_grounding::AssistantGroundingDocumentReference {
                    document_id: Uuid::now_v7(),
                    revision_id: Some(Uuid::now_v7()),
                    document_title: "configSecret".to_string(),
                    source_uri: Some("https://example.test/docs/alpha".to_string()),
                    source_access: None,
                    slice_start_offset: 0,
                    slice_end_offset: 24,
                    excerpt: "The Alpha Guide is the cited source.".to_string(),
                    rank: 1,
                },
            ],
        },
    });

    assert_eq!(verification.state, QueryVerificationState::InsufficientEvidence);
    assert!(verification.warnings.iter().any(|warning| warning.code == "unsupported_literal"));
    assert!(verification.unsupported_literals.iter().any(|literal| literal == "configSecret"));
    assert!(
        verification
            .unsupported_literals
            .iter()
            .any(|literal| literal == "https://example.test/docs/alpha")
    );
}

#[test]
fn verify_answer_records_unsupported_literals_for_revision_guard() {
    let verification = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: "Which command is required?",
        answer: "Run `democtl missing --flag`.",
        intent_profile: &QueryIntentProfile::default(),
        evidence: &empty_authoritative_evidence(),
        chunks: &[runtime_chunk("Run democtl present --flag.")],
        assistant_grounding: &AssistantGroundingEvidence::default(),
    });

    assert_eq!(verification.state, QueryVerificationState::InsufficientEvidence);
    assert_eq!(verification.unsupported_literals, vec!["democtl missing --flag"]);
}
