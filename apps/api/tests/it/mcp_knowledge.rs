use crate::{mcp_tool_call_support, temp_postgres_database};

use anyhow::{Context, Result, anyhow};
use axum::Router;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tokio::{
    sync::broadcast,
    time::{Duration, sleep},
};
use uuid::Uuid;

use temp_postgres_database::TempPostgresDatabase;

use ironrag_backend::{
    app::{config::Settings, seed_clean_v1_ai_catalog, state::AppState},
    infra::{
        knowledge_rows::{KnowledgeDocumentRow, KnowledgeTechnicalFactRow},
        repositories::{self, content_document_repository, iam_repository},
    },
    interfaces::http::{
        auth::hash_token,
        authorization::{PERMISSION_LIBRARY_READ, PERMISSION_LIBRARY_WRITE},
        router,
    },
    services::{
        catalog_service::{CreateLibraryCommand, CreateWorkspaceCommand},
        ingest::worker,
    },
    shared::auth_tokens::mint_plaintext_api_token,
};

#[derive(Clone)]
struct GrantSpec {
    resource_kind: &'static str,
    resource_id: Uuid,
    permission_kind: &'static str,
}

struct McpKnowledgeFixture {
    state: AppState,
    temp_database: TempPostgresDatabase,
    _content_storage_root: tempfile::TempDir,
    workspace_id: Uuid,
    library_id: Uuid,
    library_ref: String,
}

struct SeededGraphFixture {
    top_entity_id: Uuid,
    second_entity_id: Uuid,
    hidden_entity_id: Uuid,
    top_relation_id: Uuid,
    second_relation_id: Uuid,
    visible_document_id: Uuid,
    secondary_visible_document_id: Uuid,
}

impl McpKnowledgeFixture {
    async fn create() -> Result<Self> {
        let mut settings =
            Settings::from_env().context("failed to load settings for mcp knowledge test")?;
        let temp_database =
            TempPostgresDatabase::create(&settings.database_url, "mcp_knowledge").await?;
        settings.database_url = temp_database.database_url.clone();
        settings.destructive_fresh_bootstrap_required = true;
        let content_storage_root =
            tempfile::tempdir().context("failed to create MCP knowledge storage root")?;
        settings.dependency_object_storage_mode = "disabled".to_string();
        settings.content_storage_provider = "filesystem".to_string();
        settings.content_storage_topology = "single_node".to_string();
        settings.content_storage_key_prefix.clear();
        settings.content_storage_root = content_storage_root.path().to_string_lossy().into_owned();

        let postgres = PgPoolOptions::new()
            .max_connections(4)
            .connect(&settings.database_url)
            .await
            .context("failed to connect to mcp knowledge postgres")?;
        sqlx::migrate!("./migrations")
            .run(&postgres)
            .await
            .context("failed to apply mcp knowledge migrations")?;
        seed_clean_v1_ai_catalog(&postgres)
            .await
            .context("failed to seed mcp knowledge AI catalog")?;

        settings.credential_master_key =
            Some("KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio=".to_string());
        let state = AppState::new(settings).await?;
        let suffix = Uuid::now_v7().simple().to_string();
        let workspace = state
            .application_services
            .catalog
            .create_workspace(
                &state,
                CreateWorkspaceCommand {
                    slug: Some(format!("mcp-knowledge-workspace-{suffix}")),
                    display_name: "MCP Knowledge Workspace".to_string(),
                    created_by_principal_id: None,
                },
            )
            .await
            .context("failed to create mcp knowledge workspace")?;
        let library = state
            .application_services
            .catalog
            .create_library(
                &state,
                CreateLibraryCommand {
                    workspace_id: workspace.id,
                    slug: Some(format!("mcp-knowledge-library-{suffix}")),
                    display_name: "MCP Knowledge Library".to_string(),
                    description: Some("mcp knowledge proof fixture".to_string()),
                    created_by_principal_id: None,
                },
            )
            .await
            .context("failed to create mcp knowledge library")?;

        Ok(Self {
            state,
            temp_database,
            _content_storage_root: content_storage_root,
            workspace_id: workspace.id,
            library_id: library.id,
            library_ref: format!("{}/{}", workspace.slug, library.slug),
        })
    }

    async fn configure_ingest_ai(&mut self) -> Result<()> {
        mcp_tool_call_support::configure_empty_graph_ingest_ai(
            &mut self.state,
            self.workspace_id,
            self.library_id,
            "MCP knowledge fixture",
            "secret://mcp-knowledge/ingest-provider",
            "MCP knowledge",
        )
        .await
    }

    async fn cleanup(self) -> Result<()> {
        self.state.persistence.postgres.close().await;
        self.temp_database.drop().await
    }

    fn app(&self) -> Router {
        Router::new().nest("/v1", router()).with_state(self.state.clone())
    }

    async fn mint_token_with_grants(&self, label: &str, grants: &[GrantSpec]) -> Result<String> {
        // `is_well_formed_api_token` rejects anything that is not `inrg_`
        // followed by 32 hex digits, and it runs before the secret is looked
        // up — a hand-built plaintext answers 401 whatever grants it holds.
        let plaintext = mint_plaintext_api_token();
        let token = iam_repository::create_api_token(
            &self.state.persistence.postgres,
            Some(self.workspace_id),
            label,
            "mcp-knowledge",
            None,
            None,
        )
        .await
        .with_context(|| format!("failed to create api token for {label}"))?;
        iam_repository::create_api_token_secret(
            &self.state.persistence.postgres,
            token.principal_id,
            &hash_token(&plaintext),
        )
        .await
        .with_context(|| format!("failed to create api token secret for {label}"))?;
        // Workspace-scoped requests also check membership, not just grants.
        iam_repository::upsert_workspace_membership(
            &self.state.persistence.postgres,
            self.workspace_id,
            token.principal_id,
            "active",
        )
        .await
        .with_context(|| format!("failed to create workspace membership for {label}"))?;

        for grant in grants {
            iam_repository::create_grant(
                &self.state.persistence.postgres,
                &iam_repository::NewGrant {
                    principal_id: token.principal_id,
                    resource_kind: grant.resource_kind,
                    resource_id: grant.resource_id,
                    permission_kind: grant.permission_kind,
                    granted_by_principal_id: None,
                    expires_at: None,
                },
            )
            .await
            .with_context(|| {
                format!(
                    "failed to create grant {}:{} for {label}",
                    grant.resource_kind, grant.permission_kind
                )
            })?;
        }

        Ok(plaintext)
    }

    async fn mcp_call(&self, token: &str, method: &str, params: Value) -> Result<Value> {
        mcp_tool_call_support::call_rpc(
            self.app(),
            "/v1/mcp",
            token,
            &format!("mcp-knowledge-{}", method.replace('/', "-")),
            method,
            params,
        )
        .await
    }

    async fn diagnostics_mcp_call(
        &self,
        token: &str,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        mcp_tool_call_support::call_rpc(
            self.app(),
            "/v1/mcp/diagnostics",
            token,
            &format!("mcp-knowledge-diagnostics-{}", method.replace('/', "-")),
            method,
            params,
        )
        .await
    }

