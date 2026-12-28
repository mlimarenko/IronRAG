use super::{ExtractTechnicalFactsCommand, TechnicalFactService, block_supports_endpoint_method};
use crate::shared::extraction::{
    structured_document::{StructuredBlockData, StructuredBlockKind},
    table_markdown::parse_markdown_table_row,
    technical_facts::TechnicalFactKind,
};
use std::collections::BTreeSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[test]
fn native_table_consumer_technical_facts_exclude_only_pre_row_metadata() {
    use crate::shared::extraction::table_markdown::{
        SemanticTableContext, build_semantic_table_row_text,
    };
    let source = build_semantic_table_row_text(
        SemanticTableContext {
            sheet_name: Some("source namespace"),
            table_ref: Some(7),
            ..Default::default()
        },
        0,
        &["Table Ref".into(), "Endpoint".into()],
        &["actual field".into(), "GET /api/items".into()],
    );
    assert_eq!(
        super::preferred_block_text(StructuredBlockKind::TableRow, "", &source),
        "Table Ref: actual field | Endpoint: GET /api/items"
    );
}

// extracts_branded_identifiers_from_catalog_link_list_items — REMOVED.
// Branded identifier heuristic was the noisiest extractor and is now
// delegated to the LLM's entity extraction pipeline.

#[test]
fn branded_identifier_extraction_no_longer_produces_facts() {
    // Verify the branded heuristic is truly gone — no `Identifier`
    // facts from heading phrases or list item links.
    let service = TechnicalFactService::new();
    let result = service
        .extract_from_blocks(
            ExtractTechnicalFactsCommand {
                revision_id: Uuid::now_v7(),
                document_id: Uuid::now_v7(),
                workspace_id: Uuid::now_v7(),
                library_id: Uuid::now_v7(),
                blocks: vec![
                    StructuredBlockData {
                        block_id: Uuid::now_v7(),
                        ordinal: 0,
                        block_kind: StructuredBlockKind::Heading,
                        text: "Acme Software Products - Acme Software Products - Example"
                            .to_string(),
                        normalized_text:
                            "Acme Software Products - Acme Software Products - Example".to_string(),
                        heading_trail: vec![
                            "Acme Software Products - Acme Software Products - Example".to_string(),
                        ],
                        section_path: vec!["acme-software-products".to_string()],
                        page_number: None,
                        source_span: None,
                        parent_block_id: None,
                        table_coordinates: None,
                        code_language: None,
                        is_boilerplate: false,
                    },
                    StructuredBlockData {
                        block_id: Uuid::now_v7(),
                        ordinal: 1,
                        block_kind: StructuredBlockKind::ListItem,
                        text:
                            "- [Operations Console](https://docs.example.test/operations-console)"
                                .to_string(),
                        normalized_text:
                            "- [Operations Console](https://docs.example.test/operations-console)"
                                .to_string(),
                        heading_trail: vec![
                            "Acme Software Products - Acme Software Products - Example".to_string(),
                        ],
                        section_path: vec!["acme-software-products".to_string()],
                        page_number: None,
                        source_span: None,
                        parent_block_id: None,
                        table_coordinates: None,
                        code_language: None,
                        is_boilerplate: false,
                    },
                    StructuredBlockData {
                        block_id: Uuid::now_v7(),
                        ordinal: 2,
                        block_kind: StructuredBlockKind::ListItem,
                        text: "- [POS](https://docs.example.test/pos)".to_string(),
                        normalized_text: "- [POS](https://docs.example.test/pos)".to_string(),
                        heading_trail: vec![
                            "Acme Software Products - Acme Software Products - Example".to_string(),
                        ],
                        section_path: vec!["acme-software-products".to_string()],
                        page_number: None,
                        source_span: None,
                        parent_block_id: None,
                        table_coordinates: None,
                        code_language: None,
                        is_boilerplate: false,
                    },
                ],
            },
            &CancellationToken::new(),
        )
        .expect("technical facts extracted");

    let identifiers = result
        .facts
        .iter()
        .filter(|fact| fact.fact_kind.as_str() == "identifier")
        .map(|fact| fact.display_value.as_str())
        .collect::<Vec<_>>();

    assert!(
        identifiers.is_empty(),
        "branded identifier heuristic should no longer produce facts, got: {:?}",
        identifiers
    );
}

