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
fn http_literals_require_the_method_and_exact_target_in_one_request() {
    for (source, supported) in [
        ("Send a CONNECT request to /Tunnel.", true),
        ("GET /other and CONNECT /Tunnel", true),
        ("DISCONNECT /Tunnel", false),
        ("CONNECT /tunnel", false),
        ("CONNECT /Tunnel/child", false),
        ("CONNECT /proxy/https://gateway.example/Tunnel", false),
        ("CONNECT https://gateway.example/Tunnel", true),
        ("CONNECT /other\nGET /Tunnel", false),
        ("CONNECT /other and GET /Tunnel", false),
    ] {
        let result = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
            question: "Which request?",
            answer: "`CONNECT /Tunnel`",
            intent_profile: &QueryIntentProfile::default(),
            evidence: &empty_authoritative_evidence(),
            chunks: &[runtime_chunk(source)],
            assistant_grounding: &AssistantGroundingEvidence::default(),
        });
        assert_eq!(result.unsupported_literals.is_empty(), supported, "{source}");
    }
}

#[test]
fn http_fields_must_belong_to_one_unambiguous_list_in_one_chunk() {
    let verify = |sources: &[&str]| {
        let mut evidence = empty_authoritative_evidence();
        let document = Uuid::now_v7();
        let revision = Uuid::now_v7();
        for source in sources {
            let mut row = sample_chunk_row(Uuid::now_v7(), document, revision);
            row.content_text = (*source).into();
            row.normalized_text.clone_from(&row.content_text);
            evidence.chunk_rows.push(row);
        }
        verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
            question: "Which request?",
            answer: "`GET /items`",
            intent_profile: &QueryIntentProfile::default(),
            evidence: &evidence,
            chunks: &[],
            assistant_grounding: &AssistantGroundingEvidence::default(),
        })
        .unsupported_literals
        .is_empty()
    };
    assert!(verify(&["## Endpoint\n\n- Method: `GET`\n\n- Path: `/items`\n- Format: JSON"]));
    assert!(verify(&["  * method: GET\n  * path: /items"]));
    assert!(verify(&["-  Method : GET\n- Path: /items"]));
    assert!(!verify(&["- Method: GET", "- Path: /items"]));
    for text in [
        "GET\n/items",
        "- Method: GET\n- Path: /Items",
        "- Method: GET\n- Path: /items/2",
        "- Method: GET\n  - Path: /items",
        "- Method: GET\n## Another endpoint\n- Path: /items",
        "- Method: GET\n- Path: /other\n- Path: /items",
        "- Method: GET\n- Path: /items\n- Method: POST",
        "- Method: GET\n- Path: /items\n-  Method: POST",
        "- Method: GET\n- Path: /items\n-\tPath : /other",
        "- Method: GET\n- Other: /items",
        "- Method: GET\n- Path: /items (obsolete)",
    ] {
        assert!(!verify(&[text]), "{text}");
    }
}

#[test]
fn distinct_request_targets_in_one_answer_are_verified_independently() {
    for (answer, rejected) in [
        ("`GET /admin` and `GET /Admin`", "GET /Admin"),
        ("`GET /Admin` and `GET /admin`", "GET /Admin"),
        ("`/admin` and `/Admin`", "/Admin"),
        ("`/admin` and `&#47;Admin`", "&#47;Admin"),
        ("`GET /admin` and `GET &#x2F;Admin`", "GET &#x2F;Admin"),
    ] {
        let result = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
            question: "Which routes?",
            answer,
            intent_profile: &QueryIntentProfile::default(),
            evidence: &empty_authoritative_evidence(),
            chunks: &[runtime_chunk("GET /admin")],
            assistant_grounding: &AssistantGroundingEvidence::default(),
        });
        assert_eq!(result.unsupported_literals, [rejected], "{answer}");
    }
}

#[test]
fn bare_request_target_requires_a_complete_case_sensitive_address() {
    for (source, supported) in [
        ("GET /status/ready-v2", false),
        ("GET /status/Ready", false),
        ("GET /gateway/status/ready", false),
        ("GET /proxy/https://example.org/status/ready", false),
        ("GET /status/ready?version=1", false),
        ("GET https://example.org/status/ready", true),
        ("The endpoint is `/status/ready`.", true),
        ("See [health](/status/ready).", true),
        ("endpoint=/status/ready", true),
        (r#"{"path":"/status/ready"}"#, true),
    ] {
        let result = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
            question: "Which route?",
            answer: "`/status/ready`",
            intent_profile: &QueryIntentProfile::default(),
            evidence: &empty_authoritative_evidence(),
            chunks: &[runtime_chunk(source)],
            assistant_grounding: &AssistantGroundingEvidence::default(),
        });
        assert_eq!(result.unsupported_literals.is_empty(), supported, "{source}");
    }
}

