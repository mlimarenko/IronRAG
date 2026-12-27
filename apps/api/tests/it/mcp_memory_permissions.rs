use crate::{iam_token_support, mcp_tool_call_support, temp_postgres_database};

use anyhow::Context;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

use temp_postgres_database::TempPostgresDatabase;

use ironrag_backend::{
    app::{config::Settings, seed_clean_v1_ai_catalog, state::AppState},
    infra::{
        knowledge_rows::KnowledgeContextBundleRow,
        repositories::{
            catalog_repository, content_document_repository, content_revision_repository,
            iam_repository, query_repository, runtime_repository,
        },
    },
    interfaces::http::{auth::hash_token, router},
    services::query::llm_context_debug::{LlmContextSnapshot, upsert_snapshot},
    shared::auth_tokens::mint_plaintext_api_token,
};

struct McpPermissionsFixture {
    state: AppState,
    temp_database: TempPostgresDatabase,
    workspace_id: Uuid,
    foreign_workspace_id: Uuid,
    foreign_library_id: Uuid,
    foreign_library_ref: String,
}

#[derive(Clone, Copy)]
struct CountDocumentInput<'a> {
    external_key: &'a str,
    bytes: &'a [u8],
    source_uri: Option<&'a str>,
    persist: bool,
    file_name: &'a str,
    mime_type: &'a str,
    source_format: &'a str,
    normalized_text: &'a str,
}

impl<'a> CountDocumentInput<'a> {
    fn record_jsonl(
        external_key: &'a str,
        bytes: &'a [u8],
        source_uri: Option<&'a str>,
        persist: bool,
    ) -> Self {
        Self {
            external_key,
            bytes,
            source_uri,
            persist,
            file_name: "input.yaml",
            mime_type: "application/yaml",
            source_format: "record_jsonl",
            normalized_text: "[source_profile source_format=record_jsonl] key: beginning",
        }
    }
}

impl McpPermissionsFixture {
    async fn create(mut settings: Settings) -> anyhow::Result<Self> {
        settings.credential_master_key =
            Some("KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio=".to_string());
        // This suite used to run straight against the configured database and
        // never migrated it, so it only worked when an earlier suite had
        // already created the schema — an ordering dependency the Makefile
        // never promised.
        let temp_database =
            TempPostgresDatabase::create(&settings.database_url, "mcp_memory_permissions").await?;
        settings.database_url = temp_database.database_url.clone();
        let postgres = PgPoolOptions::new()
            .max_connections(4)
            .connect(&settings.database_url)
            .await
            .context("failed to connect mcp_memory_permissions postgres")?;
        sqlx::migrate!("./migrations")
            .run(&postgres)
            .await
            .context("failed to apply mcp_memory_permissions migrations")?;
        seed_clean_v1_ai_catalog(&postgres)
            .await
            .context("failed to seed mcp_memory_permissions AI catalog")?;
        postgres.close().await;
        let state = AppState::new(settings).await?;
        let suffix = Uuid::now_v7().simple().to_string();
        let workspace = catalog_repository::create_workspace(
            &state.persistence.postgres,
            &format!("mcp-permissions-{suffix}"),
            "MCP Permissions Test",
            None,
        )
        .await
        .context("failed to create mcp permissions workspace")?;
        let _library = catalog_repository::create_library(
            &state.persistence.postgres,
            workspace.id,
            &format!("mcp-permissions-library-{suffix}"),
            "MCP Permissions Library",
            Some("mcp permissions test library"),
            None,
        )
        .await
        .context("failed to create mcp permissions library")?;

        let foreign_workspace = catalog_repository::create_workspace(
            &state.persistence.postgres,
            &format!("mcp-permissions-foreign-{suffix}"),
            "MCP Permissions Foreign Test",
            None,
        )
        .await
        .context("failed to create foreign permissions workspace")?;
        let foreign_library = catalog_repository::create_library(
            &state.persistence.postgres,
            foreign_workspace.id,
            &format!("mcp-permissions-foreign-library-{suffix}"),
            "MCP Permissions Foreign Library",
            Some("mcp permissions foreign library"),
            None,
        )
        .await
        .context("failed to create foreign permissions library")?;

        Ok(Self {
            state,
            temp_database,
            workspace_id: workspace.id,
            foreign_workspace_id: foreign_workspace.id,
            foreign_library_id: foreign_library.id,
            foreign_library_ref: format!("{}/{}", foreign_workspace.slug, foreign_library.slug),
        })
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        self.state.persistence.postgres.close().await;
        self.temp_database.drop().await
    }

    fn app(&self) -> Router {
        Router::new().nest("/v1", router()).with_state(self.state.clone())
    }

    async fn create_token(
        &self,
        workspace_id: Option<Uuid>,
        token_kind: &str,
        _scopes: &[&str],
        label: &str,
    ) -> anyhow::Result<String> {
        iam_token_support::mint_api_token(
            &self.state.persistence.postgres,
            workspace_id,
            token_kind,
            label,
            _scopes,
        )
        .await
        .map(|token| token.plaintext)
        .with_context(|| format!("failed to create mcp permissions token for {label}"))
    }

    async fn bearer_token(&self, scopes: &[&str], label: &str) -> anyhow::Result<String> {
        self.create_token(Some(self.workspace_id), "workspace", scopes, label).await
    }

    async fn admin_session_cookie(&self, label: &str) -> anyhow::Result<String> {
        mcp_tool_call_support::create_admin_session_cookie(
            &self.state,
            label,
            "MCP Permissions Administrator",
        )
        .await
    }

    async fn mcp_capabilities(&self, token: &str) -> anyhow::Result<Value> {
        self.mcp_capabilities_at(token, "/v1/mcp/capabilities").await
    }

    async fn mcp_diagnostics_capabilities_with_cookie(
        &self,
        cookie: &str,
    ) -> anyhow::Result<Value> {
        let response = self
            .app()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/mcp/diagnostics/capabilities")
                    .header(header::COOKIE, cookie)
                    .body(Body::empty())
                    .context("failed to build MCP diagnostics capabilities request")?,
            )
            .await
            .context("MCP diagnostics capabilities request failed")?;

        if response.status() != StatusCode::OK {
            anyhow::bail!("unexpected status {} for diagnostics capabilities", response.status());
        }