#[test]
fn extracts_endpoint_methods_and_query_parameter_names() {
    let service = TechnicalFactService::new();
    let result = service
        .extract_from_blocks(
            ExtractTechnicalFactsCommand {
                revision_id: Uuid::now_v7(),
                document_id: Uuid::now_v7(),
                workspace_id: Uuid::now_v7(),
                library_id: Uuid::now_v7(),
                blocks: vec![StructuredBlockData {
                    block_id: Uuid::now_v7(),
                    ordinal: 0,
                    block_kind: StructuredBlockKind::EndpointBlock,
                    text: "GET https://api.example.test/orders?pageNumber=1&pageSize=25"
                        .to_string(),
                    normalized_text: "GET https://api.example.test/orders?pageNumber=1&pageSize=25"
                        .to_string(),
                    heading_trail: vec!["Orders".to_string()],
                    section_path: vec!["orders".to_string()],
                    page_number: None,
                    source_span: None,
                    parent_block_id: None,
                    table_coordinates: None,
                    code_language: None,
                    is_boilerplate: false,
                }],
            },
            &CancellationToken::new(),
        )
        .expect("technical facts extracted");

    let fact_kinds = result
        .facts
        .iter()
        .map(|fact| (fact.fact_kind.as_str().to_string(), fact.display_value.clone()))
        .collect::<Vec<_>>();

    assert!(fact_kinds.contains(&("http_method".to_string(), "GET".to_string())));
    assert!(fact_kinds.contains(&(
        "url".to_string(),
        "https://api.example.test/orders?pageNumber=1&pageSize=25".to_string()
    )));
    assert!(fact_kinds.contains(&("endpoint_path".to_string(), "/orders".to_string())));
    assert!(fact_kinds.contains(&("parameter_name".to_string(), "pageNumber".to_string())));
    assert!(fact_kinds.contains(&("parameter_name".to_string(), "pageSize".to_string())));
}

#[test]
fn endpoint_comments_keep_routes_without_publishing_comment_markers() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::EndpointBlock,
        "// Endpoint: GET /ready\n/// | POST | `/order` | Create |\n/// Notes",
        None,
    )]);
    let paths = facts
        .iter()
        .filter(|fact| fact.fact_kind == TechnicalFactKind::EndpointPath)
        .map(|fact| fact.display_value.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(paths, BTreeSet::from(["/order", "/ready"]));
}

#[test]
fn endpoint_facts_keep_url_templates_and_ignore_inline_comment_markers() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::EndpointBlock,
        "GET https://api.example.test/orders/{id}\n//comment\n//!docs\n///\nGET /items // note\n// GET /jobs/:id\nGET //host/path\nGET \"https://api.example.test/quoted/{id}\"",
        None,
    )]);
    let values = |kind| {
        facts
            .iter()
            .filter(|fact| fact.fact_kind == kind)
            .map(|fact| fact.display_value.as_str())
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        values(TechnicalFactKind::EndpointPath),
        BTreeSet::from(["/orders/{id}", "/items", "/jobs/:id", "//host/path", "/quoted/{id}"])
    );
    assert_eq!(
        values(TechnicalFactKind::Url),
        BTreeSet::from([
            "https://api.example.test/orders/{id}",
            "https://api.example.test/quoted/{id}"
        ])
    );
    assert!(block_supports_endpoint_method(
        StructuredBlockKind::EndpointBlock,
        "GET https://api.example.test/orders/{id}",
        "",
        "/orders/{id}",
        "GET"
    ));
}