    async fn tools_list(&self, token: &str) -> Result<Vec<String>> {
        let response = self.mcp_call(token, "tools/list", json!({})).await?;
        tool_names(&response)
    }

    /// The write-side tools live on the diagnostics surface only, so grant
    /// visibility has to be checked there as well as on `/v1/mcp`.
    async fn diagnostics_tools_list(&self, token: &str) -> Result<Vec<String>> {
        let response = mcp_tool_call_support::call_rpc(
            self.app(),
            "/v1/mcp/diagnostics",
            token,
            "mcp-knowledge-diagnostics-tools-list",
            "tools/list",
            json!({}),
        )
        .await?;
        tool_names(&response)
    }

    async fn insert_graph_document(
        &self,
        external_key: &str,
        title: &str,
    ) -> Result<KnowledgeDocumentRow> {
        let document = content_document_repository::create_document(
            &self.state.persistence.postgres,
            &content_document_repository::NewContentDocument {
                workspace_id: self.workspace_id,
                library_id: self.library_id,
                external_key,
                document_state: "active",
                created_by_principal_id: None,
                parent_external_key: None,
                parent_document_id: None,
                document_role: "primary",
            },
        )
        .await
        .with_context(|| format!("failed to create content document {external_key}"))?;
        crate::content_lifecycle_support::seed_graph_document_revision(
            &self.state.persistence.postgres,
            document.id,
            &format!("{external_key}.md"),
            title,
        )
        .await?;
        self.state
            .document_store
            .get_document(document.id)
            .await?
            .context("published graph fixture document missing")
    }

    async fn seed_graph_quality_fixture(&self) -> Result<SeededGraphFixture> {
        let projection_version = 7_i64;
        let visible_document = self
            .insert_graph_document("mcp-graph-topology-visible", "Visible topology evidence")
            .await?;
        let secondary_visible_document = self
            .insert_graph_document(
                "mcp-graph-topology-visible-secondary",
                "Secondary visible topology evidence",
            )
            .await?;
        let hidden_document = self
            .insert_graph_document("mcp-graph-topology-hidden", "Hidden topology evidence")
            .await?;

        let nodes = self.create_graph_nodes(projection_version).await?;

        let edges = self.create_graph_edges(projection_version, &nodes).await?;

        self.create_graph_evidence(
            &GraphEvidenceDocuments {
                visible: visible_document.document_id,
                secondary_visible: secondary_visible_document.document_id,
                hidden: hidden_document.document_id,
            },
            &nodes,
            &edges,
        )
        .await?;

        self.upsert_graph_snapshot(projection_version).await?;

        Ok(SeededGraphFixture {
            top_entity_id: nodes.top,
            second_entity_id: nodes.second,
            hidden_entity_id: nodes.hidden,
            top_relation_id: edges.top,
            second_relation_id: edges.second,
            visible_document_id: visible_document.document_id,
            secondary_visible_document_id: secondary_visible_document.document_id,
        })
    }

    async fn create_graph_nodes(&self, projection_version: i64) -> Result<GraphNodeIds> {
        let top = repositories::upsert_runtime_graph_node(
            &self.state.persistence.postgres,
            repositories::RuntimeGraphNodeInput {
                library_id: self.library_id,
                identity_key: "entity:orion",
                label: "Orion",
                node_type: "entity",
                document_id: None,
                aliases_json: json!(["Orion Signal"]),
                summary: Some("Primary supported entity."),
                metadata_json: json!({}),
                support_count: 10,
                projection_version,
            },
        )
        .await
        .context("failed to create top graph entity")?;
        let second = repositories::upsert_runtime_graph_node(
            &self.state.persistence.postgres,
            repositories::RuntimeGraphNodeInput {
                library_id: self.library_id,
                identity_key: "entity:atlas",
                label: "Atlas",
                node_type: "entity",
                document_id: None,
                aliases_json: json!([]),
                summary: Some("Secondary supported entity."),
                metadata_json: json!({}),
                support_count: 8,
                projection_version,
            },
        )
        .await
        .context("failed to create second graph entity")?;
        let third = repositories::upsert_runtime_graph_node(
            &self.state.persistence.postgres,
            repositories::RuntimeGraphNodeInput {
                library_id: self.library_id,
                identity_key: "entity:zephyr",
                label: "Zephyr",
                node_type: "entity",
                document_id: None,
                aliases_json: json!([]),
                summary: Some("Tertiary supported entity."),
                metadata_json: json!({}),
                support_count: 7,
                projection_version,
            },
        )
        .await
        .context("failed to create third graph entity")?;
        let hidden = repositories::upsert_runtime_graph_node(
            &self.state.persistence.postgres,
            repositories::RuntimeGraphNodeInput {
                library_id: self.library_id,
                identity_key: "entity:noise",
                label: "Noise",
                node_type: "entity",
                document_id: None,
                aliases_json: json!([]),
                summary: Some("Low-value entity."),
                metadata_json: json!({}),
                support_count: 1,
                projection_version,
            },
        )
        .await
        .context("failed to create hidden graph entity")?;
        Ok(GraphNodeIds { top: top.id, second: second.id, third: third.id, hidden: hidden.id })
    }

    async fn create_graph_edges(
        &self,
        projection_version: i64,
        nodes: &GraphNodeIds,
    ) -> Result<GraphEdgeIds> {
        let top = repositories::upsert_runtime_graph_edge(
            &self.state.persistence.postgres,
            repositories::RuntimeGraphEdgeInput {
                library_id: self.library_id,
                from_node_id: nodes.top,
                to_node_id: nodes.second,
                relation_type: "depends_on",
                identity_key: "edge:orion:depends_on:atlas",
                summary: Some("Orion depends on Atlas."),
                weight: None,
                support_count: 9,
                metadata_json: json!({}),
                projection_version,
            },
        )
        .await
        .context("failed to create top graph relation")?;
        let second = repositories::upsert_runtime_graph_edge(
            &self.state.persistence.postgres,
            repositories::RuntimeGraphEdgeInput {
                library_id: self.library_id,
                from_node_id: nodes.second,
                to_node_id: nodes.third,
                relation_type: "feeds",
                identity_key: "edge:atlas:feeds:zephyr",
                summary: Some("Atlas feeds Zephyr."),
                weight: None,
                support_count: 5,
                metadata_json: json!({}),
                projection_version,
            },
        )
        .await
        .context("failed to create second graph relation")?;
        let hidden = repositories::upsert_runtime_graph_edge(
            &self.state.persistence.postgres,
            repositories::RuntimeGraphEdgeInput {
                library_id: self.library_id,
                from_node_id: nodes.top,
                to_node_id: nodes.hidden,
                relation_type: "mentions",
                identity_key: "edge:orion:mentions:noise",
                summary: Some("Orion mentions Noise."),
                weight: None,
                support_count: 1,
                metadata_json: json!({}),
                projection_version,
            },
        )
        .await
        .context("failed to create hidden graph relation")?;
        Ok(GraphEdgeIds { top: top.id, second: second.id, hidden: hidden.id })
    }

