use crate::{iam_token_support, mcp_tool_call_support, temp_postgres_database};

use axum::response::IntoResponse;
use http_body_util::BodyExt;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use temp_postgres_database::TempPostgresDatabase;

use ironrag_backend::{
    app::{config::Settings, seed_clean_v1_ai_catalog, state::AppState},
    infra::repositories::catalog_repository,
    interfaces::http::{router, router_support::ApiError},
    mcp_types::{
        McpCapabilitySnapshot, McpDocumentHit, McpMutationOperationKind, McpMutationReceipt,
        McpMutationReceiptStatus, McpReadDocumentResponse, McpReadMode, McpReadabilityState,
        McpSearchDocumentsResponse, McpSearchExcerptKind,
    },
};

use anyhow::Context;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use tower::ServiceExt;

#[test]
fn capability_snapshot_omits_absent_workspace_scope_and_keeps_tool_list() -> anyhow::Result<()> {
    let value = serde_json::to_value(McpCapabilitySnapshot {
        token_id: Some(Uuid::nil()),
        token_kind: "instance_admin".to_string(),
        workspace_scope: None,
        visible_workspace_count: 2,
        visible_library_count: 4,
        tools: vec!["list_workspaces".to_string(), "search_documents".to_string()],
        tool_contract_version: 1,
        tool_contract_hash: "sha256:synthetic".to_string(),
        generated_at: Some(ironrag_contracts::Timestamp::now()),
    })?;

    assert!(value.get("workspaceScope").is_none());
    assert_eq!(value.get("tools"), Some(&json!(["list_workspaces", "search_documents"])));
    assert_eq!(value.get("toolContractVersion"), Some(&json!(1)));
    assert_eq!(value.get("toolContractHash"), Some(&json!("sha256:synthetic")));
    Ok(())
}

#[test]
fn read_response_preserves_nullability_for_unreadable_payloads() -> anyhow::Result<()> {
    let value = serde_json::to_value(McpReadDocumentResponse {
        document_hint: None,
        document_id: Uuid::nil(),
        document_title: "Unreadable memory".to_string(),
        library_id: Uuid::nil(),
        workspace_id: Uuid::nil(),
        latest_revision_id: None,
        read_mode: McpReadMode::Excerpt,
        readability_state: McpReadabilityState::Processing,
        readiness_kind: "processing".to_string(),
        graph_coverage_kind: "processing".to_string(),
        status_reason: Some("document is still being processed".to_string()),
        mime_type: None,
        source_uri: None,
        source_access: None,
        visual_description: None,
        content: None,
        slice_start_offset: 0,
        slice_end_offset: 0,
        total_content_length: None,
        continuation_token: None,
        has_more: false,
        chunk_references: Vec::new(),
        technical_fact_references: Vec::new(),
        entity_references: Vec::new(),
        relation_references: Vec::new(),
        evidence_references: Vec::new(),
    })?;

    assert!(value.get("latestRevisionId").is_none());
    assert!(value.get("content").is_none());
    assert!(value.get("totalContentLength").is_none());
    assert!(value.get("continuationToken").is_none());
    assert_eq!(value.get("readabilityState"), Some(&json!("processing")));
    Ok(())
}

#[test]
fn mutation_receipt_serializes_optional_runtime_and_failure_fields() -> anyhow::Result<()> {
    let value = serde_json::to_value(McpMutationReceipt {
        operation_id: Uuid::nil(),
        token_id: Uuid::nil(),
        workspace_id: Uuid::nil(),
        library_id: Uuid::nil(),
        document_id: None,
        operation_kind: McpMutationOperationKind::Upload,
        idempotency_key: "mcp-upload-1".to_string(),
        status: McpMutationReceiptStatus::Accepted,
        accepted_at: ironrag_contracts::Timestamp::now(),
        last_status_at: ironrag_contracts::Timestamp::now(),
        failure_kind: None,
    })?;

    assert!(value.get("documentId").is_some_and(serde_json::Value::is_null));
    assert!(value.get("failureKind").is_some_and(serde_json::Value::is_null));
    assert_eq!(value.get("operationKind"), Some(&json!("upload")));
    assert_eq!(value.get("status"), Some(&json!("accepted")));
    Ok(())
}