#[test]
fn endpoint_paths_keep_complete_template_parameters() {
    let row = "Table: Resources | Row 2 | Method: PATCH | Action: Update | Pattern: /jobs/{id}";
    assert!(block_supports_endpoint_method(
        StructuredBlockKind::TableRow,
        "",
        row,
        "/jobs/{id}",
        "PATCH",
    ));
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::EndpointBlock,
        "/// | GET | `/jobs/:id` | Read |\nPUT /jobs/{id}\nPATCH /jobs/{id\nGET /v{version}/items/{item_id}.json?view=short\nUse /ready. Check `/file.`",
        None,
    )]);
    let paths = facts
        .iter()
        .filter(|fact| fact.fact_kind == TechnicalFactKind::EndpointPath)
        .map(|fact| fact.display_value.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        paths,
        BTreeSet::from([
            "/jobs/:id",
            "/jobs/{id}",
            "/v{version}/items/{item_id}.json",
            "/ready",
            "/file."
        ])
    );
}

#[test]
fn http_methods_require_a_method_literal_or_a_request_target() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::EndpointBlock,
        "/// Get the current state.\n// Only the owner can delete\nYou will get an error at /orders.\nPOST requests create orders.\n/// | patch | `/orders` |\nput /ready",
        None,
    )]);
    let methods = facts
        .iter()
        .filter(|fact| fact.fact_kind == TechnicalFactKind::HttpMethod)
        .map(|fact| fact.display_value.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(methods, BTreeSet::from(["PATCH", "POST", "PUT"]));
}

#[test]
fn parameter_names_require_a_whole_key_or_query_pair() {
    let facts = extract_facts(vec![
        make_test_block(
            StructuredBlockKind::ListItem,
            "- Request format: XML\n- Clients use https://example.test/a?sortKey=asc\n- **FirstApp**: accepts XML\n- `pageSize`: 20\n- pageOffset=0\n* - PAGE_LIMIT: 50\n* - Extra details: none\n- --page-size: 20",
            None,
        ),
        make_test_block(
            StructuredBlockKind::EndpointBlock,
            "**Successful request** (`https://example.test/a`):",
            None,
        ),
        make_test_block(StructuredBlockKind::TableRow, "| Request body | Details |", None),
        make_test_block(StructuredBlockKind::TableRow, "| `sortOrder` | descending |", None),
    ]);
    let names = facts
        .iter()
        .filter(|fact| fact.fact_kind.as_str() == "parameter_name")
        .map(|fact| fact.display_value.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        ["--page-size", "PAGE_LIMIT", "pageOffset", "pageSize", "sortKey", "sortOrder"]
    );
}