    async fn create_graph_evidence(
        &self,
        documents: &GraphEvidenceDocuments,
        nodes: &GraphNodeIds,
        edges: &GraphEdgeIds,
    ) -> Result<()> {
        let revisions: std::collections::HashMap<Uuid, Uuid> = sqlx::query_as::<_, (Uuid, Uuid)>(
            "select document_id, revision_id from content_current_revision where library_id = $1",
        )
        .bind(self.library_id)
        .fetch_all(&self.state.persistence.postgres)
        .await?
        .into_iter()
        .collect();
        repositories::create_runtime_graph_evidence(
            &self.state.persistence.postgres,
            repositories::CreateRuntimeGraphEvidenceInput {
                library_id: self.library_id,
                target_kind: "node",
                target_id: nodes.top,
                document_id: Some(documents.visible),
                revision_id: Some(
                    *revisions.get(&documents.visible).context("visible source missing")?,
                ),
                activated_by_attempt_id: None,
                chunk_id: None,
                source_file_name: Some("visible.md"),
                page_ref: None,
                evidence_text: "Visible evidence for Orion.",
                confidence_score: Some(0.95),
                evidence_context_key: "visible-node",
            },
        )
        .await
        .context("failed to create visible node evidence")?;
        repositories::create_runtime_graph_evidence(
            &self.state.persistence.postgres,
            repositories::CreateRuntimeGraphEvidenceInput {
                library_id: self.library_id,
                target_kind: "edge",
                target_id: edges.top,
                document_id: Some(documents.visible),
                revision_id: Some(
                    *revisions.get(&documents.visible).context("visible source missing")?,
                ),
                activated_by_attempt_id: None,
                chunk_id: None,
                source_file_name: Some("visible.md"),
                page_ref: None,
                evidence_text: "Visible evidence for Orion -> Atlas.",
                confidence_score: Some(0.9),
                evidence_context_key: "visible-edge",
            },
        )
        .await
        .context("failed to create visible edge evidence")?;
        repositories::create_runtime_graph_evidence(
            &self.state.persistence.postgres,
            repositories::CreateRuntimeGraphEvidenceInput {
                library_id: self.library_id,
                target_kind: "node",
                target_id: nodes.second,
                document_id: Some(documents.secondary_visible),
                revision_id: Some(
                    *revisions
                        .get(&documents.secondary_visible)
                        .context("secondary source missing")?,
                ),
                activated_by_attempt_id: None,
                chunk_id: None,
                source_file_name: Some("visible-secondary.md"),
                page_ref: None,
                evidence_text: "Secondary visible evidence for Atlas.",
                confidence_score: Some(0.7),
                evidence_context_key: "visible-secondary-node",
            },
        )
        .await
        .context("failed to create secondary visible node evidence")?;
        for (kind, target_id) in [("node", nodes.third), ("edge", edges.second)] {
            repositories::create_runtime_graph_evidence(
                &self.state.persistence.postgres,
                repositories::CreateRuntimeGraphEvidenceInput {
                    library_id: self.library_id,
                    target_kind: kind,
                    target_id,
                    document_id: Some(documents.secondary_visible),
                    revision_id: Some(
                        *revisions
                            .get(&documents.secondary_visible)
                            .context("secondary source missing")?,
                    ),
                    activated_by_attempt_id: None,
                    chunk_id: None,
                    source_file_name: Some("visible-secondary.md"),
                    page_ref: None,
                    evidence_text: "Atlas feeds Zephyr.",
                    confidence_score: Some(0.7),
                    evidence_context_key: &format!("secondary:{kind}:{target_id}"),
                },
            )
            .await?;
        }
        repositories::create_runtime_graph_evidence(
            &self.state.persistence.postgres,
            repositories::CreateRuntimeGraphEvidenceInput {
                library_id: self.library_id,
                target_kind: "node",
                target_id: nodes.hidden,
                document_id: Some(documents.hidden),
                revision_id: Some(
                    *revisions.get(&documents.hidden).context("hidden source missing")?,
                ),
                activated_by_attempt_id: None,
                chunk_id: None,
                source_file_name: Some("hidden.md"),
                page_ref: None,
                evidence_text: "Hidden evidence for Noise.",
                confidence_score: Some(0.2),
                evidence_context_key: "hidden-node",
            },
        )
        .await
        .context("failed to create hidden node evidence")?;
        repositories::create_runtime_graph_evidence(
            &self.state.persistence.postgres,
            repositories::CreateRuntimeGraphEvidenceInput {
                library_id: self.library_id,
                target_kind: "edge",
                target_id: edges.hidden,
                document_id: Some(documents.hidden),
                revision_id: Some(
                    *revisions.get(&documents.hidden).context("hidden source missing")?,
                ),
                activated_by_attempt_id: None,
                chunk_id: None,
                source_file_name: Some("hidden.md"),
                page_ref: None,
                evidence_text: "Hidden evidence for Orion -> Noise.",
                confidence_score: Some(0.1),
                evidence_context_key: "hidden-edge",
            },
        )
        .await
        .context("failed to create hidden edge evidence")?;
        Ok(())
    }

    async fn upsert_graph_snapshot(&self, projection_version: i64) -> Result<()> {
        let build_epoch = Uuid::now_v7();
        for graph_status in ["building", "ready"] {
            repositories::upsert_runtime_graph_snapshot(
                &self.state.persistence.postgres,
                repositories::RuntimeGraphSnapshotInput {
                    library_id: self.library_id,
                    graph_status,
                    projection_version,
                    build_epoch,
                    node_count: 4,
                    edge_count: 3,
                    provenance_coverage_percent: Some(100.0),
                    last_error_message: None,
                },
                true,
            )
            .await?
            .with_context(|| {
                format!("graph snapshot rejected {graph_status} for {projection_version}")
            })?;
        }
        Ok(())
    }

    async fn document_reference_views(
        &self,
        token: &str,
        document_id: Uuid,
        include_references: bool,
    ) -> Result<Vec<Value>> {
        let read = self.read_reference_view(token, document_id, include_references).await?;
        let hit = self.search_reference_view(token, document_id, include_references).await?;
        Ok(vec![read, hit])
    }

    async fn read_reference_view(
        &self,
        token: &str,
        document_id: Uuid,
        include_references: bool,
    ) -> Result<Value> {
        let read = self
            .mcp_call(
                token,
                "tools/call",
                json!({
                    "name": "read_document",
                    "arguments": {
                        "documentId": document_id,
                        "mode": "full",
                        "includeReferences": include_references,
                    },
                }),
            )
            .await?;
        assert_eq!(read["result"]["isError"], json!(false), "{read:#}");
        Ok(read["result"]["structuredContent"].clone())
    }