        let bytes = response
            .into_body()
            .collect()
            .await
            .context("failed to collect diagnostics capabilities body")?
            .to_bytes();
        serde_json::from_slice(&bytes).context("failed to decode diagnostics capabilities json")
    }

    async fn mcp_capabilities_at(&self, token: &str, uri: &str) -> anyhow::Result<Value> {
        let response = self
            .app()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .context("failed to build MCP capabilities request")?,
            )
            .await
            .context("MCP capabilities request failed")?;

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

    async fn mcp_tools_list(&self, token: &str) -> anyhow::Result<Value> {
        self.mcp_tools_list_at(token, "/v1/mcp").await
    }

    async fn mcp_diagnostics_tools_list(&self, token: &str) -> anyhow::Result<Value> {
        self.mcp_tools_list_at(token, "/v1/mcp/diagnostics").await
    }

    async fn mcp_tools_list_with_cookie(&self, cookie: &str, uri: &str) -> anyhow::Result<Value> {
        mcp_tool_call_support::call_rpc_with_cookie(
            self.app(),
            uri,
            cookie,
            "permissions-tools-list-cookie",
            "tools/list",
            json!({}),
        )
        .await
    }

    async fn mcp_tools_list_at(&self, token: &str, uri: &str) -> anyhow::Result<Value> {
        mcp_tool_call_support::call_rpc(
            self.app(),
            uri,
            token,
            "permissions-tools-list",
            "tools/list",
            json!({}),
        )
        .await
    }

    async fn mcp_tool_call(
        &self,
        token: &str,
        tool_name: &str,
        arguments: Value,
    ) -> anyhow::Result<Value> {
        self.mcp_tool_call_at(token, "/v1/mcp", tool_name, arguments).await
    }

    async fn mcp_tool_call_with_cookie(
        &self,
        cookie: &str,
        uri: &str,
        tool_name: &str,
        arguments: Value,
    ) -> anyhow::Result<Value> {
        mcp_tool_call_support::call_tool_with_cookie(
            self.app(),
            uri,
            cookie,
            "permissions-test-cookie",
            tool_name,
            arguments,
        )
        .await
    }

    async fn mcp_tool_call_at(
        &self,
        token: &str,
        uri: &str,
        tool_name: &str,
        arguments: Value,
    ) -> anyhow::Result<Value> {
        mcp_tool_call_support::call_tool(
            self.app(),
            uri,
            token,
            "permissions-test",
            tool_name,
            arguments,
        )
        .await
    }

    async fn create_with_filesystem_storage() -> anyhow::Result<(Self, tempfile::TempDir)> {
        let storage = tempfile::tempdir().context("failed to create word count storage root")?;
        let mut settings =
            Settings::from_env().context("failed to load settings for mcp permissions test")?;
        settings.dependency_object_storage_mode = "disabled".to_owned();
        settings.content_storage_provider = "filesystem".to_owned();
        settings.content_storage_topology = "single_node".to_owned();
        settings.content_storage_key_prefix.clear();
        settings.content_storage_root = storage.path().to_string_lossy().into_owned();
        let fixture = Box::pin(Self::create(settings)).await?;
        Ok((fixture, storage))
    }

    async fn create_count_document(
        &self,
        input: CountDocumentInput<'_>,
    ) -> anyhow::Result<(Uuid, Uuid, String)> {
        use ironrag_backend::services::content::storage::ContentStorageService;
        use sha2::{Digest, Sha256};
        let CountDocumentInput {
            external_key,
            bytes,
            source_uri,
            persist,
            file_name,
            mime_type,
            source_format,
            normalized_text,
        } = input;

        let pool = &self.state.persistence.postgres;
        let document = content_document_repository::create_document(
            pool,
            &content_document_repository::NewContentDocument {
                workspace_id: self.foreign_workspace_id,
                library_id: self.foreign_library_id,
                external_key,
                document_state: "active",
                created_by_principal_id: None,
                parent_external_key: None,
                parent_document_id: None,
                document_role: "primary",
            },
        )
        .await?;
        let checksum = format!("sha256:{}", hex::encode(Sha256::digest(bytes)));
        let key = if persist {
            self.state
                .content_storage
                .persist_revision_source(
                    self.foreign_workspace_id,
                    self.foreign_library_id,
                    file_name,
                    &checksum,
                    bytes,
                )
                .await?
        } else {
            ContentStorageService::build_revision_storage_key(
                self.foreign_workspace_id,
                self.foreign_library_id,
                file_name,
                &checksum,
            )
        };
        let revision = crate::content_repository::create_imported_fixture_revision(
            pool,
            &content_revision_repository::NewContentRevision {
                admission_identity: None,
                document_id: document.id,
                workspace_id: self.foreign_workspace_id,
                library_id: self.foreign_library_id,
                revision_number: 1,
                parent_revision_id: None,
                content_source_kind: "upload",
                checksum: &checksum,
                mime_type,
                byte_size: bytes.len() as i64,
                title: Some(file_name),
                language_code: None,
                source_uri,
                document_hint: None,
                storage_key: Some(&key),
                created_by_principal_id: None,
            },
            file_name,
        )
        .await?;
        crate::content_lifecycle_support::seed_readable_revision_projection(
            pool,
            document.id,
            revision.id,
            file_name,
        )
        .await?;
        sqlx::query("update knowledge_revision set normalized_text = $2 where revision_id = $1")
            .bind(revision.id)
            .bind(normalized_text)
            .execute(pool)
            .await?;
        sqlx::query("insert into knowledge_structured_revision (revision_id, workspace_id, library_id, document_id, preparation_state, normalization_profile, source_format, block_count, chunk_count, typed_fact_count, outline_json, prepared_at, updated_at) values ($1,$2,$3,$4,'ready','historical',$5,0,0,0,'{}',now(),now())")
            .bind(revision.id)
            .bind(self.foreign_workspace_id)
            .bind(self.foreign_library_id)
            .bind(document.id)
            .bind(source_format)
            .execute(pool)
            .await?;
        Ok((document.id, revision.id, key))
    }

    async fn create_extracted_pdf_count_document(
        &self,
        external_key: &str,
        normalized_text: &str,
    ) -> anyhow::Result<Uuid> {
        let file_name = format!("{external_key}.pdf");
        let source = format!("%PDF-1.7\n{external_key}\n");
        let (document_id, _, _) = self
            .create_count_document(CountDocumentInput {
                external_key,
                bytes: source.as_bytes(),
                source_uri: None,
                persist: true,
                file_name: &file_name,
                mime_type: "application/pdf",
                source_format: "pdf",
                normalized_text,
            })
            .await?;
        Ok(document_id)
    }

    async fn assert_incomplete_word_count(&self, token: &str) -> anyhow::Result<()> {
        let response = self
            .mcp_tool_call(
                token,
                "count_word_occurrences",
                json!({"library": self.foreign_library_ref, "word": "tailword"}),
            )
            .await?;
        let body = &response["result"]["structuredContent"];
        assert_eq!(body["complete"], json!(false));
        assert_eq!(body["incompleteDocuments"], json!(1));
        assert!(body["total"].is_null());
        assert!(body["matchingDocuments"].is_null());
        assert!(body["witness"].is_null());
        Ok(())
    }

    async fn create_foreign_document(&self, external_key: &str) -> anyhow::Result<Uuid> {
        let document = content_document_repository::create_document(
            &self.state.persistence.postgres,
            &content_document_repository::NewContentDocument {
                workspace_id: self.foreign_workspace_id,
                library_id: self.foreign_library_id,
                external_key,
                document_state: "active",
                created_by_principal_id: None,
                parent_external_key: None,
                parent_document_id: None,
                document_role: "primary",
            },
        )
        .await
        .with_context(|| format!("failed to create foreign document {external_key}"))?;
        let revision = crate::content_repository::create_imported_fixture_revision(
            &self.state.persistence.postgres,
            &content_revision_repository::NewContentRevision {
                admission_identity: None,
                document_id: document.id,
                workspace_id: self.foreign_workspace_id,
                library_id: self.foreign_library_id,
                revision_number: 1,
                parent_revision_id: None,
                content_source_kind: "upload",
                checksum: &format!("sha256:{}", "8".repeat(64)),
                mime_type: "text/plain",
                byte_size: 64,
                title: Some(external_key),
                language_code: None,
                source_uri: Some(&format!("{external_key}.txt")),
                document_hint: None,
                storage_key: None,
                created_by_principal_id: None,
            },
            &format!("{external_key}.txt"),
        )
        .await
        .with_context(|| format!("failed to create foreign revision for {external_key}"))?;
        crate::content_lifecycle_support::seed_readable_revision_projection(
            &self.state.persistence.postgres,
            document.id,
            revision.id,
            &format!("{external_key}.txt"),
        )
        .await
        .context("failed to upsert foreign document head")?;
        Ok(document.id)
    }

    async fn get_with_token(
        &self,
        token: &str,
        uri: String,
        expected: StatusCode,
    ) -> anyhow::Result<Value> {
        let response = self
            .app()
            .oneshot(
                Request::builder()
                    .uri(uri.as_str())
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())?,
            )
            .await
            .with_context(|| format!("GET {uri} failed"))?;
        assert_eq!(response.status(), expected, "GET {uri}");
        if expected != StatusCode::OK {
            return Ok(Value::Null);
        }
        let bytes = response.into_body().collect().await?.to_bytes();
        serde_json::from_slice(&bytes).with_context(|| format!("decode GET {uri}"))
    }

    async fn create_conversation(
        &self,
        request_surface: &str,
        title: &str,
    ) -> anyhow::Result<Uuid> {
        query_repository::create_conversation(
            &self.state.persistence.postgres,
            &query_repository::NewQueryConversation {
                workspace_id: self.foreign_workspace_id,
                library_id: self.foreign_library_id,
                created_by_principal_id: None,
                title: Some(title),
                conversation_state: "active",
                request_surface,
            },
            100,
        )
        .await
        .map(|conversation| conversation.id)
        .with_context(|| format!("failed to create {request_surface} conversation {title}"))
    }

    async fn seed_portal_execution(
        &self,
        conversation_id: Uuid,
        question: &str,
        answer: &str,
        parent_runtime_execution_id: Option<Uuid>,
    ) -> anyhow::Result<SeededPortalExecution> {
        let pool = &self.state.persistence.postgres;
        let request_turn = query_repository::create_turn(
            pool,
            &query_repository::NewQueryTurn {
                conversation_id,
                turn_kind: "user",
                author_principal_id: None,
                content_text: question,
                execution_id: None,
            },
        )
        .await?;
        let execution_id = Uuid::now_v7();
        let runtime_execution_id = Uuid::now_v7();
        let bundle_id = Uuid::now_v7();
        runtime_repository::create_runtime_execution(
            pool,
            &runtime_repository::NewRuntimeExecution {
                id: runtime_execution_id,
                owner_kind: "query_execution",
                owner_id: execution_id,
                task_kind: "query_answer",
                surface_kind: "ui",
                contract_name: "query_answer",
                contract_version: "1",
                lifecycle_state: "completed",
                active_stage: None,
                turn_budget: 4,
                turn_count: 2,
                parallel_action_limit: 1,
                failure_code: None,
                failure_summary_redacted: None,
                parent_execution_id: parent_runtime_execution_id,
            },
        )
        .await?;
        query_repository::create_execution(
            pool,
            &query_repository::NewQueryExecution {
                execution_id,
                context_bundle_id: bundle_id,
                workspace_id: self.foreign_workspace_id,
                library_id: self.foreign_library_id,
                conversation_id,
                request_turn_id: Some(request_turn.id),
                response_turn_id: None,
                binding_id: None,
                runtime_execution_id,
                query_text: question,
                failure_code: None,
            },
        )
        .await?;
        let response_turn = query_repository::create_turn(
            pool,
            &query_repository::NewQueryTurn {
                conversation_id,
                turn_kind: "assistant",
                author_principal_id: None,
                content_text: answer,
                execution_id: Some(execution_id),
            },
        )
        .await?;
        query_repository::update_execution(
            pool,
            execution_id,
            &query_repository::UpdateQueryExecution {
                request_turn_id: Some(request_turn.id),
                response_turn_id: Some(response_turn.id),
            },
        )
        .await?
        .context("missing seeded execution")?;
        // Debug reads first validate the execution's persisted provenance.
        let now = ironrag_contracts::Timestamp::now();
        self.state
            .context_store
            .upsert_bundle(&KnowledgeContextBundleRow {
                bundle_id,
                workspace_id: self.foreign_workspace_id,
                library_id: self.foreign_library_id,
                query_execution_id: Some(execution_id),
                bundle_state: "ready".into(),
                bundle_strategy: "grounded_answer".into(),
                requested_mode: "grounded_answer".into(),
                resolved_mode: "grounded_answer".into(),
                selected_fact_ids: Vec::new(),
                verification_state: "not_run".into(),
                verification_warnings: json!([]),
                freshness_snapshot: json!({}),
                candidate_summary: json!({}),
                assembly_diagnostics: json!({}),
                created_at: now,
                updated_at: now,
            })
            .await?;
        upsert_snapshot(
            pool,
            &LlmContextSnapshot {
                execution_id,
                library_id: self.foreign_library_id,
                question: question.to_owned(),
                iterations: Vec::new(),
                total_iterations: 0,
                final_answer: Some(answer.to_owned()),
                captured_at: ironrag_contracts::Timestamp::now(),
                query_ir: None,
                agent_loop: None,
                spans: Vec::new(),
            },
        )
        .await?;
        Ok(SeededPortalExecution {
            request_turn_id: request_turn.id,
            response_turn_id: response_turn.id,
            execution_id,
            runtime_execution_id,
        })
    }
}