#[test]
fn table_rows_skip_business_table_url_noise_for_fact_extraction() {
    let service = TechnicalFactService::new();
    let raw_row =
        "| 1 | FAB0d41d5b5d22c | Ferrell LLC | https://price.net/ | Papua New Guinea | Plastics |";
    assert_eq!(parse_markdown_table_row(raw_row).len(), 6);
    let result = service.extract_from_blocks(ExtractTechnicalFactsCommand {
        revision_id: Uuid::now_v7(),
        document_id: Uuid::now_v7(),
        workspace_id: Uuid::now_v7(),
        library_id: Uuid::now_v7(),
        blocks: vec![
            StructuredBlockData {
                block_id: Uuid::now_v7(),
                ordinal: 0,
                block_kind: StructuredBlockKind::Table,
                text: "| Index | Organization Id | Name | Website | Country | Industry |\n| --- | --- | --- | --- | --- | --- |\n| 1 | FAB0d41d5b5d22c | Ferrell LLC | https://price.net/ | Papua New Guinea | Plastics |".to_string(),
                normalized_text: "| Index | Organization Id | Name | Website | Country | Industry |\n| --- | --- | --- | --- | --- | --- |\n| 1 | FAB0d41d5b5d22c | Ferrell LLC | https://price.net/ | Papua New Guinea | Plastics |".to_string(),
                heading_trail: vec!["organizations-100".to_string()],
                section_path: vec!["organizations_100".to_string()],
                page_number: None,
                source_span: None,
                parent_block_id: None,
                table_coordinates: None,
                code_language: None,
                is_boilerplate: false,
            },
            StructuredBlockData {
                block_id: Uuid::now_v7(),
                ordinal: 1,
                block_kind: StructuredBlockKind::TableRow,
                text: raw_row.to_string(),
                normalized_text: "Sheet: organizations-100 | Row 1 | Index: 1 | Organization Id: FAB0d41d5b5d22c | Name: Ferrell LLC | Website: https://price.net/ | Country: Papua New Guinea | Industry: Plastics".to_string(),
                heading_trail: vec!["organizations-100".to_string()],
                section_path: vec!["organizations_100".to_string()],
                page_number: None,
                source_span: None,
                parent_block_id: None,
                table_coordinates: None,
                code_language: None,
                is_boilerplate: false,
            },
        ],
    }, &CancellationToken::new())
    .expect("technical facts extracted");

    assert!(!result.facts.iter().any(|fact| {
        fact.fact_kind.as_str() == "parameter_name" && fact.display_value == "Sheet"
    }));
    assert!(!result.facts.iter().any(|fact| {
        fact.fact_kind.as_str() == "parameter_name" && fact.display_value == "Index"
    }));
    assert!(result.facts.is_empty());
}

#[test]
fn table_rows_keep_formal_endpoint_facts_without_semantic_header_names() {
    let service = TechnicalFactService::new();
    let result = service.extract_from_blocks(ExtractTechnicalFactsCommand {
        revision_id: Uuid::now_v7(),
        document_id: Uuid::now_v7(),
        workspace_id: Uuid::now_v7(),
        library_id: Uuid::now_v7(),
        blocks: vec![StructuredBlockData {
            block_id: Uuid::now_v7(),
            ordinal: 0,
            block_kind: StructuredBlockKind::TableRow,
            text: "| GET | /orders | https://api.example.test/orders | 200 |".to_string(),
            normalized_text: "Sheet: API | Row 1 | A: GET | B: /orders | C: https://api.example.test/orders | D: 200".to_string(),
            heading_trail: vec!["api".to_string()],
            section_path: vec!["api".to_string()],
            page_number: None,
            source_span: None,
            parent_block_id: None,
            table_coordinates: None,
            code_language: None,
            is_boilerplate: false,
        }],
    }, &CancellationToken::new())
    .expect("technical facts extracted");

    let fact_kinds = result
        .facts
        .iter()
        .map(|fact| (fact.fact_kind.as_str().to_string(), fact.display_value.clone()))
        .collect::<Vec<_>>();
    assert!(fact_kinds.contains(&("http_method".to_string(), "GET".to_string())));
    assert!(fact_kinds.contains(&("endpoint_path".to_string(), "/orders".to_string())));
    assert!(
        fact_kinds.contains(&("url".to_string(), "https://api.example.test/orders".to_string()))
    );
}

#[test]
fn table_rows_abstain_when_only_semantic_headers_imply_technical_meaning() {
    let facts = extract_facts(vec![StructuredBlockData {
        block_id: Uuid::now_v7(),
        ordinal: 0,
        block_kind: StructuredBlockKind::TableRow,
        text: "| 404 | 8080 |".to_string(),
        normalized_text: "Sheet: Sample | Row 1 | Status: 404 | Port: 8080".to_string(),
        heading_trail: Vec::new(),
        section_path: Vec::new(),
        page_number: None,
        source_span: None,
        parent_block_id: None,
        table_coordinates: None,
        code_language: None,
        is_boilerplate: false,
    }]);

    assert!(facts.is_empty(), "ambiguous table values must not become technical facts");
}