    async fn search_reference_view(
        &self,
        token: &str,
        document_id: Uuid,
        include_references: bool,
    ) -> Result<Value> {
        let search = self
            .mcp_call(
                token,
                "tools/call",
                json!({
                    "name": "search_documents",
                    "arguments": {
                        "query": "Shared async operation proof",
                        "libraries": [self.library_ref.clone()],
                        "limit": 5,
                        "includeReferences": include_references,
                    },
                }),
            )
            .await?;
        assert_eq!(search["result"]["isError"], json!(false), "{search:#}");
        search["result"]["structuredContent"]["hits"]
            .as_array()
            .context("search hits missing")?
            .iter()
            .find(|hit| hit["documentId"] == json!(document_id))
            .cloned()
            .context("uploaded document missing from search")
    }
}

struct GraphNodeIds {
    top: Uuid,
    second: Uuid,
    third: Uuid,
    hidden: Uuid,
}

struct GraphEdgeIds {
    top: Uuid,
    second: Uuid,
    hidden: Uuid,
}

struct GraphEvidenceDocuments {
    visible: Uuid,
    secondary_visible: Uuid,
    hidden: Uuid,
}

fn tool_names(value: &Value) -> Result<Vec<String>> {
    value["result"]["tools"]
        .as_array()
        .context("tools/list result must be an array")?
        .iter()
        .map(|tool| {
            tool["name"]
                .as_str()
                .map(ToString::to_string)
                .context("tool descriptor must contain a string name")
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn mcp_tool_visibility_tracks_grants_without_legacy_fallbacks() -> Result<()> {
    let fixture = McpKnowledgeFixture::create().await?;

    let result = async {
        let read_token = fixture
            .mint_token_with_grants(
                "read-token",
                &[GrantSpec {
                    resource_kind: "library",
                    resource_id: fixture.library_id,
                    permission_kind: PERMISSION_LIBRARY_READ,
                }],
            )
            .await?;
        let write_token = fixture
            .mint_token_with_grants(
                "write-token",
                &[GrantSpec {
                    resource_kind: "library",
                    resource_id: fixture.library_id,
                    permission_kind: PERMISSION_LIBRARY_WRITE,
                }],
            )
            .await?;

        let read_tools = fixture.tools_list(&read_token).await?;
        assert!(read_tools.contains(&"list_workspaces".to_string()));
        assert!(read_tools.contains(&"list_libraries".to_string()));
        assert!(read_tools.contains(&"search_documents".to_string()));
        assert!(read_tools.contains(&"read_document".to_string()));
        assert!(read_tools.contains(&"get_runtime_execution".to_string()));
        assert!(read_tools.contains(&"get_runtime_execution_trace".to_string()));
        assert!(read_tools.contains(&"get_web_run".to_string()));
        assert!(read_tools.contains(&"list_web_run_pages".to_string()));
        assert!(read_tools.contains(&"search_entities".to_string()));
        assert!(read_tools.contains(&"get_graph_topology".to_string()));
        assert!(read_tools.contains(&"list_relations".to_string()));
        assert!(read_tools.contains(&"get_communities".to_string()));
        assert!(!read_tools.contains(&"create_workspace".to_string()));
        assert!(!read_tools.contains(&"create_library".to_string()));
        assert!(!read_tools.contains(&"create_documents".to_string()));
        assert!(!read_tools.contains(&"create_document_revision".to_string()));
        assert!(!read_tools.contains(&"delete_document".to_string()));
        assert!(!read_tools.contains(&"get_operation".to_string()));
        assert!(!read_tools.contains(&"submit_web_run".to_string()));
        assert!(!read_tools.contains(&"cancel_web_run".to_string()));

        let write_tools = fixture.tools_list(&write_token).await?;
        assert!(write_tools.contains(&"list_workspaces".to_string()));
        assert!(write_tools.contains(&"list_libraries".to_string()));
        assert!(write_tools.contains(&"search_documents".to_string()));
        assert!(write_tools.contains(&"read_document".to_string()));
        // Runtime-execution reads are not implied by a library write grant;
        // they need their own read permission, which this token does not hold.
        assert!(!write_tools.contains(&"get_runtime_execution".to_string()));
        assert!(!write_tools.contains(&"get_runtime_execution_trace".to_string()));
        assert!(write_tools.contains(&"get_web_run".to_string()));
        assert!(write_tools.contains(&"list_web_run_pages".to_string()));
        assert!(write_tools.contains(&"search_entities".to_string()));
        assert!(write_tools.contains(&"get_graph_topology".to_string()));
        assert!(write_tools.contains(&"list_relations".to_string()));
        assert!(write_tools.contains(&"get_communities".to_string()));
        // Every mutating tool moved to the diagnostics surface. A write grant
        // must not resurrect them on `/v1/mcp`, and must reach them on
        // `/v1/mcp/diagnostics`.
        for diagnostics_only in [
            "create_documents",
            "create_document_revision",
            "delete_document",
            "get_operation",
            "submit_web_run",
            "cancel_web_run",
        ] {
            assert!(
                !write_tools.contains(&diagnostics_only.to_string()),
                "{diagnostics_only} must not appear on the primary MCP surface"
            );
        }

        let write_diagnostics_tools = fixture.diagnostics_tools_list(&write_token).await?;
        for expected in [
            "create_documents",
            "create_document_revision",
            "delete_document",
            "get_operation",
            "submit_web_run",
            "cancel_web_run",
        ] {
            assert!(
                write_diagnostics_tools.contains(&expected.to_string()),
                "{expected} must be reachable with a document-write grant"
            );
        }
        // Catalog administration still needs more than a library write grant.
        assert!(!write_diagnostics_tools.contains(&"create_workspace".to_string()));
        assert!(!write_diagnostics_tools.contains(&"create_library".to_string()));

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn graph_tools_return_ranked_coherent_subgraphs_instead_of_orphaned_slices() -> Result<()> {
    let fixture = McpKnowledgeFixture::create().await?;

    let result = async {
        let seeded = fixture.seed_graph_quality_fixture().await?;
        let token = fixture
            .mint_token_with_grants(
                "graph-read-token",
                &[GrantSpec {
                    resource_kind: "library",
                    resource_id: fixture.library_id,
                    permission_kind: PERMISSION_LIBRARY_READ,
                }],
            )
            .await?;

        let entity_search = fixture
            .mcp_call(
                &token,
                "tools/call",
                json!({
                    "name": "search_entities",
                    "arguments": {
                        "library": fixture.library_ref.clone(),
                        "query": "Orion",
                        "limit": 2,
                    },
                }),
            )
            .await?;
        assert_eq!(entity_search["result"]["isError"], json!(false));
        let entity_hits = entity_search["result"]["structuredContent"]["entities"]
            .as_array()
            .context("search_entities content must be an array")?;
        assert!(!entity_hits.is_empty());
        assert_eq!(entity_hits[0]["entityId"], json!(seeded.top_entity_id));

        let topology = fixture
            .mcp_call(
                &token,
                "tools/call",
                json!({
                    "name": "get_graph_topology",
                    "arguments": {
                        "library": fixture.library_ref.clone(),
                        "limit": 2,
                    },
                }),
            )
            .await?;
        assert_eq!(topology["result"]["isError"], json!(false));
        let entities = topology["result"]["structuredContent"]["entities"]
            .as_array()
            .context("graph topology entities must be an array")?;
        assert_eq!(entities.len(), 2);
        assert_eq!(entities[0]["entityId"], json!(seeded.top_entity_id));
        assert_eq!(entities[1]["entityId"], json!(seeded.second_entity_id));
        let relations = topology["result"]["structuredContent"]["relations"]
            .as_array()
            .context("graph topology relations must be an array")?;
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0]["relationId"], json!(seeded.top_relation_id));
        let links = topology["result"]["structuredContent"]["documentLinks"]
            .as_array()
            .context("graph topology links must be an array")?;
        assert!(!links.is_empty());
        let visible_document_ids =
            [seeded.visible_document_id, seeded.secondary_visible_document_id]
                .into_iter()
                .map(|id| json!(id))
                .collect::<Vec<_>>();
        assert!(links.iter().all(|row| visible_document_ids.contains(&row["documentId"])));
        assert!(
            links.iter().all(|row| row["targetNodeId"] != json!(seeded.hidden_entity_id)),
            "hidden target should not leak into the truncated subgraph"
        );
        let documents = topology["result"]["structuredContent"]["documents"]
            .as_array()
            .context("graph topology documents must be an array")?;
        assert_eq!(documents.len(), 2);
        assert_eq!(documents[0]["documentId"], json!(seeded.visible_document_id));
        assert_eq!(documents[1]["documentId"], json!(seeded.secondary_visible_document_id));
        let linked_document_ids = links
            .iter()
            .filter_map(|row| row["documentId"].as_str().map(ToString::to_string))
            .collect::<std::collections::BTreeSet<_>>();
        let topology_document_ids = documents
            .iter()
            .filter_map(|row| row["documentId"].as_str().map(ToString::to_string))
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(linked_document_ids, topology_document_ids);
        assert_eq!(
            topology["result"]["structuredContent"]["truncation"]["totalEntities"],
            json!(4)
        );
        assert_eq!(
            topology["result"]["structuredContent"]["truncation"]["totalRelations"],
            json!(3)
        );
        assert_eq!(
            topology["result"]["structuredContent"]["truncation"]["entitiesTruncated"],
            json!(true)
        );
        assert_eq!(
            topology["result"]["structuredContent"]["truncation"]["relationsTruncated"],
            json!(true)
        );

        let full_topology = fixture
            .mcp_call(
                &token,
                "tools/call",
                json!({
                    "name": "get_graph_topology",
                    "arguments": {
                        "library": fixture.library_ref.clone(),
                        "limit": 10,
                    },
                }),
            )
            .await?;
        assert_eq!(full_topology["result"]["isError"], json!(false));
        let full = &full_topology["result"]["structuredContent"];
        assert_eq!(full["entities"].as_array().context("entities must be an array")?.len(), 4);
        assert_eq!(full["relations"].as_array().context("relations must be an array")?.len(), 3);
        assert_eq!(full["truncation"]["totalEntities"], json!(4));
        assert_eq!(full["truncation"]["totalRelations"], json!(3));
        assert_eq!(full["truncation"]["entitiesTruncated"], json!(false));
        assert_eq!(full["truncation"]["relationsTruncated"], json!(false));

        let list_relations = fixture
            .mcp_call(
                &token,
                "tools/call",
                json!({
                    "name": "list_relations",
                    "arguments": {
                        "library": fixture.library_ref.clone(),
                        "limit": 2,
                    },
                }),
            )
            .await?;
        assert_eq!(list_relations["result"]["isError"], json!(false));
        let relation_rows = list_relations["result"]["structuredContent"]["relations"]
            .as_array()
            .context("list_relations content must be an array")?;
        assert_eq!(relation_rows.len(), 2);
        assert_eq!(relation_rows[0]["relationId"], json!(seeded.top_relation_id));
        assert_eq!(relation_rows[1]["relationId"], json!(seeded.second_relation_id));
        assert_eq!(relation_rows[0]["sourceLabel"], json!("Orion"));
        assert_eq!(relation_rows[0]["targetLabel"], json!("Atlas"));
        assert!(relation_rows.iter().all(|row| row["sourceLabel"] != json!("unknown")));
        assert!(relation_rows.iter().all(|row| row["targetLabel"] != json!("unknown")));

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres and redis services"]
async fn upload_status_and_grounded_search_read_share_authoritative_knowledge_truth() -> Result<()>
{
    let mut fixture = McpKnowledgeFixture::create().await?;
    fixture.configure_ingest_ai().await?;
    let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
    let worker_handle = worker::spawn_ingestion_worker(fixture.state.clone(), shutdown_rx);

    let result = async {
        let token = fixture
            .mint_token_with_grants(
                "write-token",
                &[GrantSpec {
                    resource_kind: "library",
                    resource_id: fixture.library_id,
                    permission_kind: PERMISSION_LIBRARY_WRITE,
                }],
            )
            .await?;

        let upload = fixture
            .diagnostics_mcp_call(
                &token,
                "tools/call",
                json!({
                    "name": "create_documents",
                    "arguments": {
                        "library": fixture.library_ref.clone(),
                        "documents": [{
                            "fileName": "mcp-knowledge-upload.txt",
                            "mimeType": "text/plain",
                            "title": "Upload Proof",
                            "contentBase64": BASE64_STANDARD.encode("Shared async operation proof for MCP knowledge tests."),
                        }],
                    },
                }),
            )
            .await?;
        assert_eq!(upload["result"]["isError"], json!(false), "upload response: {upload:#}");
        let receipt = &upload["result"]["structuredContent"]["receipts"][0];
        assert_eq!(receipt["operationKind"], json!("upload"));
        assert!(matches!(
            receipt["status"].as_str(),
            Some("accepted" | "processing" | "ready")
        ));
        let receipt_document_id: Uuid =
            serde_json::from_value(receipt["documentId"].clone()).context("missing document id")?;
        assert!(receipt.get("runtimeTrackingId").is_none());
        // `operationId` is the authoritative async-operation id (renamed from
        // `receiptId` — plan §6.3/§6.4 convergence), pollable through
        // `get_operation`, the same authoritative store `GET
        // /v1/ops/operations/{operationId}` reads.
        let operation_id: Uuid =
            serde_json::from_value(receipt["operationId"].clone()).context("missing operation id")?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let status = loop {
            let status = fixture
                .diagnostics_mcp_call(
                    &token,
                    "tools/call",
                    json!({
                        "name": "get_operation",
                        "arguments": {
                            "operationId": operation_id,
                        },
                    }),
                )
                .await?;
            assert_eq!(status["result"]["isError"], json!(false), "status response: {status:#}");
            match status["result"]["structuredContent"]["status"].as_str() {
                Some("ready") => break status,
                Some("failed" | "canceled") => {
                    anyhow::bail!("MCP upload terminated before it became readable: {status:#}");
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    anyhow::bail!("timed out waiting for MCP upload operation: {status:#}");
                }
                _ => sleep(Duration::from_millis(100)).await,
            }
        };
        // `get_operation` reads the authoritative `OpsAsyncOperation` row
        // (flattened), not a content-mutation-specific receipt, so it no
        // longer carries a `documentId` field — only the mutation receipt
        // itself (`receipt`, above) does.
        assert_eq!(status["result"]["structuredContent"]["id"], json!(operation_id));
        assert!(matches!(
            status["result"]["structuredContent"]["status"].as_str(),
            Some("accepted" | "processing" | "ready")
        ));

        let uploaded_read = fixture
            .mcp_call(
                &token,
                "tools/call",
                json!({
                    "name": "read_document",
                    "arguments": {
                        "documentId": receipt_document_id,
                        "mode": "full",
                        "includeReferences": true,
                    },
                }),
            )
            .await?;
        assert_eq!(uploaded_read["result"]["isError"], json!(false));
        assert_eq!(
            uploaded_read["result"]["structuredContent"]["documentId"],
            json!(receipt_document_id)
        );
        assert_eq!(uploaded_read["result"]["structuredContent"]["libraryId"], json!(fixture.library_id));
        assert_eq!(uploaded_read["result"]["structuredContent"]["workspaceId"], json!(fixture.workspace_id));
        assert_eq!(uploaded_read["result"]["structuredContent"]["readabilityState"], json!("readable"));
        let readable_revision_id =
            uploaded_read["result"]["structuredContent"]["latestRevisionId"].clone();
        assert!(readable_revision_id.is_string());
        let current_text = uploaded_read["result"]["structuredContent"]["content"]
            .as_str()
            .context("uploaded read must include prepared text")?;
        assert!(current_text.contains("Shared async operation proof for MCP knowledge tests."));
        let uploaded_chunk_refs = uploaded_read["result"]["structuredContent"]["chunkReferences"]
            .as_array()
            .context("uploaded read chunk references must be an array")?;
        assert!(!uploaded_chunk_refs.is_empty());

        let mut uploaded_search = json!({});
        let mut uploaded_hit = None;
        // Operation readiness publishes text first. Start semantic lookup only
        // after enrichment, so the inventory and generation see the same commit.
        let postgres = &fixture.state.persistence.postgres;
        let revision_id: Uuid = serde_json::from_value(readable_revision_id.clone())?;
        for _attempt in 0..60 {
            let enriched: bool = sqlx::query_scalar(
                "select exists (select 1 from content_current_revision
                 where document_id = $1 and revision_id = $2 and vector_state = 'ready'
                   and graph_state in ('ready', 'graph_degraded'))",
            )
            .bind(receipt_document_id)
            .bind(revision_id)
            .fetch_one(postgres)
            .await?;
            if !enriched {
                sleep(Duration::from_millis(250)).await;
                continue;
            }
            let response = fixture
                .mcp_call(
                    &token,
                    "tools/call",
                    json!({
                        "name": "search_documents",
                        "arguments": {
                            "query": "Shared async operation proof",
                            "libraries": [fixture.library_ref.clone()],
                            "limit": 5,
                            "includeReferences": true,
                        },
                    }),
                )
                .await?;
            // Search can be transiently degraded while its projection catches up.
            if response["result"]["isError"] == json!(true)
                && response["result"]["structuredContent"]["errorKind"] == json!("retrieval_degraded")
            {
                uploaded_search = response;
                sleep(Duration::from_millis(250)).await;
                continue;
            }
            assert_eq!(
                response["result"]["isError"],
                json!(false),
                "unexpected search response: {response:#}"
            );
            let uploaded_hits = response["result"]["structuredContent"]["hits"]
                .as_array()
                .context("uploaded search hits must be an array")?;
            uploaded_hit = uploaded_hits
                .iter()
                .find(|hit| hit["documentId"] == json!(receipt_document_id))
                .cloned();
            uploaded_search = response;
            if uploaded_hit.is_some() {
                break;
            }
            sleep(Duration::from_millis(250)).await;
        }
        assert_eq!(
            uploaded_search["result"]["isError"],
            json!(false),
            "settled search response: {uploaded_search:#}"
        );
        let uploaded_hit = uploaded_hit.context(
            "uploaded search hit must include the uploaded document after search-view catch-up",
        )?;
        assert_eq!(uploaded_hit["libraryId"], json!(fixture.library_id));
        assert_eq!(uploaded_hit["workspaceId"], json!(fixture.workspace_id));
        assert_eq!(uploaded_hit["readabilityState"], json!("readable"));
        assert_eq!(uploaded_hit["latestRevisionId"], readable_revision_id);
        assert!(
            uploaded_hit["excerpt"]
                .as_str()
                .is_some_and(|excerpt| excerpt.contains("Shared async operation proof")),
            "uploaded search excerpt must be anchored to the matching body: {uploaded_hit:#}",
        );
        let uploaded_hit_chunk_refs = uploaded_hit["chunkReferences"]
            .as_array()
            .context("uploaded search chunk references must be an array")?;
        assert!(!uploaded_hit_chunk_refs.is_empty());

        let check_navigation_hit = |hit: &Value, matched_metadata: &str| -> Result<()> {
            assert_eq!(hit["libraryId"], json!(fixture.library_id));
            assert_eq!(hit["workspaceId"], json!(fixture.workspace_id));
            assert_eq!(hit["readabilityState"], json!("readable"));
            assert_eq!(hit["latestRevisionId"], readable_revision_id);
            let excerpt = hit["excerpt"].as_str().context("missing search excerpt")?;
            match hit["excerptKind"].as_str() {
                Some("metadata") => {
                    assert!(excerpt.contains(matched_metadata));
                    assert!(hit["excerptStartOffset"].is_null());
                    assert!(hit["excerptEndOffset"].is_null());
                }
                Some("document_content") => {
                    let start = usize::try_from(
                        hit["excerptStartOffset"].as_u64().context("missing excerpt start")?,
                    )?;
                    let end = usize::try_from(
                        hit["excerptEndOffset"].as_u64().context("missing excerpt end")?,
                    )?;
                    assert!(start < end && end <= current_text.chars().count());
                    let exact: String = current_text.chars().skip(start).take(end - start).collect();
                    assert_eq!(excerpt, exact);
                }
                other => anyhow::bail!("unexpected search excerpt kind: {other:?}"),
            }
            Ok(())
        };

        let mut filename_search = json!({});
        let mut filename_hit = None;
        for _attempt in 0..20 {
            filename_search = fixture
                .mcp_call(
                    &token,
                    "tools/call",
                    json!({
                        "name": "search_documents",
                        "arguments": {
                            "query": "mcp-knowledge-upload.txt",
                            "libraries": [fixture.library_ref.clone()],
                            "limit": 5,
                        },
                    }),
                )
                .await?;
            assert_eq!(filename_search["result"]["isError"], json!(false));
            let filename_hits = filename_search["result"]["structuredContent"]["hits"]
                .as_array()
                .context("filename search hits must be an array")?;
            filename_hit =
                filename_hits.iter().find(|hit| hit["documentId"] == json!(receipt_document_id));
            if filename_hit.is_some() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        let filename_hit = filename_hit
            .context("metadata filename search must include the uploaded document")?;
        check_navigation_hit(filename_hit, "mcp-knowledge-upload.txt")?;

        let mut title_search = json!({});
        let mut title_hit = None;
        for _attempt in 0..20 {
            title_search = fixture
                .mcp_call(
                    &token,
                    "tools/call",
                    json!({
                        "name": "search_documents",
                        "arguments": {
                            "query": "Upload Proof",
                            "libraries": [fixture.library_ref.clone()],
                            "limit": 5,
                        },
                    }),
                )
                .await?;
            assert_eq!(title_search["result"]["isError"], json!(false));
            let title_hits = title_search["result"]["structuredContent"]["hits"]
                .as_array()
                .context("title search hits must be an array")?;
            title_hit = title_hits.iter().find(|hit| hit["documentId"] == json!(receipt_document_id));
            if title_hit.is_some() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        let title_hit =
            title_hit.context("metadata title search must include the uploaded document")?;
        check_navigation_hit(title_hit, "Upload Proof")?;

        let chunk_id: Uuid = serde_json::from_value(uploaded_hit_chunk_refs[0]["chunkId"].clone())?;
        assert!(uploaded_chunk_refs.iter().any(|reference| reference["chunkId"] == json!(chunk_id)));
        let nodes = fixture.create_graph_nodes(7).await?;
        let edges = fixture.create_graph_edges(7, &nodes).await?;
        sqlx::query(
            "update runtime_graph_node set node_type = 'document', document_id = $2,
             canonical_key = 'document:' || $2::uuid::text where id = $1",
        )
        .bind(nodes.hidden)
        .bind(receipt_document_id)
        .execute(postgres)
        .await?;
        let foreign = fixture.insert_graph_document("mcp-foreign-evidence", "Foreign evidence").await?;
        let foreign_revision: Uuid = sqlx::query_scalar(
            "select revision_id from content_current_revision where document_id = $1",
        )
        .bind(foreign.document_id)
        .fetch_one(postgres)
        .await?;
        let mut runtime_evidence_ids = Vec::new();
        for (kind, target, document, revision, chunk, key) in [
            ("node", nodes.hidden, receipt_document_id, revision_id, Some(chunk_id), "document"),
            ("edge", edges.hidden, receipt_document_id, revision_id, Some(chunk_id), "mentions"),
            ("node", nodes.top, receipt_document_id, revision_id, Some(chunk_id), "node-1"),
            ("node", nodes.top, receipt_document_id, revision_id, Some(chunk_id), "node-2"),
            ("edge", edges.top, receipt_document_id, revision_id, Some(chunk_id), "edge-1"),
            ("edge", edges.top, receipt_document_id, revision_id, Some(chunk_id), "edge-2"),
            ("node", nodes.second, foreign.document_id, foreign_revision, None, "foreign-node"),
            ("edge", edges.second, foreign.document_id, foreign_revision, None, "foreign-edge"),
        ] {
            let evidence = repositories::create_runtime_graph_evidence(
                postgres,
                repositories::CreateRuntimeGraphEvidenceInput {
                    library_id: fixture.library_id,
                    target_kind: kind,
                    target_id: target,
                    document_id: Some(document),
                    revision_id: Some(revision),
                    activated_by_attempt_id: None,
                    chunk_id: chunk,
                    source_file_name: None,
                    page_ref: None,
                    evidence_text: "MCP graph reference evidence",
                    confidence_score: Some(0.9),
                    evidence_context_key: key,
                },
            )
            .await?;
            if document == receipt_document_id {
                runtime_evidence_ids.push(evidence.id);
            }
        }
        fixture.upsert_graph_snapshot(7).await?;
        let auxiliary_counts: (i64, i64) = sqlx::query_as(
            "select (select count(*) from knowledge_chunk_entity_mention),
                    (select count(*) from knowledge_evidence_relation_support)",
        )
        .fetch_one(postgres)
        .await?;
        assert_eq!(auxiliary_counts, (0, 0));
        let check_references = |views: Vec<Value>, entities: &[Uuid], relations: &[Uuid]| {
            for view in views {
                for (field, id_field, expected) in [
                    ("entityReferences", "entityId", entities),
                    ("relationReferences", "relationId", relations),
                ] {
                    let ids: Vec<Value> = view[field]
                        .as_array()
                        .map(|items| items.iter().map(|item| item[id_field].clone()).collect())
                        .unwrap_or_default();
                    assert_eq!(ids, expected.iter().map(|id| json!(id)).collect::<Vec<_>>(), "{view:#}");
                }
            }
        };
        let active_views = fixture.document_reference_views(&token, receipt_document_id, true).await?;
        let check_evidence = |views: &[Value]| -> Result<()> {
            for view in views {
                let evidence = view["evidenceReferences"].as_array().context("missing evidence references")?;
                for id in &runtime_evidence_ids {
                    assert!(evidence.iter().any(|reference| reference["evidenceId"] == json!(id)));
                }
            }
            Ok(())
        };
        check_evidence(&active_views)?;
        check_references(active_views, &[nodes.top], &[edges.top]);
        check_references(
            fixture.document_reference_views(&token, receipt_document_id, false).await?,
            &[],
            &[],
        );
        // Republish the same version between document hydration and the final
        // read, first for read_document, then for search_documents.
        let cache = &fixture.state.runtime_graph_projection_cache;
        let first = cache.pause_next_graph_read(fixture.library_id).await;
        let republish = async {
            let mut gate = Some(first);
            for (from, to) in [(nodes.top, nodes.third), (nodes.third, nodes.top)] {
                let (reached, release) = gate.take().context("missing graph read gate")?;
                tokio::time::timeout(Duration::from_secs(10), reached).await??;
                let moved = sqlx::query(
                    "update runtime_graph_evidence set target_id = $1
                     where target_kind = 'node' and target_id = $2 and revision_id = $3",
                )
                .bind(to)
                .bind(from)
                .bind(revision_id)
                .execute(postgres)
                .await?;
                assert_eq!(moved.rows_affected(), 2);
                sqlx::query(
                    "update knowledge_revision set graph_state = 'ready', graph_ready_at = now(),
                         vector_state = case when $2 then 'failed' else 'ready' end,
                         vector_ready_at = case when $2 then null else now() end
                     where revision_id = $1",
                )
                .bind(revision_id)
                .bind(to == nodes.third)
                .execute(postgres)
                .await?;
                let now = ironrag_contracts::Timestamp::now();
                let facts = (0..17)
                    .map(|index| {
                        let value = format!("/{to}/{index}");
                        KnowledgeTechnicalFactRow {
                            fact_id: Uuid::now_v7(),
                            workspace_id: fixture.workspace_id,
                            library_id: fixture.library_id,
                            document_id: receipt_document_id,
                            revision_id,
                            fact_kind: "endpoint_path".into(),
                            normalized_value_text: value.clone(),
                            normalized_value_exact: value.clone(),
                            normalized_value_json: json!(value),
                            display_value: value,
                            qualifiers_json: json!({}),
                            support_block_ids: vec![],
                            support_chunk_ids: if index == 0 { vec![chunk_id] } else { vec![] },
                            confidence: Some(f64::from(index) / 16.0),
                            extraction_kind: "parser_first".into(),
                            conflict_group_id: None,
                            created_at: now,
                            updated_at: now,
                        }
                    })
                    .collect::<Vec<_>>();
                fixture.state.document_store.replace_technical_facts(revision_id, &facts).await?;
                sqlx::query("update knowledge_chunk set chunk_index = $2 where chunk_id = $1")
                    .bind(chunk_id)
                    .bind(if to == nodes.third { 7 } else { 0 })
                    .execute(postgres)
                    .await?;
                fixture.upsert_graph_snapshot(7).await?;
                if to == nodes.third {
                    gate = Some(cache.pause_next_graph_read(fixture.library_id).await);
                }
                release.send(()).map_err(|()| anyhow!("graph reader dropped"))?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let (mut views, ()) = tokio::try_join!(
            fixture.document_reference_views(&token, receipt_document_id, true),
            republish,
        )?;
        check_evidence(&views)?;
        for (view, target, limit) in [(&views[0], nodes.third, 16), (&views[1], nodes.top, 8)] {
            let facts = view["technicalFactReferences"].as_array().context("missing current facts")?;
            assert_eq!(facts.len(), limit);
            assert_eq!(facts[0]["canonicalValue"], format!("/{target}/0"));
            assert_eq!(facts[0]["inclusionReason"], "chunk_supported_fact");
            assert_eq!(facts[0]["score"], 0.0);
            assert_eq!(facts[1]["canonicalValue"], format!("/{target}/16"));
            assert_eq!(facts[1]["inclusionReason"], "revision_fact");
            assert_eq!(facts[limit - 1]["rank"], limit);
        }
        assert!(views[0]["chunkReferences"].as_array().context("missing current chunks")?
            .iter().any(|chunk| chunk["chunkId"] == json!(chunk_id) && chunk["rank"] == 8));
        assert_eq!(views[0]["readinessKind"], "readable");
        assert_eq!(views[0]["graphCoverageKind"], "empty");
        assert_eq!(views[0]["statusReason"], "document text is readable, but vector indexing failed");
        assert_eq!(views[1]["readinessKind"], "graph_ready");
        assert_eq!(views[1]["graphCoverageKind"], "graph_ready");
        assert!(views[1].get("statusReason").is_none());
        check_references(vec![views.remove(0)], &[nodes.third], &[]);
        check_references(views, &[nodes.top], &[edges.top]);
        for view in fixture.document_reference_views(&token, receipt_document_id, false).await? {
            for field in ["technicalFactReferences", "chunkReferences", "statusReason"] {
                assert!(view.get(field).is_none(), "{field} should be absent");
            }
        }
        sqlx::query("update runtime_graph_snapshot set graph_status = 'stale' where library_id = $1")
            .bind(fixture.library_id)
            .execute(postgres)
            .await?;
        let stale_views = fixture.document_reference_views(&token, receipt_document_id, true).await?;
        check_evidence(&stale_views)?;
        check_references(stale_views, &[], &[]);
        fixture.upsert_graph_snapshot(7).await?;
        // Only the opposite endpoint has lost its current evidence.
        let replacement: Uuid = sqlx::query_scalar(
            "insert into content_revision (
                document_id, workspace_id, library_id, revision_number, parent_revision_id,
                content_source_kind, checksum, mime_type, byte_size, title, admission_identity
             ) select document_id, workspace_id, library_id, revision_number + 1, id,
                      content_source_kind, checksum, mime_type, byte_size, title, admission_identity
               from content_revision where id = $1 returning id",
        )
        .bind(foreign_revision)
        .fetch_one(postgres)
        .await?;
        crate::content_lifecycle_support::seed_readable_revision_projection(
            postgres, foreign.document_id, replacement, "mcp-foreign-evidence.md",
        )
        .await?;
        check_references(
            fixture.document_reference_views(&token, receipt_document_id, true).await?,
            &[nodes.top],
            &[],
        );
        sqlx::query("update runtime_graph_snapshot set projection_version = 8 where library_id = $1")
            .bind(fixture.library_id)
            .execute(postgres)
            .await?;
        let inactive_views = fixture.document_reference_views(&token, receipt_document_id, true).await?;
        check_evidence(&inactive_views)?;
        check_references(inactive_views, &[], &[]);

        let (reached, release) = cache.pause_next_graph_read(fixture.library_id).await;
        let remove_match = async {
            tokio::time::timeout(Duration::from_secs(10), reached).await??;
            let removed = sqlx::query("delete from knowledge_chunk where chunk_id = $1")
                .bind(chunk_id)
                .execute(postgres)
                .await?;
            assert_eq!(removed.rows_affected(), 1);
            release.send(()).map_err(|()| anyhow!("search reader dropped"))
        };
        let (hit, ()) = tokio::try_join!(
            fixture.search_reference_view(&token, receipt_document_id, true),
            remove_match,
        )?;
        assert_eq!(hit["latestRevisionId"], readable_revision_id);
        assert!(hit["chunkReferences"].as_array().is_none_or(|chunks|
            chunks.iter().all(|chunk| chunk["chunkId"] != json!(chunk_id))));
        assert_eq!(hit["technicalFactReferences"][0]["inclusionReason"], "revision_fact");
        // The fact still has a support ID, but it no longer matches a returned chunk.
        assert_eq!(hit["technicalFactReferences"][0]["canonicalValue"], format!("/{}/0", nodes.top));
        assert!(hit.get("evidenceReferences").is_none());
        assert!(hit.get("statusReason").is_none());
        for include in [false, true] {
            let read = fixture.read_reference_view(&token, receipt_document_id, include).await?;
            assert_eq!(read["readinessKind"], "graph_ready");
            assert!(read.get("statusReason").is_none());
            assert_eq!(read.get("technicalFactReferences").is_some(), include);
        }
        fixture.state.document_store.replace_technical_facts(revision_id, &[]).await?;
        for include in [false, true] {
            let read = fixture.read_reference_view(&token, receipt_document_id, include).await?;
            assert!(read.get("technicalFactReferences").is_none());
            assert_eq!(read["statusReason"],
                "document text is readable, but normalized technical facts and graph evidence are not available yet");
        }

        Ok(())
    }
    .await;

    let _ = shutdown_tx.send(());
    let worker_result = match tokio::time::timeout(Duration::from_secs(5), worker_handle).await {
        Ok(join_result) => join_result.context("MCP ingestion worker task failed"),
        Err(error) => Err(anyhow!(error).context("timed out stopping MCP ingestion worker")),
    };
    let cleanup_result = fixture.cleanup().await;
    result?;
    worker_result?;
    cleanup_result
}