#[test]
fn search_responses_preserve_hit_order_and_nullability_for_unavailable_hits() -> anyhow::Result<()>
{
    let readable_document_id = Uuid::now_v7();
    let unavailable_document_id = Uuid::now_v7();
    let value = serde_json::to_value(McpSearchDocumentsResponse {
        query: "memory".to_string(),
        limit: 2,
        libraries: vec!["default/default-library".to_string()],
        degradations: Vec::new(),
        hits: vec![
            McpDocumentHit {
                document_id: readable_document_id,
                library_id: Uuid::nil(),
                workspace_id: Uuid::nil(),
                document_title: "Readable memory".to_string(),
                latest_revision_id: Some(Uuid::now_v7()),
                score: 4.0,
                excerpt: Some("memory excerpt".to_string()),
                excerpt_kind: Some(McpSearchExcerptKind::DocumentContent),
                excerpt_start_offset: Some(12),
                excerpt_end_offset: Some(26),
                suggested_start_offset: None,
                readability_state: McpReadabilityState::Readable,
                readiness_kind: "readable".to_string(),
                graph_coverage_kind: "graph_ready".to_string(),
                status_reason: None,
                chunk_references: Vec::new(),
                technical_fact_references: Vec::new(),
                entity_references: Vec::new(),
                relation_references: Vec::new(),
                evidence_references: Vec::new(),
            },
            McpDocumentHit {
                document_id: unavailable_document_id,
                library_id: Uuid::nil(),
                workspace_id: Uuid::nil(),
                document_title: "Unavailable memory".to_string(),
                latest_revision_id: None,
                score: 1.0,
                excerpt: None,
                excerpt_kind: None,
                excerpt_start_offset: None,
                excerpt_end_offset: None,
                suggested_start_offset: None,
                readability_state: McpReadabilityState::Unavailable,
                readiness_kind: "failed".to_string(),
                graph_coverage_kind: "failed".to_string(),
                status_reason: Some(
                    "document finished without normalized extracted text".to_string(),
                ),
                chunk_references: Vec::new(),
                technical_fact_references: Vec::new(),
                entity_references: Vec::new(),
                relation_references: Vec::new(),
                evidence_references: Vec::new(),
            },
        ],
        exact_chunk_windows: Vec::new(),
    })?;

    let hits = value
        .get("hits")
        .and_then(serde_json::Value::as_array)
        .context("serialized search response is missing the hits array")?;
    assert_eq!(hits[0].get("documentId"), Some(&json!(readable_document_id)));
    assert_eq!(hits[1].get("documentId"), Some(&json!(unavailable_document_id)));
    assert!(hits[1].get("latestRevisionId").is_none());
    assert!(hits[1].get("excerpt").is_none());
    assert!(hits[1].get("excerptStartOffset").is_none());
    assert!(hits[1].get("excerptEndOffset").is_none());
    assert_eq!(hits[1].get("readabilityState"), Some(&json!("unavailable")));
    Ok(())
}

#[tokio::test]
async fn mcp_specific_api_errors_emit_contract_error_kinds() -> anyhow::Result<()> {
    let scenarios = [
        (ApiError::invalid_mcp_tool_call("unsupported MCP tool"), "invalid_mcp_tool_call"),
        (
            ApiError::invalid_continuation_token("invalid continuation token"),
            "invalid_continuation_token",
        ),
        (ApiError::unreadable_document("document is not readable yet"), "unreadable_document"),
        (
            ApiError::idempotency_conflict("payload changed for the same idempotency key"),
            "idempotency_conflict",
        ),
    ];

    for (error, expected_kind) in scenarios {
        let response = error.into_response();
        let body = response
            .into_body()
            .collect()
            .await
            .context("failed to collect MCP error response")?
            .to_bytes();
        let value: serde_json::Value =
            serde_json::from_slice(&body).context("failed to decode MCP error response")?;
        assert_eq!(value.get("code"), Some(&json!(expected_kind)));
    }
    Ok(())
}

struct McpDiscoveryContractFixture {
    state: AppState,
    temp_database: TempPostgresDatabase,
    workspace_id: Uuid,
    workspace_ref: String,
}