struct SeededPortalExecution {
    request_turn_id: Uuid,
    response_turn_id: Uuid,
    execution_id: Uuid,
    runtime_execution_id: Uuid,
}

/// One document grant in the production scope format: tag byte and UUID.
fn document_count_scope_digest(document_id: Uuid) -> String {
    use sha2::{Digest as _, Sha256};
    let mut hash = Sha256::new();
    hash.update([1]);
    hash.update(document_id.as_bytes());
    hex::encode(hash.finalize())
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn workspace_scoped_tokens_only_see_their_workspace_in_capabilities_and_discovery()
-> anyhow::Result<()> {
    let settings =
        Settings::from_env().context("failed to load settings for mcp permissions test")?;
    let fixture = Box::pin(McpPermissionsFixture::create(settings)).await?;

    let result = async {
        let token = fixture.bearer_token(&["documents:read"], "workspace-discovery").await?;

        let capabilities = fixture.mcp_capabilities(&token).await?;
        assert_eq!(capabilities["workspaceScope"], json!(fixture.workspace_id));
        assert_eq!(capabilities["visibleWorkspaceCount"], json!(1));
        assert_eq!(capabilities["visibleLibraryCount"], json!(1));

        let workspaces = fixture.mcp_tool_call(&token, "list_workspaces", json!({})).await?;
        let workspace_items = workspaces["result"]["structuredContent"]["workspaces"]
            .as_array()
            .context("workspaces payload must be an array")?;
        assert_eq!(workspace_items.len(), 1);
        assert_eq!(workspace_items[0]["workspaceId"], json!(fixture.workspace_id));
        assert_ne!(workspace_items[0]["workspaceId"], json!(fixture.foreign_workspace_id));

        let libraries = fixture.mcp_tool_call(&token, "list_libraries", json!({})).await?;
        let library_items = libraries["result"]["structuredContent"]["libraries"]
            .as_array()
            .context("libraries payload must be an array")?;
        assert_eq!(library_items.len(), 1);
        assert_eq!(library_items[0]["workspaceId"], json!(fixture.workspace_id));
        assert_ne!(library_items[0]["libraryId"], json!(fixture.foreign_library_id));

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn read_only_tokens_do_not_receive_writable_tool_descriptors() -> anyhow::Result<()> {
    let settings =
        Settings::from_env().context("failed to load settings for mcp permissions test")?;
    let fixture = Box::pin(McpPermissionsFixture::create(settings)).await?;

    let result = async {
        let token = fixture.bearer_token(&["documents:read"], "readonly-tools").await?;
        let tools = fixture.mcp_tools_list(&token).await?;
        let tool_names = tools["result"]["tools"]
            .as_array()
            .context("tools/list result must be an array")?
            .iter()
            .filter_map(|item| item["name"].as_str())
            .collect::<Vec<_>>();

        assert!(tool_names.contains(&"list_workspaces"));
        assert!(tool_names.contains(&"list_libraries"));
        assert!(tool_names.contains(&"search_documents"));
        assert!(tool_names.contains(&"read_document"));
        assert!(tool_names.contains(&"get_runtime_execution"));
        assert!(tool_names.contains(&"get_runtime_execution_trace"));
        assert!(!tool_names.contains(&"create_workspace"));
        assert!(!tool_names.contains(&"create_library"));
        assert!(!tool_names.contains(&"create_documents"));
        assert!(!tool_names.contains(&"create_document_revision"));
        assert!(!tool_names.contains(&"delete_document"));
        assert!(!tool_names.contains(&"get_operation"));

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn system_admin_sessions_can_discover_all_visible_workspaces_and_libraries()
-> anyhow::Result<()> {
    let settings =
        Settings::from_env().context("failed to load settings for mcp permissions test")?;
    let fixture = Box::pin(McpPermissionsFixture::create(settings)).await?;

    let result = async {
        let admin_cookie = fixture.admin_session_cookie("system-admin-discovery").await?;

        let capabilities = fixture.mcp_diagnostics_capabilities_with_cookie(&admin_cookie).await?;
        assert!(capabilities["workspaceScope"].is_null());
        assert!(
            capabilities["visibleWorkspaceCount"].as_u64().unwrap_or_default() >= 2,
            "system-admin capabilities must include both fixture workspaces"
        );
        assert!(
            capabilities["visibleLibraryCount"].as_u64().unwrap_or_default() >= 2,
            "system-admin capabilities must include both fixture libraries"
        );

        let tools =
            fixture.mcp_tools_list_with_cookie(&admin_cookie, "/v1/mcp/diagnostics").await?;
        let tool_names = tools["result"]["tools"]
            .as_array()
            .context("tools/list result must be an array")?
            .iter()
            .filter_map(|item| item["name"].as_str())
            .collect::<Vec<_>>();
        assert!(tool_names.contains(&"create_workspace"));
        assert!(tool_names.contains(&"create_library"));

        let public_tools = fixture.mcp_tools_list_with_cookie(&admin_cookie, "/v1/mcp").await?;
        let public_tool_names = public_tools["result"]["tools"]
            .as_array()
            .context("public tools/list result must be an array")?
            .iter()
            .filter_map(|item| item["name"].as_str())
            .collect::<Vec<_>>();
        assert!(!public_tool_names.contains(&"create_workspace"));
        assert!(!public_tool_names.contains(&"create_library"));

        let public_create = fixture
            .mcp_tool_call_with_cookie(
                &admin_cookie,
                "/v1/mcp",
                "create_workspace",
                json!({ "workspace": format!("public-admin-{}", Uuid::now_v7().simple()) }),
            )
            .await?;
        assert_eq!(public_create["result"]["isError"], json!(true));
        assert_eq!(
            public_create["result"]["structuredContent"]["errorKind"],
            json!("invalid_mcp_tool_call")
        );

        let workspaces = fixture
            .mcp_tool_call_with_cookie(
                &admin_cookie,
                "/v1/mcp/diagnostics",
                "list_workspaces",
                json!({}),
            )
            .await?;
        let workspace_items = workspaces["result"]["structuredContent"]["workspaces"]
            .as_array()
            .context("workspaces payload must be an array")?;
        assert!(
            workspace_items.iter().any(|item| item["workspaceId"] == json!(fixture.workspace_id))
        );
        assert!(
            workspace_items
                .iter()
                .any(|item| item["workspaceId"] == json!(fixture.foreign_workspace_id))
        );

        let libraries = fixture
            .mcp_tool_call_with_cookie(
                &admin_cookie,
                "/v1/mcp/diagnostics",
                "list_libraries",
                json!({}),
            )
            .await?;
        let library_items = libraries["result"]["structuredContent"]["libraries"]
            .as_array()
            .context("libraries payload must be an array")?;
        assert!(
            library_items.iter().any(|item| item["workspaceId"] == json!(fixture.workspace_id))
        );
        assert!(
            library_items
                .iter()
                .any(|item| item["workspaceId"] == json!(fixture.foreign_workspace_id))
        );

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn foreign_scope_rejections_do_not_leak_library_or_document_metadata() -> anyhow::Result<()> {
    let settings =
        Settings::from_env().context("failed to load settings for mcp permissions test")?;
    let fixture = Box::pin(McpPermissionsFixture::create(settings)).await?;

    let result = async {
        let token = fixture.bearer_token(&["documents:read"], "permissions-read").await?;
        let foreign_document_id = fixture.create_foreign_document("foreign-secret-memory").await?;

        let search = fixture
            .mcp_tool_call(
                &token,
                "search_documents",
                json!({
                    "query": "secret",
                    "libraries": [fixture.foreign_library_ref.clone()]
                }),
            )
            .await?;
        let search_body =
            serde_json::to_string(&search).context("failed to stringify search body")?;
        assert_eq!(search["result"]["isError"], json!(true));
        assert_eq!(search["result"]["structuredContent"]["errorKind"], json!("unauthorized"));
        assert!(!search_body.contains(&fixture.foreign_workspace_id.to_string()));
        assert!(!search_body.contains(&fixture.foreign_library_id.to_string()));

        let read = fixture
            .mcp_tool_call(
                &token,
                "read_document",
                json!({ "documentId": foreign_document_id, "mode": "full" }),
            )
            .await?;
        let read_body = serde_json::to_string(&read).context("failed to stringify read body")?;
        let missing = fixture
            .mcp_tool_call(
                &token,
                "read_document",
                json!({ "documentId": Uuid::now_v7(), "mode": "full" }),
            )
            .await?;
        assert_eq!(read["result"]["isError"], json!(true));
        assert_eq!(read["result"]["structuredContent"]["errorKind"], json!("not_found"));
        assert_eq!(read["result"]["isError"], missing["result"]["isError"]);
        assert_eq!(read["result"]["structuredContent"], missing["result"]["structuredContent"]);
        assert!(!read_body.contains(&foreign_document_id.to_string()));
        assert!(!read_body.contains(&fixture.foreign_workspace_id.to_string()));
        assert!(!read_body.contains(&fixture.foreign_library_id.to_string()));
        assert!(!read_body.contains("foreign-secret-memory"));

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn word_count_uses_verified_structured_original() -> anyhow::Result<()> {
    let (fixture, _storage) =
        Box::pin(McpPermissionsFixture::create_with_filesystem_storage()).await?;
    let result = async {
        let pool = &fixture.state.persistence.postgres;
        let ordinary = fixture
            .create_extracted_pdf_count_document("ordinary-count", "tailword")
            .await?;
        let bytes = b"key: beginning\nother: tailword\n";
        let (document, revision, _) = fixture
            .create_count_document(CountDocumentInput::record_jsonl(
                "structured-count",
                bytes,
                None,
                true,
            ))
            .await?;
        let broad = fixture.create_token(Some(fixture.foreign_workspace_id), "workspace", &["documents:read"], "structured-count-broad").await?;
        let count = |word| json!({"library": fixture.foreign_library_ref, "word": word});
        let response = fixture.mcp_tool_call(&broad, "count_word_occurrences", count("tailword")).await?;
        let body = &response["result"]["structuredContent"];
        assert_eq!(body["complete"], json!(true));
        assert_eq!(body["total"], json!(2));
        assert_eq!(body["matchingDocuments"], json!(2));
        assert!(body["witness"]["snapshotDigest"].is_string());
        let response = fixture.mcp_tool_call(&broad, "count_word_occurrences", count("source_profile")).await?;
        assert_eq!(response["result"]["structuredContent"]["total"], json!(0));

        sqlx::query("update knowledge_structured_revision set source_format = 'text' where revision_id = $1")
            .bind(revision).execute(pool).await?;
        fixture.assert_incomplete_word_count(&broad).await?;
        sqlx::query("delete from knowledge_structured_revision where revision_id = $1")
            .bind(revision).execute(pool).await?;
        fixture.assert_incomplete_word_count(&broad).await?;
        sqlx::query("update knowledge_revision set normalized_text = 'truncated projection' where revision_id = $1")
            .bind(revision).execute(pool).await?;
        fixture.assert_incomplete_word_count(&broad).await?;
        sqlx::query("update content_document set document_state = 'deleted', deleted_at = now() where id = $1")
            .bind(document).execute(pool).await?;

        for (name, source, uri, persist) in [
            ("derived-count", bytes.as_slice(), Some("derived-record-stream://revision"), true),
            ("missing-count", b"key: missing\n".as_slice(), None, false),
            ("non-utf8-count", b"key: \xff\n".as_slice(), None, true),
        ] {
            let (id, _, _) = fixture
                .create_count_document(CountDocumentInput::record_jsonl(name, source, uri, persist))
                .await?;
            fixture.assert_incomplete_word_count(&broad).await?;
            sqlx::query("update content_document set document_state = 'deleted', deleted_at = now() where id = $1")
                .bind(id).execute(pool).await?;
        }

        let markdown = CountDocumentInput {
            external_key: "markdown-count",
            bytes: b"A group of\nsmall units",
            source_uri: None,
            persist: true,
            file_name: "markdown.md",
            mime_type: "text/markdown",
            source_format: "text_like",
            normalized_text: "A group ofsmall units",
        };
        let (markdown_document, markdown_revision, _) = fixture
            .create_count_document(markdown)
            .await?;
        for (word, total, matching) in [("of", 1, 1), ("small", 1, 1), ("ofsmall", 0, 0)] {
            let response =
                fixture.mcp_tool_call(&broad, "count_word_occurrences", count(word)).await?;
            let body = &response["result"]["structuredContent"];
            assert_eq!(body["complete"], json!(true), "word {word}");
            assert_eq!(body["total"], json!(total), "word {word}");
            assert_eq!(body["matchingDocuments"], json!(matching), "word {word}");
            assert!(body["witness"]["snapshotDigest"].is_string(), "word {word}");
        }
        sqlx::query("update knowledge_structured_revision set source_format = 'html_main_content' where revision_id = $1")
            .bind(markdown_revision).execute(pool).await?;
        fixture.assert_incomplete_word_count(&broad).await?;
        sqlx::query("delete from knowledge_structured_revision where revision_id = $1")
            .bind(markdown_revision).execute(pool).await?;
        fixture.assert_incomplete_word_count(&broad).await?;
        sqlx::query("update content_document set document_state = 'deleted', deleted_at = now() where id = $1")
            .bind(markdown_document).execute(pool).await?;
        for (name, persist, corrupt) in [
            ("markdown-missing-count", false, false),
            ("markdown-corrupt-count", true, true),
        ] {
            let file_name = format!("{name}.md");
            let (id, _, key) = fixture
                .create_count_document(CountDocumentInput {
                    external_key: name,
                    bytes: if persist { markdown.bytes } else { b"Unavailable original" },
                    persist,
                    file_name: &file_name,
                    ..markdown
                })
                .await?;
            if corrupt {
                fixture
                    .state
                    .content_storage
                    .write_revision_source_raw(&key, b"A group of\nsmall unitz")
                    .await?;
            }
            fixture.assert_incomplete_word_count(&broad).await?;
            sqlx::query("update content_document set document_state = 'deleted', deleted_at = now() where id = $1")
                .bind(id).execute(pool).await?;
        }

        let (other, _, key) = fixture
            .create_count_document(CountDocumentInput::record_jsonl(
                "corrupt-count",
                bytes,
                None,
                true,
            ))
            .await?;
        fixture.state.content_storage.write_revision_source_raw(&key, b"key: alteredxx\nother: tailword\n").await?;
        fixture.assert_incomplete_word_count(&broad).await?;

        let token = iam_repository::create_api_token(pool, Some(fixture.foreign_workspace_id), "word-count-grant", "test-token", None, None).await?;
        let plaintext = mint_plaintext_api_token();
        iam_repository::create_api_token_secret(pool, token.principal_id, &hash_token(&plaintext)).await?;
        iam_repository::create_grant(pool, &iam_repository::NewGrant {
            principal_id: token.principal_id, resource_kind: "document", resource_id: ordinary,
            permission_kind: "document_read", granted_by_principal_id: None, expires_at: None,
        }).await?;
        let response = fixture.mcp_tool_call(&plaintext, "count_word_occurrences", count("tailword")).await?;
        let body = &response["result"]["structuredContent"];
        assert_eq!(body["complete"], json!(true));
        assert_eq!(body["total"], json!(1));
        let text = response["result"]["content"][0]["text"].as_str().context("missing text")?;
        assert!(text.contains("`tailword`: 1 occurrence in 1 matching document."));
        assert!(!serde_json::to_string(body)?.contains(&other.to_string()));
        Ok::<_, anyhow::Error>(())
    }.await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn word_count_respects_document_grants_and_reports_incomplete() -> anyhow::Result<()> {
    let (fixture, _storage) =
        Box::pin(McpPermissionsFixture::create_with_filesystem_storage()).await?;
    let result = async {
        let visible = fixture
            .create_extracted_pdf_count_document(
                "count-visible",
                "Событие событие СОБЫТИЕ события",
            )
            .await?;
        let hidden = fixture
            .create_extracted_pdf_count_document(
                "count-hidden",
                "событие событие событие событие",
            )
            .await?;
        let pool = &fixture.state.persistence.postgres;
        let plaintext = mint_plaintext_api_token();
        let token = iam_repository::create_api_token(
            pool,
            Some(fixture.foreign_workspace_id),
            "word-count",
            "test-token",
            None,
            None,
        )
        .await?;
        iam_repository::create_api_token_secret(pool, token.principal_id, &hash_token(&plaintext))
            .await?;
        let document_read = |resource_id| iam_repository::NewGrant {
            principal_id: token.principal_id,
            resource_kind: "document",
            resource_id,
            permission_kind: "document_read",
            granted_by_principal_id: None,
            expires_at: None,
        };
        let grant = iam_repository::create_grant(pool, &document_read(visible)).await?;
        let broad = fixture
            .create_token(
                Some(fixture.foreign_workspace_id),
                "workspace",
                &["documents:read"],
                "word-count-broad",
            )
            .await?;
        let denied = fixture.bearer_token(&["documents:read"], "word-count-denied").await?;
        let args = json!({"library": fixture.foreign_library_ref, "word": "событие"});
        for (token, expected) in [(&plaintext, 3), (&broad, 7)] {
            let response =
                fixture.mcp_tool_call(token, "count_word_occurrences", args.clone()).await?;
            let body = &response["result"]["structuredContent"];
            assert_eq!(body["total"], json!(expected));
            assert_eq!(body["matchingDocuments"], json!(if expected == 3 { 1 } else { 2 }));
            assert_eq!(body["complete"], json!(true));
            assert_eq!(body["word"], json!("событие"));
            assert!(body["witness"]["snapshotDigest"].is_string());
            assert!(body["witness"]["scopeDigest"].is_string());
            let text = response["result"]["content"][0]["text"].as_str().context("missing text")?;
            let documents = if expected == 3 { "1 matching document" } else { "2 matching documents" };
            assert!(text.contains(&format!("`событие`: {expected} occurrences in {documents}.")));
            let (_, text_payload) = text.split_once('\n').context("missing text count evidence")?;
            assert_eq!(serde_json::from_str::<Value>(text_payload)?, *body);
            assert!(body["evidence"][0]["revisionId"].is_string());
            if expected == 3 {
                assert!(!serde_json::to_string(body)?.contains(&hidden.to_string()));
            }
        }
        let zero_args = json!({"library": fixture.foreign_library_ref, "word": "unmatchedword"});
        let zero_before = fixture.mcp_tool_call(&broad, "count_word_occurrences", zero_args.clone()).await?;
        let extra = iam_repository::create_grant(pool, &document_read(hidden)).await?;
        let mut page = args.clone();
        page["limit"] = json!(1);
        let first = fixture.mcp_tool_call(&plaintext, "count_word_occurrences", page.clone()).await?;
        let body = &first["result"]["structuredContent"];
        assert_eq!(body["matchingDocuments"], 2);
        assert!(body["continuationToken"].is_string());
        page["continuationToken"] = body["continuationToken"].clone();
        iam_repository::delete_grant(pool, extra.id).await?.context("missing extra grant")?;
        let changed = fixture.mcp_tool_call(&plaintext, "count_word_occurrences", page).await?;
        let changed = &changed["result"]["structuredContent"];
        assert_eq!(changed["errorKind"], "invalid_continuation_token");
        assert!(changed["total"].is_null() && changed["evidence"].is_null());
        sqlx::query("update knowledge_revision set normalized_text = normalized_text || ' changed' where document_id = $1")
            .bind(hidden).execute(pool).await?;
        let zero_after = fixture.mcp_tool_call(&broad, "count_word_occurrences", zero_args).await?;
        let before = &zero_before["result"]["structuredContent"];
        let after = &zero_after["result"]["structuredContent"];
        assert_eq!(before["total"], json!(0));
        assert_eq!(after["total"], json!(0));
        assert_eq!(before["matchingDocuments"], json!(0));
        assert_eq!(after["matchingDocuments"], json!(0));
        assert_eq!(after["evidenceOffset"], 0);
        assert_eq!(after["evidenceTruncated"], false);
        assert!(after.get("continuationToken").is_none());
        assert_ne!(before["witness"]["snapshotDigest"], after["witness"]["snapshotDigest"]);
        let denied_response =
            fixture.mcp_tool_call(&denied, "count_word_occurrences", args.clone()).await?;
        assert_eq!(denied_response["result"]["isError"], json!(true));
        iam_repository::delete_grant(pool, grant.id).await?.context("missing fixture grant")?;
        let revoked =
            fixture.mcp_tool_call(&plaintext, "count_word_occurrences", args.clone()).await?;
        assert_eq!(revoked["result"]["isError"], json!(true));
        assert!(revoked["result"]["structuredContent"]["total"].is_null());
        assert!(revoked["result"]["structuredContent"]["matchingDocuments"].is_null());
        let invalid = fixture
            .mcp_tool_call(
                &broad,
                "count_word_occurrences",
                json!({
                    "library": fixture.foreign_library_ref, "word": "two words"
                }),
            )
            .await?;
        assert_eq!(
            invalid["result"]["structuredContent"]["errorKind"],
            json!("invalid_mcp_tool_call")
        );
        sqlx::query(
            "update content_document_head set readable_revision_id = null where document_id = $1",
        )
        .bind(hidden)
        .execute(pool)
        .await?;
        let incomplete = fixture.mcp_tool_call(&broad, "count_word_occurrences", args).await?;
        let body = &incomplete["result"]["structuredContent"];
        assert_eq!(body["total"], Value::Null);
        assert_eq!(body["matchingDocuments"], Value::Null);
        assert_eq!(body["complete"], json!(false));
        assert_eq!(body["incompleteDocuments"], json!(1));
        assert!(body["witness"].is_null());
        assert!(body.get("continuationToken").is_none());
        let text = incomplete["result"]["content"][0]["text"].as_str().context("missing text")?;
        assert!(text.contains("Exact count unavailable"));
        Ok::<_, anyhow::Error>(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn word_count_pages_continuation_and_rejects_stale_tokens() -> anyhow::Result<()> {
    let (fixture, _storage) =
        Box::pin(McpPermissionsFixture::create_with_filesystem_storage()).await?;
    let result = async {
        let mut expected_documents = Vec::new();
        for index in 0..101 {
            let document_id = fixture
                .create_extracted_pdf_count_document(
                    &format!("word-count-page-{index}"),
                    "firstword secondword",
                )
                .await?;
            expected_documents.push(document_id);
        }
        expected_documents.sort_unstable();
        let token = fixture
            .create_token(
                Some(fixture.foreign_workspace_id),
                "workspace",
                &["documents:read"],
                "word-count-pages",
            )
            .await?;
        let mut args = json!({"library": fixture.foreign_library_ref, "word": "firstword"});
        let mut limited = args.clone();
        limited["limit"] = json!(2);
        let sample = fixture.mcp_tool_call(&token, "count_word_occurrences", limited).await?;
        let sample = &sample["result"]["structuredContent"];
        assert_eq!(sample["matchingDocuments"], json!(101));
        assert_eq!(sample["evidence"].as_array().context("limited page")?.len(), 2);
        assert!(sample["continuationToken"].is_string());
        let first = fixture.mcp_tool_call(&token, "count_word_occurrences", args.clone()).await?;
        let first_body = &first["result"]["structuredContent"];
        assert!(first_body["continuationToken"].is_string());
        assert!(first_body["witness"]["snapshotDigest"].is_string());
        args["continuationToken"] = first_body["continuationToken"].clone();
        let second = fixture.mcp_tool_call(&token, "count_word_occurrences", args.clone()).await?;
        let second_body = &second["result"]["structuredContent"];
        assert!(second_body.get("continuationToken").is_none());
        assert_eq!(second_body["witness"], first_body["witness"]);
        for (body, range) in [(first_body, 0..100), (second_body, 100..101)] {
            assert_eq!(body["total"], json!(101));
            assert_eq!(body["matchingDocuments"], json!(101));
            assert_eq!(body["evidenceOffset"], json!(range.start));
            assert_eq!(body["evidenceTruncated"], json!(true));
            let rows = body["evidence"].as_array().context("count evidence")?;
            assert_eq!(rows.len(), range.len());
            for (item, expected) in rows.iter().zip(&expected_documents[range]) {
                assert_eq!(item["documentId"], json!(expected));
                assert_eq!(item["count"], json!(1));
            }
        }
        let assert_stale = |response: Value| {
            assert_eq!(response["result"]["isError"], json!(true));
            let body = &response["result"]["structuredContent"];
            assert_eq!(body["errorKind"], "invalid_continuation_token");
            assert!(body["evidence"].is_null() && body["continuationToken"].is_null());
        };
        let mut different_word = args.clone();
        different_word["word"] = json!("secondword");
        assert_stale(
            fixture.mcp_tool_call(&token, "count_word_occurrences", different_word).await?,
        );
        let other = fixture
            .create_token(
                Some(fixture.foreign_workspace_id),
                "workspace",
                &["documents:read"],
                "other-reader",
            )
            .await?;
        assert_stale(fixture.mcp_tool_call(&other, "count_word_occurrences", args.clone()).await?);
        fixture.create_extracted_pdf_count_document("word-count-page-extra", "Unrelated").await?;
        assert_stale(fixture.mcp_tool_call(&token, "count_word_occurrences", args).await?);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn catalog_counts_and_pages_respect_document_grants() -> anyhow::Result<()> {
    let settings = Settings::from_env().context("failed to load settings")?;
    let fixture = Box::pin(McpPermissionsFixture::create(settings)).await?;
    let result = async {
        let readable = fixture.create_foreign_document("permitted-readable").await?;
        let mut empty_ids = Vec::new();
        for key in ["permitted-empty", "hidden-catalog-title"] {
            let doc = content_document_repository::create_document(
                &fixture.state.persistence.postgres,
                &content_document_repository::NewContentDocument {
                    workspace_id: fixture.foreign_workspace_id,
                    library_id: fixture.foreign_library_id,
                    external_key: key,
                    document_state: "active",
                    created_by_principal_id: None,
                    parent_external_key: None,
                    parent_document_id: None,
                    document_role: "primary",
                },
            )
            .await?;
            empty_ids.push(doc.id);
        }

        let pool = &fixture.state.persistence.postgres;
        let plaintext = mint_plaintext_api_token();
        let token = iam_repository::create_api_token(
            pool,
            Some(fixture.foreign_workspace_id),
            "document-catalog",
            "test-token",
            None,
            None,
        )
        .await?;
        iam_repository::create_api_token_secret(pool, token.principal_id, &hash_token(&plaintext))
            .await?;
        iam_token_support::create_principal_grants(
            pool,
            token.principal_id,
            "document-catalog",
            &[readable, empty_ids[0]].map(|id| iam_token_support::GrantSpec {
                resource_kind: "document",
                resource_id: id,
                permission_kind: "document_read".to_string(),
            }),
        )
        .await?;
        let broad = fixture
            .create_token(
                Some(fixture.foreign_workspace_id),
                "workspace",
                &["documents:read"],
                "broad-catalog",
            )
            .await?;
        let denied = fixture.bearer_token(&["documents:read"], "denied-catalog").await?;

        for (token, expected, readable_count) in [(&plaintext, 2, 1), (&broad, 3, 1)] {
            let response = fixture.mcp_tool_call(token, "list_libraries", json!({})).await?;
            let libraries = response["result"]["structuredContent"]["libraries"]
                .as_array()
                .context("library list")?;
            let library = libraries
                .iter()
                .find(|item| item["libraryId"] == json!(fixture.foreign_library_id))
                .context("authorized library missing")?;
            assert_eq!(library["documentCount"], json!(expected));
            assert_eq!(library["readableDocumentCount"], json!(readable_count));
            let buckets =
                library["documentCountsByStatus"].as_object().context("status buckets")?;
            assert_eq!(buckets.values().map(|v| v.as_u64().unwrap()).sum::<u64>(), expected);

            let mut ids = std::collections::BTreeSet::new();
            let mut continuation = Value::Null;
            loop {
                let mut arguments = json!({
                    "library": fixture.foreign_library_ref,
                    "limit": 1,
                });
                if !continuation.is_null() {
                    arguments["continuationToken"] = continuation.clone();
                }
                let response = fixture
                    .mcp_tool_call_at(token, "/v1/mcp/diagnostics", "list_documents", arguments)
                    .await?;
                anyhow::ensure!(
                    response["result"]["isError"] != json!(true),
                    "document inventory failed: {} ({})",
                    response["result"]["structuredContent"]["errorKind"],
                    response["result"]["structuredContent"]["message"],
                );
                if expected == 2 {
                    let body = serde_json::to_string(&response)?;
                    assert!(!body.contains(&empty_ids[1].to_string()));
                    assert!(!body.contains("hidden-catalog-title"));
                }
                let page = &response["result"]["structuredContent"];
                let documents = page["documents"].as_array().context("document page")?;
                assert_eq!(page["totalCount"], json!(expected));
                assert_eq!(page["count"], json!(documents.len()));
                for document in documents {
                    assert!(document["status"].is_string());
                    assert!(document["readinessKind"].is_string());
                    assert!(
                        ids.insert(
                            document["documentId"].as_str().context("document id")?.to_owned()
                        ),
                        "duplicate document"
                    );
                }
                if page["hasMore"] == json!(false) {
                    break;
                }
                assert_eq!(page["hasMore"], json!(true));
                continuation = page["continuationToken"].clone();
                assert!(continuation.is_string());
                assert!(ids.len() < 4, "pagination did not terminate");
            }
            assert_eq!(ids.len(), expected as usize);
            assert!(ids.contains(&readable.to_string()));
            assert!(ids.contains(&empty_ids[0].to_string()));
            assert_eq!(ids.contains(&empty_ids[1].to_string()), expected == 3);

            let response = fixture
                .mcp_tool_call_at(
                    token,
                    "/v1/mcp/diagnostics",
                    "list_documents",
                    json!({
                        "library": fixture.foreign_library_ref, "statusFilter": "empty", "limit": 10
                    }),
                )
                .await?;
            let page = &response["result"]["structuredContent"];
            // The pill's total is the filtered set it returns: every authorized
            // document except the single readable one is empty.
            assert_eq!(page["totalCount"], json!(expected - 1));
            assert_eq!(page["count"], json!(expected - 1));
            assert_eq!(page["hasMore"], json!(false));
            assert!(
                page["documents"]
                    .as_array()
                    .context("empty documents")?
                    .iter()
                    .all(|doc| doc["status"] == "empty")
            );
            let response = fixture
                .mcp_tool_call_at(
                    token,
                    "/v1/mcp/diagnostics",
                    "list_documents",
                    json!({
                        "library": fixture.foreign_library_ref, "readableOnly": true
                    }),
                )
                .await?;
            let page = &response["result"]["structuredContent"];
            assert_eq!(page["totalCount"], json!(1));
            assert_eq!(page["count"], json!(1));
            assert_eq!(page["hasMore"], json!(false));
            assert_eq!(page["documents"][0]["documentId"], json!(readable));
        }

        let broad_first = fixture
            .mcp_tool_call_at(
                &broad,
                "/v1/mcp/diagnostics",
                "list_documents",
                json!({ "library": fixture.foreign_library_ref, "limit": 1 }),
            )
            .await?;
        let broad_page = &broad_first["result"]["structuredContent"];
        assert_eq!(broad_page["hasMore"], json!(true));
        let broad_cursor = broad_page["continuationToken"].as_str().context("broad cursor")?;

        let scoped_first = fixture
            .mcp_tool_call_at(
                &plaintext,
                "/v1/mcp/diagnostics",
                "list_documents",
                json!({ "library": fixture.foreign_library_ref, "limit": 1 }),
            )
            .await?;
        let scoped_page = &scoped_first["result"]["structuredContent"];
        assert_eq!(scoped_page["hasMore"], json!(true));
        let scoped_cursor = scoped_page["continuationToken"].as_str().context("scoped cursor")?;
        let first_id = scoped_page["documents"][0]["documentId"].as_str().context("first id")?;

        for (token, args) in [
            (&plaintext, json!({ "library": fixture.foreign_library_ref, "limit": 1, "continuationToken": broad_cursor })),
            (&broad, json!({ "library": fixture.foreign_library_ref, "limit": 1, "continuationToken": broad_cursor, "statusFilter": "empty" })),
        ] {
            let response = fixture
                .mcp_tool_call_at(token, "/v1/mcp/diagnostics", "list_documents", args)
                .await?;
            assert_eq!(response["result"]["isError"], json!(true));
            assert_eq!(
                response["result"]["structuredContent"]["errorKind"],
                json!("invalid_continuation_token")
            );
        }

        let added = content_document_repository::create_document(
            pool,
            &content_document_repository::NewContentDocument {
                workspace_id: fixture.foreign_workspace_id,
                library_id: fixture.foreign_library_id,
                external_key: "added-hidden-catalog-title",
                document_state: "active",
                created_by_principal_id: None,
                parent_external_key: None,
                parent_document_id: None,
                document_role: "primary",
            },
        )
        .await?;
        let changed = fixture
            .mcp_tool_call_at(
                &broad,
                "/v1/mcp/diagnostics",
                "list_documents",
                json!({
                    "library": fixture.foreign_library_ref,
                    "limit": 1,
                    "continuationToken": broad_cursor
                }),
            )
            .await?;
        assert_eq!(changed["result"]["isError"], json!(true));
        assert_eq!(
            changed["result"]["structuredContent"]["errorKind"],
            json!("knowledge_not_ready")
        );

        let scoped_second = fixture
            .mcp_tool_call_at(
                &plaintext,
                "/v1/mcp/diagnostics",
                "list_documents",
                json!({
                    "library": fixture.foreign_library_ref,
                    "limit": 1,
                    "continuationToken": scoped_cursor
                }),
            )
            .await?;
        let page = &scoped_second["result"]["structuredContent"];
        assert_eq!(page["totalCount"], json!(2));
        assert_eq!(page["count"], json!(1));
        assert_eq!(page["hasMore"], json!(false));
        let second_id = page["documents"][0]["documentId"].as_str().context("second id")?;
        assert_ne!(first_id, second_id);
        let ids = [first_id.to_owned(), second_id.to_owned()]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids, [readable.to_string(), empty_ids[0].to_string()].into_iter().collect());
        let scoped_body = serde_json::to_string(&scoped_second)?;
        assert!(!scoped_body.contains(&added.id.to_string()));
        assert!(!scoped_body.contains("added-hidden-catalog-title"));

        let denied_libraries = fixture.mcp_tool_call(&denied, "list_libraries", json!({})).await?;
        let denied_listing = fixture
            .mcp_tool_call_at(
                &denied,
                "/v1/mcp/diagnostics",
                "list_documents",
                json!({
                    "library": fixture.foreign_library_ref
                }),
            )
            .await?;
        assert_eq!(denied_listing["result"]["isError"], json!(true));
        for response in [&denied_libraries, &denied_listing] {
            let body = serde_json::to_string(response)?;
            for secret in [
                readable.to_string(),
                empty_ids[0].to_string(),
                empty_ids[1].to_string(),
                "hidden-catalog-title".to_owned(),
            ] {
                assert!(!body.contains(&secret));
            }
            assert!(!body.contains(&fixture.foreign_library_id.to_string()));
        }
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis"]
async fn mcp_tool_visibility_matches_token_scope() -> anyhow::Result<()> {
    let settings =
        Settings::from_env().context("failed to load settings for mcp permissions test")?;
    let fixture = Box::pin(McpPermissionsFixture::create(settings)).await?;

    let result = async {
        let token =
            fixture.bearer_token(&["documents:read", "documents:write"], "tool-visibility").await?;
        let tools = fixture.mcp_diagnostics_tools_list(&token).await?;
        let tool_names = tools["result"]["tools"]
            .as_array()
            .context("tools/list result must be an array")?
            .iter()
            .filter_map(|item| item["name"].as_str())
            .collect::<Vec<_>>();

        for expected in [
            "search_documents",
            "create_documents",
            "create_document_revision",
            "delete_document",
            "get_operation",
            "read_document",
        ] {
            assert!(tool_names.contains(&expected));
        }

        assert!(!tool_names.contains(&"create_workspace"));
        assert!(!tool_names.contains(&"create_library"));

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn bound_count_execution_is_hidden_from_detail_debug_and_sessions_after_grant_revocation()
-> anyhow::Result<()> {
    use std::time::Duration;

    const QUESTION: &str = "How often does the word событие occur?";
    const COUNT: &str = "The exact count of `событие` is 3.";
    const UNBOUND_ANSWER: &str = "The archive retains revisions for 30 days.";
    use query_repository::{CountScopeBindingWriteOutcome, DeleteQueryConversationOutcome};

    let fixture = Box::pin(McpPermissionsFixture::create(Settings::from_env()?)).await?;
    let result = async {
        let pool = &fixture.state.persistence.postgres;
        let workspace_id = fixture.foreign_workspace_id;
        let library_id = fixture.foreign_library_id;
        let document_id = fixture.create_foreign_document("count-scope").await?;
        let plaintext = mint_plaintext_api_token();
        let principal = iam_repository::create_api_token(
            pool,
            Some(workspace_id),
            "count-scope-portal",
            "test-token",
            None,
            None,
        )
        .await?
        .principal_id;
        iam_repository::create_api_token_secret(pool, principal, &hash_token(&plaintext)).await?;
        iam_repository::upsert_workspace_membership(pool, workspace_id, principal, "active")
            .await?;
        iam_repository::create_grant(
            pool,
            &iam_repository::NewGrant {
                principal_id: principal,
                resource_kind: "library",
                resource_id: library_id,
                permission_kind: "query_run",
                granted_by_principal_id: None,
                expires_at: None,
            },
        )
        .await?;
        let document_grant = iam_repository::create_grant(
            pool,
            &iam_repository::NewGrant {
                principal_id: principal,
                resource_kind: "document",
                resource_id: document_id,
                permission_kind: "document_read",
                granted_by_principal_id: None,
                expires_at: None,
            },
        )
        .await?;
        let parent_session = fixture.create_conversation("ui", "Count scope").await?;
        let parent = fixture.seed_portal_execution(parent_session, QUESTION, COUNT, None).await?;
        // Seed the durable binding, not a model result. The public MCP count
        // tool and its permissions are exercised by the adjacent count test.
        let digest = document_count_scope_digest(document_id);
        assert_eq!(
            query_repository::record_execution_count_scope_binding(
                pool,
                parent.execution_id,
                workspace_id,
                Uuid::now_v7(),
                principal,
                &digest,
            )
            .await?,
            CountScopeBindingWriteOutcome::Missing
        );

        // Let a different query reader reach the debug SELECT before the
        // execution is bound. The response must use the binding that exists
        // after the payload is loaded, not the one at initial admission.
        let reader = fixture
            .create_token(Some(workspace_id), "workspace", &["query_run"], "query reader")
            .await?;
        let debug_uri = format!("/v1/query/executions/{}/llm-context", parent.execution_id);
        assert_eq!(
            fixture.get_with_token(&reader, debug_uri.clone(), StatusCode::OK).await?["finalAnswer"],
            json!(COUNT),
            "the query reader must be able to read an unbound snapshot"
        );
        let mut gate = pool.begin().await?;
        sqlx::query("lock table query_llm_context_snapshot in access exclusive mode")
            .execute(&mut *gate)
            .await?;
        let gate_pid: i32 =
            sqlx::query_scalar("select pg_backend_pid()").fetch_one(&mut *gate).await?;
        let pending = fixture.get_with_token(&reader, debug_uri, StatusCode::NOT_FOUND);
        tokio::pin!(pending);
        let wait_for_snapshot_read = tokio::time::timeout(Duration::from_secs(15), async {
            let mut observations = tokio::time::interval(Duration::from_millis(10));
            loop {
                observations.tick().await;
                let blocked: bool = sqlx::query_scalar(
                    "select exists(select 1 from pg_stat_activity
                          where datname = current_database() and $1 = any(pg_blocking_pids(pid)))",
                )
                .bind(gate_pid)
                .fetch_one(pool)
                .await?;
                if blocked {
                    return Ok::<_, sqlx::Error>(());
                }
            }
        });
        tokio::select! {
            response = &mut pending => {
                response?;
                anyhow::bail!("debug read returned before the count binding was written");
            }
            reached = wait_for_snapshot_read => {
                reached.context("debug read did not reach the locked snapshot table")??;
            }
        }
        assert_eq!(
            query_repository::record_execution_count_scope_binding(
                pool,
                parent.execution_id,
                workspace_id,
                library_id,
                principal,
                &digest,
            )
            .await?,
            CountScopeBindingWriteOutcome::Recorded
        );
        gate.commit().await?;
        pending.await?;
        let unbound = fixture
            .seed_portal_execution(
                parent_session,
                "How long are revisions kept?",
                UNBOUND_ANSWER,
                None,
            )
            .await?;
        let child_session = fixture.create_conversation("mcp", COUNT).await?;
        let child = fixture
            .seed_portal_execution(child_session, COUNT, COUNT, Some(parent.runtime_execution_id))
            .await?;

        let get = |uri, status| fixture.get_with_token(&plaintext, uri, status);
        let sensitive_paths = |execution: &SeededPortalExecution| {
            let detail = format!("/v1/query/executions/{}", execution.execution_id);
            let snapshot = format!("{detail}/llm-context");
            let trace = format!("/v1/runtime/executions/{}/trace", execution.runtime_execution_id);
            [detail, snapshot, trace]
        };
        for execution in [&parent, &child] {
            let [detail, snapshot, trace] = sensitive_paths(execution);
            assert!(get(detail, StatusCode::OK).await?.to_string().contains(COUNT));
            assert_eq!(get(snapshot, StatusCode::OK).await?["finalAnswer"], json!(COUNT));
            get(trace, StatusCode::OK).await?;
        }
        let child_route = format!("/v1/query/sessions/{child_session}");
        for suffix in
            [String::new(), "/turns".to_owned(), format!("/turns/{}", child.request_turn_id)]
        {
            get(format!("{child_route}{suffix}"), StatusCode::NOT_FOUND).await?;
        }
        let parent_route = format!("/v1/query/sessions/{parent_session}");
        assert!(get(parent_route.clone(), StatusCode::OK).await?.to_string().contains(COUNT));

        // Only document_read is revoked; query_run still allows the real user
        // question and unrelated execution.
        iam_repository::delete_grant(pool, document_grant.id).await?.context("missing grant")?;
        for uri in sensitive_paths(&parent).into_iter().chain(sensitive_paths(&child)) {
            get(uri, StatusCode::NOT_FOUND).await?;
        }
        get(format!("{parent_route}/turns/{}", parent.response_turn_id), StatusCode::NOT_FOUND)
            .await?;
        let user =
            get(format!("{parent_route}/turns/{}", parent.request_turn_id), StatusCode::OK).await?;
        assert_eq!(user["contentText"], json!(QUESTION));
        for uri in [parent_route.clone(), format!("{parent_route}/turns")] {
            let body = get(uri, StatusCode::OK).await?.to_string();
            assert!(body.contains(QUESTION) && body.contains(UNBOUND_ANSWER));
            assert!(!body.contains(COUNT) && !body.contains(&parent.execution_id.to_string()));
        }
        let unaffected =
            get(format!("/v1/query/executions/{}", unbound.execution_id), StatusCode::OK).await?;
        assert!(unaffected.to_string().contains(UNBOUND_ANSWER));

        assert_eq!(
            query_repository::delete_ui_conversation(pool, parent_session, principal, true).await?,
            DeleteQueryConversationOutcome::Deleted
        );
        assert!(
            query_repository::get_execution_scope_by_id(pool, parent.execution_id).await?.is_none()
        );
        assert!(
            query_repository::get_execution_scope_by_id(pool, child.execution_id).await?.is_some()
        );
        for uri in sensitive_paths(&child) {
            get(uri, StatusCode::NOT_FOUND).await?;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    fixture.cleanup().await?;
    result
}