fn make_test_block(
    kind: StructuredBlockKind,
    text: &str,
    code_language: Option<&str>,
) -> StructuredBlockData {
    StructuredBlockData {
        block_id: Uuid::now_v7(),
        ordinal: 0,
        block_kind: kind,
        text: text.to_string(),
        normalized_text: text.to_string(),
        heading_trail: Vec::new(),
        section_path: Vec::new(),
        page_number: None,
        source_span: None,
        parent_block_id: None,
        table_coordinates: None,
        code_language: code_language.map(str::to_string),
        is_boilerplate: false,
    }
}

fn extract_facts(
    blocks: Vec<StructuredBlockData>,
) -> Vec<crate::domains::knowledge::TypedTechnicalFact> {
    TechnicalFactService::new()
        .extract_from_blocks(
            ExtractTechnicalFactsCommand {
                revision_id: Uuid::now_v7(),
                document_id: Uuid::now_v7(),
                workspace_id: Uuid::now_v7(),
                library_id: Uuid::now_v7(),
                blocks,
            },
            &CancellationToken::new(),
        )
        .expect("technical facts extracted")
        .facts
}

#[test]
fn extracts_environment_variables() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::Paragraph,
        "Set $DATABASE_URL and process.env.API_KEY before starting",
        None,
    )]);

    let env_vars: Vec<_> =
        facts.iter().filter(|f| f.fact_kind.as_str() == "environment_variable").collect();

    assert!(
        env_vars.len() >= 2,
        "expected at least 2 environment variables, found {}: {:?}",
        env_vars.len(),
        env_vars.iter().map(|f| &f.display_value).collect::<Vec<_>>()
    );
}

#[test]
fn environment_conflicts_belong_to_the_assigned_field() {
    for (kind, prefix, separator) in [
        (StructuredBlockKind::MetadataBlock, "", ":"),
        (StructuredBlockKind::CodeBlock, "let ", " ="),
        (StructuredBlockKind::CodeBlock, "const ", " ="),
    ] {
        let text = format!(
            "{prefix}read_limit{separator} std::env::var(\"READ_LIMIT\")\n{prefix}write_limit{separator} std::env::var(\"WRITE_LIMIT\")\n{prefix}read_limit{separator} std::env::var(\"OTHER_LIMIT\")"
        );
        let facts = extract_facts(vec![make_test_block(kind, &text, None)]);
        let group = |name| {
            facts
                .iter()
                .find(|f| f.fact_kind.as_str() == "environment_variable" && f.display_value == name)
                .expect("environment lookup")
                .conflict_group_id
                .as_deref()
        };
        assert!(group("WRITE_LIMIT").is_none());
        assert!(group("READ_LIMIT").is_some());
        assert_eq!(group("READ_LIMIT"), group("OTHER_LIMIT"));
    }
}

#[test]
fn environment_context_does_not_promote_bare_uppercase_tokens() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::Paragraph,
        "environment DATABASE_URL",
        None,
    )]);

    assert!(!facts.iter().any(|fact| fact.fact_kind.as_str() == "environment_variable"));
}

#[test]
fn extracts_version_numbers() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::Paragraph,
        "Requires version v2.3.1 or later",
        None,
    )]);

    let versions: Vec<_> =
        facts.iter().filter(|f| f.fact_kind.as_str() == "version_number").collect();

    assert!(!versions.is_empty(), "expected at least one VersionNumber fact");
    assert!(
        versions.iter().any(|f| f.display_value.contains("2.3.1")),
        "expected a version containing '2.3.1', got: {:?}",
        versions.iter().map(|f| &f.display_value).collect::<Vec<_>>()
    );
}

#[test]
fn version_context_does_not_promote_bare_numeric_literals() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::Paragraph,
        "version 2.3.1; release 2026.07",
        None,
    )]);

    assert!(!facts.iter().any(|fact| fact.fact_kind.as_str() == "version_number"));
}