impl McpDiscoveryContractFixture {
    async fn create(mut settings: Settings) -> anyhow::Result<Self> {
        settings.credential_master_key =
            Some("KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio=".to_string());
        // This suite used to run straight against the configured database and
        // never migrated it, so it only worked when an earlier suite had
        // already created the schema — an ordering dependency the Makefile
        // never promised.
        let temp_database =
            TempPostgresDatabase::create(&settings.database_url, "mcp_memory_contracts").await?;
        settings.database_url = temp_database.database_url.clone();
        let postgres = PgPoolOptions::new()
            .max_connections(4)
            .connect(&settings.database_url)
            .await
            .context("failed to connect mcp_memory_contracts postgres")?;
        sqlx::migrate!("./migrations")
            .run(&postgres)
            .await
            .context("failed to apply mcp_memory_contracts migrations")?;
        seed_clean_v1_ai_catalog(&postgres)
            .await
            .context("failed to seed mcp_memory_contracts AI catalog")?;
        postgres.close().await;
        let state = AppState::new(settings).await?;
        let suffix = Uuid::now_v7().simple().to_string();
        let workspace = catalog_repository::create_workspace(
            &state.persistence.postgres,
            &format!("mcp-contracts-empty-{suffix}"),
            "MCP Empty Discovery Contract",
            None,
        )
        .await
        .context("failed to create mcp empty discovery workspace")?;
        Ok(Self { state, temp_database, workspace_id: workspace.id, workspace_ref: workspace.slug })
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        self.state.persistence.postgres.close().await;
        self.temp_database.drop().await
    }

    fn app(&self) -> Router {
        Router::new().nest("/v1", router()).with_state(self.state.clone())
    }

    async fn token(&self, scopes: &[&str], label: &str) -> anyhow::Result<String> {
        iam_token_support::mint_api_token(
            &self.state.persistence.postgres,
            Some(self.workspace_id),
            "workspace",
            label,
            scopes,
        )
        .await
        .map(|token| token.plaintext)
        .with_context(|| format!("failed to create mcp contracts token for {label}"))
    }

    async fn admin_session_cookie(&self, label: &str) -> anyhow::Result<String> {
        mcp_tool_call_support::create_admin_session_cookie(
            &self.state,
            label,
            "MCP Contract Administrator",
        )
        .await
    }

    async fn capabilities(&self, token: &str) -> anyhow::Result<serde_json::Value> {
        self.capabilities_at(token, "/v1/mcp/capabilities").await
    }

    async fn diagnostics_capabilities(&self, token: &str) -> anyhow::Result<serde_json::Value> {
        self.capabilities_at(token, "/v1/mcp/diagnostics/capabilities").await
    }

    async fn capabilities_at(&self, token: &str, uri: &str) -> anyhow::Result<serde_json::Value> {
        let response = self
            .app()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .context("failed to build MCP contracts capabilities request")?,
            )
            .await
            .context("mcp contracts capabilities request failed")?;

        if response.status() != StatusCode::OK {
            anyhow::bail!("unexpected status {} for capabilities", response.status());
        }