#[test]
fn address_wrappers_preserve_route_punctuation_and_encoded_query_parameters() {
    for (source, literal, supported) in [
        (r#"{"path":"/orders(current)"}"#, "/orders", false),
        (r#"{"path":"/orders(current)"}"#, "/orders(current)", true),
        ("GET /orders(current)", "GET /orders(current)", true),
        ("See [orders](/orders(current)).", "/orders(current)", true),
        ("Use (http://[::1]).", "http://[::1]", true),
        ("GET /orders(filter[0])", "GET /orders(filter[0])", true),
        ("GET /admin-v2", "&#47;Admin", false),
        ("GET /admin-v2", "&#32;/Admin", false),
        ("GET /Admin", "&#32;/Admin&#32;", true),
        ("GET /search?a=1&amp;b=2", "GET /search?a=1&b=2", true),
        ("GET /search?a=1&b=2", "GET /search?a=1&amp;b=2", true),
        ("GET&#10;/admin", "GET /admin", false),
        ("GET /other?next=/admin", "/admin", false),
        ("url=https://example.org/other?next=/admin", "/admin", false),
        ("url=https://example.org/other?next='/admin'", "/admin", false),
    ] {
        let result = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
            question: "Which request?",
            answer: &format!("`{literal}`"),
            intent_profile: &QueryIntentProfile::default(),
            evidence: &empty_authoritative_evidence(),
            chunks: &[runtime_chunk(source)],
            assistant_grounding: &AssistantGroundingEvidence::default(),
        });
        assert_eq!(result.unsupported_literals.is_empty(), supported, "{source} -> {literal}");
    }
}

#[test]
fn display_excerpt_cannot_create_a_request_or_shorten_an_assignment() {
    for (source, keyword, budget, unsupported, supported) in [
        (
            "Cancel using POST /orders/current",
            "cancel",
            26,
            "POST /orders/..",
            "POST /orders/current",
        ),
        ("Configure RETRIES=12345", "configure", 20, "RETRIES=12", "RETRIES=12345"),
    ] {
        let mut chunk = runtime_chunk(source);
        chunk.excerpt = focused_excerpt_for(source, &[keyword.into()], budget);
        assert!(chunk.excerpt.contains(unsupported), "{}", chunk.excerpt);
        for (literal, expected) in [(unsupported, false), (supported, true)] {
            let result = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
                question: "Which exact value is specified?",
                answer: &format!("`{literal}`"),
                intent_profile: &QueryIntentProfile::default(),
                evidence: &empty_authoritative_evidence(),
                chunks: std::slice::from_ref(&chunk),
                assistant_grounding: &AssistantGroundingEvidence::default(),
            });
            assert_eq!(result.unsupported_literals.is_empty(), expected, "{literal}");
        }
    }
}

#[test]
fn runtime_byte_limit_cannot_confirm_a_shortened_request_or_assignment() {
    use crate::services::query::execution::chunk_support::{
        MAX_EVIDENCE_SOURCE_UTF8_BYTES, chunk_answer_source_text,
    };
    for (literal, continuation, spare) in [
        ("GET /orders", "/current", 0),
        ("RETRIES=12", "345", 0),
        ("GET /orders/", "東京", 2),
        ("inventory", "worker", 0),
    ] {
        let mut chunk = runtime_chunk("");
        let mut row = sample_chunk_row(chunk.chunk_id, chunk.document_id, chunk.revision_id);
        row.chunk_kind = Some("code_block".into());
        let prefix = "x".repeat(MAX_EVIDENCE_SOURCE_UTF8_BYTES - literal.len() - 1 - spare);
        for (suffix, supported) in [(continuation, false), ("\nnext", true), ("", true)] {
            row.content_text = format!("{prefix}\n{literal}{suffix}");
            row.normalized_text.clone_from(&row.content_text);
            chunk.source_text = chunk_answer_source_text(&row);
            assert_eq!(chunk.source_text.ends_with(literal), supported, "{literal} {suffix:?}");
            let mut evidence = empty_authoritative_evidence();
            evidence.chunk_rows.push(row.clone());
            let result = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
                question: "Which exact value is specified?",
                answer: &format!("`{literal}`"),
                intent_profile: &QueryIntentProfile::default(),
                evidence: &evidence,
                chunks: std::slice::from_ref(&chunk),
                assistant_grounding: &AssistantGroundingEvidence::default(),
            });
            assert_eq!(result.unsupported_literals.is_empty(), supported, "{literal} {suffix:?}");
        }
    }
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
                    exact_chunk_window: None,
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