#[test]
fn error_context_does_not_promote_an_ambiguous_identifier() {
    let facts =
        extract_facts(vec![make_test_block(StructuredBlockKind::Paragraph, "error E1234", None)]);

    assert!(!facts.iter().any(|fact| fact.fact_kind.as_str() == "error_code"));
}

#[test]
fn semantic_port_context_does_not_promote_a_bare_number() {
    let facts =
        extract_facts(vec![make_test_block(StructuredBlockKind::Paragraph, "port 8080", None)]);

    assert!(!facts.iter().any(|fact| fact.fact_kind.as_str() == "port"));
}

#[test]
fn explicit_url_authority_keeps_its_port() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::Paragraph,
        "https://api.example.test:8443/orders",
        None,
    )]);

    assert!(
        facts
            .iter()
            .any(|fact| { fact.fact_kind.as_str() == "port" && fact.display_value == "8443" })
    );
}

#[test]
fn semantic_status_context_does_not_promote_a_bare_number() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::EndpointBlock,
        "status 404",
        None,
    )]);

    assert!(!facts.iter().any(|fact| fact.fact_kind.as_str() == "status_code"));
}

#[test]
fn http_response_grammar_keeps_its_status_code() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::EndpointBlock,
        "HTTP/1.1 404",
        None,
    )]);

    assert!(
        facts.iter().any(|fact| {
            fact.fact_kind.as_str() == "status_code" && fact.display_value == "404"
        })
    );
}

#[test]
fn block_labels_are_not_protocols_but_distinct_assignments_still_conflict() {
    let facts = extract_facts(
        [
            r#"resource "socket_listener" "tcp" {"#,
            r#"resource "socket_listener" udp { protocol = "https" }"#,
            r#"data socket_listener grpc {"#,
            r#"protocol = "http""#,
            r#"protocol = "https""#,
        ]
        .map(|line| make_test_block(StructuredBlockKind::Paragraph, line, None))
        .into(),
    );
    let protocols = facts
        .iter()
        .filter(|fact| fact.fact_kind == super::TechnicalFactKind::Protocol)
        .collect::<Vec<_>>();
    assert_eq!(
        protocols.iter().map(|fact| fact.display_value.as_str()).collect::<Vec<_>>(),
        ["http", "https", "https"]
    );
    let conflicts =
        protocols.iter().filter_map(|fact| fact.conflict_group_id.as_ref()).collect::<Vec<_>>();
    assert_eq!(conflicts.len(), 2);
    assert_eq!(conflicts[0], conflicts[1]);
}

#[test]
fn auth_prose_does_not_create_protocol_facts() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::EndpointBlock,
        "Bearer token, Basic auth, and OAuth are mentioned in prose",
        None,
    )]);

    assert!(facts.iter().all(|fact| fact.fact_kind.as_str() != "auth_rule"));
}

#[test]
fn explicit_authorization_header_keeps_formal_auth_scheme() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::EndpointBlock,
        "Authorization: Bearer opaque-credential",
        None,
    )]);

    assert!(facts.iter().any(|fact| {
        fact.fact_kind.as_str() == "auth_rule" && fact.display_value == "bearer_token"
    }));
}

#[test]
fn extracts_code_identifiers_from_python_code_blocks() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::CodeBlock,
        "def build_router(state):\n    pass\n\nclass AppRouter:\n    pass",
        Some("python"),
    )]);

    let code_idents: Vec<_> =
        facts.iter().filter(|f| f.fact_kind.as_str() == "code_identifier").collect();

    assert!(
        code_idents.iter().any(|f| f.display_value == "build_router"),
        "expected CodeIdentifier for 'build_router', got: {:?}",
        code_idents.iter().map(|f| &f.display_value).collect::<Vec<_>>()
    );
}