        let bytes = response
            .into_body()
            .collect()
            .await
            .context("failed to collect capabilities body")?
            .to_bytes();
        serde_json::from_slice(&bytes).context("failed to decode capabilities json")
    }

    async fn tool_call(
        &self,
        token: &str,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        self.tool_call_at(token, "/v1/mcp", tool_name, arguments).await
    }

    async fn diagnostics_tool_call_with_cookie(
        &self,
        cookie: &str,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        mcp_tool_call_support::call_tool_with_cookie(
            self.app(),
            "/v1/mcp/diagnostics",
            cookie,
            "contracts-admin-session",
            tool_name,
            arguments,
        )
        .await
    }

    async fn tool_call_at(
        &self,
        token: &str,
        uri: &str,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        mcp_tool_call_support::call_tool(
            self.app(),
            uri,
            token,
            "contracts-empty-discovery",
            tool_name,
            arguments,
        )
        .await
    }

    async fn rpc_call(
        &self,
        token: &str,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        self.rpc_call_at(token, "/v1/mcp", method, params).await
    }

    async fn diagnostics_rpc_call(
        &self,
        token: &str,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        self.rpc_call_at(token, "/v1/mcp/diagnostics", method, params).await
    }

    async fn diagnostics_rpc_call_with_cookie(
        &self,
        cookie: &str,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        mcp_tool_call_support::call_rpc_with_cookie(
            self.app(),
            "/v1/mcp/diagnostics",
            cookie,
            "contracts-admin-session",
            method,
            params,
        )
        .await
    }

    async fn rpc_call_at(
        &self,
        token: &str,
        uri: &str,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        if method == "initialize" {
            let session = mcp_tool_call_support::initialize_session(
                self.app(),
                uri,
                token,
                "contracts-rpc-call",
            )
            .await?;
            mcp_tool_call_support::terminate_session(self.app(), uri, token, &session.id).await?;
            return Ok(session.payload);
        }
        mcp_tool_call_support::call_rpc(
            self.app(),
            uri,
            token,
            "contracts-rpc-call",
            method,
            params,
        )
        .await
    }

    async fn notification(
        &self,
        token: &str,
        method: &str,
        params: serde_json::Value,
    ) -> anyhow::Result<(StatusCode, Vec<u8>)> {
        let session = mcp_tool_call_support::initialize_session(
            self.app(),
            "/v1/mcp",
            token,
            "contracts-notification-initialize",
        )
        .await?;
        let response = mcp_tool_call_support::post_session_json(
            self.app(),
            "/v1/mcp",
            token,
            &session.id,
            json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params,
            }),
        )
        .await
        .with_context(|| format!("mcp contracts notification {method} failed"))?;

        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .context("failed to collect notification body")?
            .to_bytes()
            .to_vec();
        mcp_tool_call_support::terminate_session(self.app(), "/v1/mcp", token, &session.id).await?;
        Ok((status, bytes))
    }
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn no_access_discovery_returns_explicit_zero_counts_and_empty_arrays() -> anyhow::Result<()> {
    let settings =
        Settings::from_env().context("failed to load settings for mcp discovery contracts test")?;
    let fixture = McpDiscoveryContractFixture::create(settings).await?;

    let result = async {
        let token = fixture.token(&["documents:read"], "empty-discovery").await?;

        let capabilities = fixture.capabilities(&token).await?;
        assert_eq!(capabilities["workspaceScope"], json!(fixture.workspace_id));
        assert_eq!(capabilities["visibleWorkspaceCount"], json!(1));
        assert_eq!(capabilities["visibleLibraryCount"], json!(0));

        let workspaces = fixture.tool_call(&token, "list_workspaces", json!({})).await?;
        let workspace_items = workspaces["result"]["structuredContent"]["workspaces"]
            .as_array()
            .context("workspaces payload must be an array")?;
        assert_eq!(workspace_items.len(), 1);
        assert_eq!(workspace_items[0]["visibleLibraryCount"], json!(0));

        let libraries = fixture.tool_call(&token, "list_libraries", json!({})).await?;
        let library_items = libraries["result"]["structuredContent"]["libraries"]
            .as_array()
            .context("libraries payload must be an array")?;
        assert!(library_items.is_empty());

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn capability_and_tools_list_publish_the_same_contract_hash() -> anyhow::Result<()> {
    let settings =
        Settings::from_env().context("failed to load settings for MCP parity contract test")?;
    let fixture = McpDiscoveryContractFixture::create(settings).await?;

    let result = async {
        let token = fixture.token(&["documents:read"], "tool-contract-parity").await?;
        let capabilities = fixture.capabilities(&token).await?;
        let tools_list = fixture.rpc_call(&token, "tools/list", json!({})).await?;

        assert_eq!(
            capabilities["toolContractVersion"],
            tools_list["result"]["_meta"]["ironrag/toolContractVersion"]
        );
        assert_eq!(
            capabilities["toolContractHash"],
            tools_list["result"]["_meta"]["ironrag/toolContractHash"]
        );
        assert!(
            capabilities["toolContractHash"]
                .as_str()
                .is_some_and(|hash| hash.starts_with("sha256:") && hash.len() == 71)
        );

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn initialized_notifications_are_accepted_without_jsonrpc_error_bodies() -> anyhow::Result<()>
{
    let settings = Settings::from_env()
        .context("failed to load settings for mcp notification contracts test")?;
    let fixture = McpDiscoveryContractFixture::create(settings).await?;

    let result = async {
        let token = fixture.token(&["documents:read"], "notification-accept").await?;
        let (status, body) =
            fixture.notification(&token, "notifications/initialized", json!({})).await?;

        assert_eq!(status, StatusCode::ACCEPTED);
        assert!(body.is_empty(), "notification responses must not include a JSON-RPC body");

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn resource_discovery_methods_return_manifest_and_typescript() -> anyhow::Result<()> {
    let settings =
        Settings::from_env().context("failed to load settings for mcp resource contracts test")?;
    let fixture = McpDiscoveryContractFixture::create(settings).await?;

    let result = async {
        let token = fixture.token(&["documents:read"], "resource-discovery").await?;

        let initialize = fixture.rpc_call(&token, "initialize", json!({})).await?;
        assert_eq!(initialize["result"]["protocolVersion"], json!("2025-11-25"));
        assert_eq!(initialize["result"]["capabilities"]["tools"], json!({ "listChanged": false }));
        assert_eq!(
            initialize["result"]["capabilities"]["resources"],
            json!({ "listChanged": false, "subscribe": false })
        );

        let resources = fixture.rpc_call(&token, "resources/list", json!({})).await?;
        let listed = resources["result"]["resources"]
            .as_array()
            .context("resources/list must return a resources array")?;
        let uris =
            listed.iter().filter_map(|resource| resource["uri"].as_str()).collect::<Vec<_>>();
        assert!(uris.contains(&"ironrag://manifest"));
        assert!(uris.contains(&"ironrag://typescript"));

        let manifest = fixture
            .rpc_call(&token, "resources/read", json!({ "uri": "ironrag://manifest" }))
            .await?;
        let manifest_content = &manifest["result"]["contents"][0];
        assert_eq!(manifest_content["mimeType"], json!("application/json"));
        let manifest_text =
            manifest_content["text"].as_str().context("manifest content must carry text")?;
        let manifest_payload: serde_json::Value =
            serde_json::from_str(manifest_text).context("manifest text must parse as JSON")?;
        assert!(
            manifest_payload["toolContract"]["hash"]
                .as_str()
                .is_some_and(|hash| hash.starts_with("sha256:")),
            "manifest toolContract.hash must be a sha256 digest"
        );

        let typescript = fixture
            .rpc_call(&token, "resources/read", json!({ "uri": "ironrag://typescript" }))
            .await?;
        let typescript_text = typescript["result"]["contents"][0]["text"]
            .as_str()
            .context("typescript content must carry text")?;
        assert!(typescript_text.contains("export interface IronRagManifest"));
        assert!(typescript_text.contains("export type IronRagToolName"));

        let templates = fixture.rpc_call(&token, "resources/templates/list", json!({})).await?;
        assert_eq!(templates["result"]["resourceTemplates"], json!([]));

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn create_tools_allow_omitting_slug_and_advertise_optional_slug_inputs() -> anyhow::Result<()>
{
    let settings = Settings::from_env()
        .context("failed to load settings for mcp create-tool contracts test")?;
    let fixture = McpDiscoveryContractFixture::create(settings).await?;

    let result = async {
        let admin_cookie = fixture.admin_session_cookie("optional-slug").await?;

        let tools = fixture
            .diagnostics_rpc_call_with_cookie(&admin_cookie, "tools/list", json!({}))
            .await?;
        let tool_items =
            tools["result"]["tools"].as_array().context("tools/list must return a tools array")?;

        let workspace_tool = tool_items
            .iter()
            .find(|tool| tool["name"] == json!("create_workspace"))
            .context("create_workspace tool missing from tools/list")?;
        assert_eq!(workspace_tool["inputSchema"]["required"], json!(["workspace"]));

        let library_tool = tool_items
            .iter()
            .find(|tool| tool["name"] == json!("create_library"))
            .context("create_library tool missing from tools/list")?;
        assert_eq!(library_tool["inputSchema"]["required"], json!(["library"]));

        let workspace_ref = format!("agent-workspace-{}", Uuid::now_v7().simple());
        let workspace_response = fixture
            .diagnostics_tool_call_with_cookie(
                &admin_cookie,
                "create_workspace",
                json!({ "workspace": workspace_ref, "title": "Agent Workspace ++" }),
            )
            .await?;
        let created_workspace_id =
            workspace_response["result"]["structuredContent"]["workspace"]["workspaceId"]
                .as_str()
                .context("create_workspace must return workspaceId")?
                .parse::<Uuid>()
                .context("create_workspace returned invalid workspaceId")?;
        assert_eq!(
            workspace_response["result"]["structuredContent"]["workspace"]["ref"],
            json!(workspace_ref)
        );

        let library_response = fixture
            .diagnostics_tool_call_with_cookie(
                &admin_cookie,
                "create_library",
                json!({
                    "library": format!("{}/agent-library", fixture.workspace_ref),
                    "title": "Agent Library ++",
                }),
            )
            .await?;
        assert_eq!(
            library_response["result"]["structuredContent"]["library"]["ref"],
            json!(format!("{}/agent-library", fixture.workspace_ref))
        );
        let ingestion_readiness =
            &library_response["result"]["structuredContent"]["library"]["ingestionReadiness"];
        let ready = ingestion_readiness["ready"].as_bool().context("ready must be a boolean")?;
        let missing_binding_purposes = ingestion_readiness["missingBindingPurposes"]
            .as_array()
            .context("missingBindingPurposes must be an array")?;
        assert_eq!(
            ready,
            missing_binding_purposes.is_empty(),
            "ingestion readiness must be ready exactly when no binding purposes are missing"
        );
        assert!(
            missing_binding_purposes
                .iter()
                .all(|purpose| purpose.as_str().is_some_and(|value| !value.trim().is_empty())),
            "missing binding purpose entries must be non-empty strings"
        );

        sqlx::query("delete from catalog_workspace where id = $1")
            .bind(created_workspace_id)
            .execute(&fixture.state.persistence.postgres)
            .await
            .context("failed to delete created workspace from optional-slug contract test")?;

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn web_ingest_tools_advertise_recursive_defaults_and_page_listing_contracts()
-> anyhow::Result<()> {
    let settings =
        Settings::from_env().context("failed to load settings for mcp web-ingest contract test")?;
    let fixture = McpDiscoveryContractFixture::create(settings).await?;

    let result = async {
        let token = fixture
            .token(&["projects:write", "documents:read", "documents:write"], "web-ingest-contracts")
            .await?;

        let capabilities = fixture.diagnostics_capabilities(&token).await?;
        let tools =
            capabilities["tools"].as_array().context("capabilities tools must be an array")?;
        assert!(tools.iter().any(|tool| tool == "submit_web_run"));
        assert!(tools.iter().any(|tool| tool == "get_web_run"));
        assert!(tools.iter().any(|tool| tool == "list_web_run_pages"));
        assert!(tools.iter().any(|tool| tool == "cancel_web_run"));
        assert!(tools.iter().any(|tool| tool == "get_runtime_execution"));
        assert!(tools.iter().any(|tool| tool == "get_runtime_execution_trace"));

        let tool_list = fixture.diagnostics_rpc_call(&token, "tools/list", json!({})).await?;
        let tool_items = tool_list["result"]["tools"]
            .as_array()
            .context("tools/list must return a tools array")?;

        let submit_tool = tool_items
            .iter()
            .find(|tool| tool["name"] == json!("submit_web_run"))
            .context("submit_web_run tool missing from tools/list")?;
        assert_eq!(submit_tool["inputSchema"]["required"], json!(["library", "seedUrl", "mode"]));
        assert_eq!(
            submit_tool["inputSchema"]["properties"]["mode"]["enum"],
            json!(["single_page", "recursive_crawl"])
        );
        assert_eq!(
            submit_tool["inputSchema"]["properties"]["boundaryPolicy"]["enum"],
            json!(["same_host", "same_host_and_subdomains", "allow_external"])
        );
        assert!(
            submit_tool["inputSchema"]["properties"]["maxDepth"]["description"]
                .as_str()
                .unwrap_or_default()
                .contains("defaults to 3")
        );
        assert!(
            submit_tool["inputSchema"]["properties"]["maxPages"]["description"]
                .as_str()
                .unwrap_or_default()
                .contains("Optional crawl budget")
        );

        let get_tool = tool_items
            .iter()
            .find(|tool| tool["name"] == json!("get_web_run"))
            .context("get_web_run tool missing from tools/list")?;
        assert_eq!(get_tool["inputSchema"]["required"], json!(["runId"]));

        let pages_tool = tool_items
            .iter()
            .find(|tool| tool["name"] == json!("list_web_run_pages"))
            .context("list_web_run_pages tool missing from tools/list")?;
        assert_eq!(pages_tool["inputSchema"]["required"], json!(["runId"]));
        assert!(
            pages_tool["description"]
                .as_str()
                .unwrap_or_default()
                .contains("candidate pages and outcomes")
        );

        let cancel_tool = tool_items
            .iter()
            .find(|tool| tool["name"] == json!("cancel_web_run"))
            .context("cancel_web_run tool missing from tools/list")?;
        assert_eq!(cancel_tool["inputSchema"]["required"], json!(["runId"]));

        let runtime_tool = tool_items
            .iter()
            .find(|tool| tool["name"] == json!("get_runtime_execution"))
            .context("get_runtime_execution tool missing from tools/list")?;
        assert_eq!(runtime_tool["inputSchema"]["required"], json!(["runtimeExecutionId"]));

        let trace_tool = tool_items
            .iter()
            .find(|tool| tool["name"] == json!("get_runtime_execution_trace"))
            .context("get_runtime_execution_trace tool missing from tools/list")?;
        assert_eq!(trace_tool["inputSchema"]["required"], json!(["runtimeExecutionId"]));

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}
