use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::*;
use ironrag_backend::{
    domains::agent_runtime::RuntimeSurfaceKind,
    integrations::provider_admission::FinancialDispatchAdmission,
    shared::{
        provider_http::{
            ProviderDispatchRefusal, ProviderSurface, send_provider_http_request,
            test_runtime_binding_authority, with_test_dispatch_caller,
        },
        provider_send::{ProviderSendScope, with_provider_send},
    },
};

#[derive(Debug)]
struct Observation {
    accepted: usize,
    exhausted: usize,
    other: Vec<String>,
    posts: usize,
    ledger_before: i64,
    ledger_after: i64,
    global_delta: u64,
    model_delta: u64,
}

async fn exercise(runtime_surface: RuntimeSurfaceKind, embedding: bool) -> Result<Observation> {
    let fixture = BillingRollupsFixture::create_with_max_connections(8).await?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let posts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&posts);
    let app = axum::Router::new().route(
        "/v1/{*path}",
        axum::routing::post(move || {
            let counter = Arc::clone(&counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                axum::Json(serde_json::json!({"synthetic": true}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let result = async {
        let db = &fixture.state.persistence.postgres;
        let catalog = create_synthetic_disjoint_pricing_catalog(db).await?;
        // Seed the lineage that the authenticated runtime must persist before sending.
        sqlx::query("update runtime_execution set surface_kind=$2::surface_kind where id=$1")
            .bind(fixture.query_runtime_execution_id)
            .bind(runtime_surface.as_str())
            .execute(db)
            .await?;
        let conversation_id: Uuid =
            sqlx::query_scalar("select conversation_id from query_execution where id=$1")
                .bind(fixture.query_execution_id)
                .fetch_one(db)
                .await?;
        let mut children = Vec::new();
        let racing_children = if runtime_surface == RuntimeSurfaceKind::Mcp { 1 } else { 2 };
        for _ in 0..racing_children {
            let execution_id = Uuid::now_v7();
            let runtime_id = Uuid::now_v7();
            runtime_repository::create_runtime_execution(
                db,
                &runtime_repository::NewRuntimeExecution {
                    id: runtime_id,
                    owner_kind: RuntimeExecutionOwnerKind::QueryExecution.as_str(),
                    owner_id: execution_id,
                    task_kind: RuntimeTaskKind::QueryAnswer.as_str(),
                    surface_kind: runtime_surface.as_str(),
                    contract_name: "query_answer",
                    contract_version: "1",
                    lifecycle_state: RuntimeLifecycleState::Running.as_str(),
                    active_stage: None,
                    turn_budget: 4,
                    turn_count: 1,
                    parallel_action_limit: 1,
                    failure_code: None,
                    failure_summary_redacted: None,
                    parent_execution_id: Some(fixture.query_runtime_execution_id),
                },
            )
            .await?;
            query_repository::create_execution(
                db,
                &query_repository::NewQueryExecution {
                    execution_id,
                    context_bundle_id: Uuid::now_v7(),
                    workspace_id: fixture.workspace_id,
                    library_id: fixture.library_id,
                    conversation_id,
                    request_turn_id: None,
                    response_turn_id: None,
                    binding_id: None,
                    runtime_execution_id: runtime_id,
                    query_text: "synthetic child",
                    failure_code: None,
                },
            )
            .await?;
            children.push((execution_id, runtime_id));
        }
        let owners = std::iter::once((fixture.query_execution_id, fixture.query_runtime_execution_id))
            .chain(children.iter().copied())
            .collect::<Vec<_>>();
        for (kind, count) in [("query_answer", 7), ("query_embedding", 3)] {
            for i in 0..count {
                let (owner, runtime) = owners[i % owners.len()];
                write_provider_call(
                    &fixture,
                    Uuid::now_v7(),
                    TestProviderCall {
                        owning_execution_kind: "query_execution",
                        owning_execution_id: owner,
                        runtime_execution_id: Some(runtime),
                        runtime_task_kind: Some(RuntimeTaskKind::QueryAnswer.as_str()),
                        provider_catalog_id: catalog.provider_catalog_id,
                        model_catalog_id: catalog.model_catalog_id,
                        call_kind: kind,
                    },
                )
                .await?;
            }
        }
        let (kind, surface, path, body, envelope) = if embedding {
            (
                "query_embedding",
                ProviderSurface::Embeddings,
                "/v1/embeddings",
                serde_json::json!({"model": catalog.model_name, "input": ["synthetic"]}),
                FinancialRequestEnvelope::Embeddings {
                    max_inputs: 4,
                    max_input_bytes_each: 1024,
                    max_input_bytes_total: 4096,
                    max_input_tokens: 100_000,
                },
            )
        } else {
            (
                "query_answer",
                ProviderSurface::Chat,
                "/v1/chat/completions",
                serde_json::json!({
                    "model": catalog.model_name,
                    "messages": [{"role": "user", "content": "synthetic"}],
                    "service_tier": "default", "n": 1, "max_completion_tokens": 16
                }),
                FinancialRequestEnvelope::Chat {
                    allowed_service_tiers: vec!["default".to_string()],
                    max_input_bytes: 4096,
                    max_output_tokens: 1024,
                    max_input_tokens: 100_000,
                    media: None,
                },
            )
        };
        let endpoint = format!("{base_url}{path}");
        let (caller, admitted_caller) = match runtime_surface {
            RuntimeSurfaceKind::Ui => {
                let session_id = Uuid::now_v7();
                (DispatchCaller::IamSession(session_id), AdmittedCaller::IamSession { session_id })
            }
            RuntimeSurfaceKind::Mcp => {
                let fingerprint = [0x5a; 32];
                (
                    DispatchCaller::McpSession(fingerprint),
                    AdmittedCaller::McpSession { fingerprint_hex: hex::encode(fingerprint) },
                )
            }
            _ => anyhow::bail!("unsupported test surface"),
        };
        let mut grant = FinancialAdmission {
            version: 1,
            provider_id: catalog.provider_catalog_id,
            scope_id: Uuid::now_v7(),
            policy_fingerprint: String::new(),
            cutoff: ironrag_contracts::Timestamp::now() + time::SignedDuration::hours(1),
            state: FinancialAdmissionState::Active,
            grant_microusd: 20,
            global_limit: 2,
            global_consumed: 0,
            models: BTreeMap::from([(
                catalog.model_name.clone(),
                FinancialModelAllowance {
                    endpoint: endpoint.clone(),
                    envelope,
                    attempt_microusd: 10,
                    limit: 2,
                    consumed: 0,
                },
            )]),
            caller_binding: Some(CallerBinding {
                format_version: CALLER_BINDING_FORMAT_VERSION,
                generation: 1,
                callers: vec![admitted_caller],
            }),
            history: Vec::new(),
        };
        grant.policy_fingerprint = grant.immutable_fingerprint()?;
        let required = RequiredFinancialScope {
            provider_id: grant.provider_id,
            scope_id: grant.scope_id,
            policy_fingerprint: grant.policy_fingerprint.clone(),
        };
        sqlx::query(
            "update ai_provider_catalog set capability_flags_json = \
             jsonb_set(capability_flags_json, '{financialAdmission}', $2::jsonb, true) where id=$1",
        )
        .bind(catalog.provider_catalog_id)
        .bind(serde_json::to_value(&grant)?)
        .execute(db)
        .await?;
        let authority = test_runtime_binding_authority(
            catalog.provider_kind.clone(),
            catalog.provider_catalog_id,
            catalog.model_name.clone(),
            base_url,
        );
        let context =
            with_test_dispatch_caller(caller, async { authority.attest(surface, None) }).await;
        let admission = FinancialDispatchAdmission::new(db.clone(), Some(required), true);
        let client = reqwest::Client::builder().no_proxy().build()?;
        let ledger_count = || async {
            sqlx::query_scalar::<_, i64>(
                "select count(*) from billing_provider_call where owning_execution_id = any($1) \
                 and call_kind=$2",
            )
            .bind(owners.iter().map(|(owner, _)| *owner).collect::<Vec<_>>())
            .bind(kind)
            .fetch_one(db)
            .await
        };
        let ledger_before = ledger_count().await?;
        let dispatch = |owner_kind: &str, owner: Uuid, runtime: Option<Uuid>| {
            let mut attribution =
                send_attribution(&fixture, catalog.provider_catalog_id, catalog.model_catalog_id);
            attribution.owning_execution_kind = owner_kind.to_string();
            attribution.owning_execution_id = owner;
            attribution.runtime_execution_id = runtime;
            attribution.runtime_task_kind = runtime.map(|_| RuntimeTaskKind::QueryAnswer.as_str());
            attribution.call_kind = kind.to_string();
            let scope = ProviderSendScope::new(attribution, Uuid::now_v7());
            let context = &context;
            let admission = &admission;
            let client = &client;
            let endpoint = &endpoint;
            let body = &body;
            async move {
                with_test_dispatch_caller(
                    caller,
                    with_provider_send(scope, async {
                        match send_provider_http_request(
                            client.post(endpoint).json(body),
                            context,
                            admission,
                            kind,
                        )
                        .await
                        {
                            Ok(send) => {
                                let (_response, mut permit) = send.into_parts();
                                permit.complete_send();
                                Ok(())
                            }
                            Err(error) => Err(error),
                        }
                    }),
                )
                .await
            }
        };
        let send = |(owner, runtime): (Uuid, Uuid)| dispatch("query_execution", owner, Some(runtime));
        if runtime_surface == RuntimeSurfaceKind::Mcp {
            let denied = send(children[0]).await.expect_err("MCP child without admission");
            assert_eq!(denied.refusal(), Some(&ProviderDispatchRefusal::Attribution));
            assert_eq!(posts.load(Ordering::SeqCst), 0);
            assert_eq!(ledger_count().await?, ledger_before);
            sqlx::query(
                "insert into runtime_policy_decision
                 (id, runtime_execution_id, target_kind, decision_kind, reason_code, reason_summary_redacted)
                 values ($1, $2, 'tool_request', 'allow', 'mcp_repair_consumed', 'Synthetic admission')",
            )
            .bind(children[0].0)
            .bind(fixture.query_runtime_execution_id)
            .execute(db)
            .await?;
        }
        if !embedding {
            let denied = dispatch("ingest_attempt", fixture.ingest_attempt_id, None)
                .await
                .expect_err("interactive grant cannot pay for a non-query owner");
            assert_eq!(denied.refusal(), Some(&ProviderDispatchRefusal::Attribution));
            assert_eq!(posts.load(Ordering::SeqCst), 0);
            assert_eq!(count_provider_calls(db, "ingest_attempt", fixture.ingest_attempt_id).await?, 0);
            let (_, child_runtime) = children[0];
            let set_parent = |parent| {
                sqlx::query("update runtime_execution set parent_execution_id=$1 where id=$2")
                    .bind(parent)
                    .bind(child_runtime)
                    .execute(db)
            };
            set_parent(fixture.query_rerank_runtime_execution_id).await?;
            let denied =
                send(children[0]).await.expect_err("a non-answer root must not admit a send");
            assert_eq!(denied.refusal(), Some(&ProviderDispatchRefusal::Attribution));
            assert_eq!(posts.load(Ordering::SeqCst), 0);
            assert_eq!(ledger_count().await?, ledger_before);
            set_parent(fixture.query_runtime_execution_id).await?;
            let other_surface = match runtime_surface {
                RuntimeSurfaceKind::Ui => RuntimeSurfaceKind::Mcp,
                _ => RuntimeSurfaceKind::Ui,
            };
            sqlx::query("update runtime_execution set surface_kind=$2::surface_kind where id=$1")
                .bind(fixture.query_runtime_execution_id)
                .bind(other_surface.as_str())
                .execute(db)
                .await?;
            let denied =
                send(children[0]).await.expect_err("a foreign-surface root must not admit a send");
            assert_eq!(denied.refusal(), Some(&ProviderDispatchRefusal::Attribution));
            assert_eq!(posts.load(Ordering::SeqCst), 0);
            assert_eq!(ledger_count().await?, ledger_before);
            sqlx::query("update runtime_execution set surface_kind=$2::surface_kind where id=$1")
                .bind(fixture.query_runtime_execution_id)
                .bind(runtime_surface.as_str())
                .execute(db)
                .await?;
        }
        let barrier = tokio::sync::Barrier::new(2);
        let attempt = |child| {
            let barrier = &barrier;
            let send = &send;
            async move {
                barrier.wait().await;
                send(child).await
            }
        };
        let second_owner = children.last().copied().context("missing child")?;
        let (first, second) = tokio::join!(attempt(children[0]), attempt(second_owner));
        let mut observation = Observation {
            accepted: 0,
            exhausted: 0,
            other: Vec::new(),
            posts: posts.load(Ordering::SeqCst),
            ledger_before,
            ledger_after: ledger_count().await?,
            global_delta: 0,
            model_delta: 0,
        };
        for outcome in [first, second] {
            match outcome {
                Ok(()) => observation.accepted += 1,
                Err(error) if error.refusal() == Some(&ProviderDispatchRefusal::Exhausted) => {
                    observation.exhausted += 1;
                }
                Err(error) => observation.other.push(error.to_string()),
            }
        }
        let stored = decode_admission(
            sqlx::query_scalar(
                "select capability_flags_json -> 'financialAdmission' from ai_provider_catalog \
                 where id=$1",
            )
            .bind(catalog.provider_catalog_id)
            .fetch_one(db)
            .await?,
        )?;
        observation.global_delta = stored.global_consumed - grant.global_consumed;
        observation.model_delta = stored.models[&catalog.model_name].consumed
            - grant.models[&catalog.model_name].consumed;
        Ok(observation)
    }
    .await;
    server.abort();
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis; provider HTTP is synthetic loopback"]
async fn guarded_ui_cap_is_atomic_across_query_children() -> Result<()> {
    assert_guarded_cap(RuntimeSurfaceKind::Ui).await
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis; provider HTTP is synthetic loopback"]
async fn guarded_mcp_cap_is_atomic_across_bound_query_children() -> Result<()> {
    assert_guarded_cap(RuntimeSurfaceKind::Mcp).await
}

async fn assert_guarded_cap(surface: RuntimeSurfaceKind) -> Result<()> {
    let chat = exercise(surface, false).await;
    let embedding = exercise(surface, true).await;
    let chat = chat.context("chat scenario")?;
    let embedding = embedding.context("embedding scenario")?;
    eprintln!("surface={} chat={chat:?} embedding={embedding:?}", surface.as_str());
    let valid = |observation: &Observation, before| {
        observation.accepted == 1
            && observation.exhausted == 1
            && observation.other.is_empty()
            && observation.posts == 1
            && observation.ledger_before == before
            && observation.ledger_after == before + 1
            && observation.global_delta == 1
            && observation.model_delta == 1
    };
    assert!(valid(&chat, 7) && valid(&embedding, 3), "chat: {chat:?}; embedding: {embedding:?}");
    Ok(())
}