#[test]
fn swift_identifiers_keep_their_block_and_quoted_names() {
    let swift = make_test_block(
        StructuredBlockKind::CodeBlock,
        "class Loader {\n    func `load empty page`() {}\n}",
        Some("swift"),
    );
    let block_id = swift.block_id;
    let facts = extract_facts(vec![
        swift,
        make_test_block(StructuredBlockKind::CodeBlock, "// Loader", None),
    ]);
    let identifiers: Vec<_> = facts
        .iter()
        .filter(|fact| fact.fact_kind == TechnicalFactKind::CodeIdentifier)
        .map(|fact| {
            assert_eq!(fact.support_block_ids, [block_id]);
            fact.display_value.as_str()
        })
        .collect();
    assert_eq!(identifiers, ["Loader", "`load empty page`"]);
}

#[test]
fn no_code_identifiers_from_unsupported_language() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::CodeBlock,
        "fn build_router() {}",
        Some("unsupported"),
    )]);

    let code_idents: Vec<_> =
        facts.iter().filter(|f| f.fact_kind.as_str() == "code_identifier").collect();

    assert!(
        code_idents.is_empty(),
        "expected no CodeIdentifier for unsupported language, got: {:?}",
        code_idents.iter().map(|f| &f.display_value).collect::<Vec<_>>()
    );
}

#[test]
fn extracts_config_keys_from_json() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::CodeBlock,
        "{\"max_connections\": 200, \"shared_buffers\": \"256MB\"}",
        Some("json"),
    )]);

    let config_keys: Vec<_> =
        facts.iter().filter(|f| f.fact_kind.as_str() == "configuration_key").collect();

    assert!(!config_keys.is_empty(), "expected at least one ConfigurationKey fact, got none");
    let key_names: Vec<_> = config_keys.iter().map(|f| f.display_value.as_str()).collect();
    assert!(
        key_names.contains(&"max_connections"),
        "expected 'max_connections', got: {:?}",
        key_names
    );
}

#[test]
fn parsed_keys_are_distinct_fields_not_conflicting_values() {
    for (language, text) in [
        ("yaml", "left:\n  enabled: true\nright:\n  enabled: true"),
        ("json", "{\n\"left\": {\"enabled\": true},\n\"right\": {\"enabled\": true}\n}"),
        ("toml", "[left]\nenabled = true\n[right]\nenabled = true"),
    ] {
        let block = make_test_block(StructuredBlockKind::CodeBlock, text, Some(language));
        let id = block.block_id;
        let facts = extract_facts(vec![block]);
        let keys = facts.iter().filter(|fact| fact.fact_kind.as_str() == "configuration_key");
        let names = keys
            .map(|fact| {
                assert_eq!(fact.support_block_ids, [id]);
                assert!(fact.conflict_group_id.is_none(), "{language}");
                fact.display_value.as_str()
            })
            .collect::<Vec<_>>();
        assert_eq!(names, ["enabled", "left", "right"], "{language}");
    }
}

#[test]
fn differing_ports_of_the_same_endpoint_still_conflict() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::EndpointBlock,
        "https://example.test:8080/api\nhttps://example.test:8081/api",
        None,
    )]);
    let ports = facts.iter().filter(|fact| fact.fact_kind.as_str() == "port").collect::<Vec<_>>();
    assert_eq!(ports.len(), 2);
    assert!(ports[0].conflict_group_id.is_some());
    assert_eq!(ports[0].conflict_group_id, ports[1].conflict_group_id);
}

#[test]
fn extracts_config_keys_from_yaml() {
    let facts = extract_facts(vec![make_test_block(
        StructuredBlockKind::CodeBlock,
        "max_connections: 200\nshared_buffers: 256MB",
        Some("yaml"),
    )]);

    let config_keys: Vec<_> =
        facts.iter().filter(|f| f.fact_kind.as_str() == "configuration_key").collect();

    assert!(!config_keys.is_empty(), "expected YAML config keys to be extracted, got none");
    let key_names: Vec<_> = config_keys.iter().map(|f| f.display_value.as_str()).collect();
    assert!(
        key_names.contains(&"max_connections"),
        "expected 'max_connections' from YAML, got: {:?}",
        key_names
    );
}
