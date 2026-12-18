use super::*;
use anyhow::{Result, bail};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use ironrag_backend::{
    infra::repositories::{ai_repository, billing_repository},
    integrations::{
        llm::{
            ChatRequest, ChatResponse, EmbeddingBatchRequest, EmbeddingBatchResponse,
            EmbeddingRequest, EmbeddingResponse, LlmGateway, VisionRequest, VisionResponse,
        },
        provider_budget::ProviderBudgetError,
        retry::ProviderCallError,
    },
    shared::{
        provider_http::{
            DispatchRequestEvidence, ProviderDispatchAdmission, ProviderDispatchAuthority,
            ProviderSurface,
        },
        secret_encryption::SecretPurpose,
    },
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Notify;

#[derive(Debug, Clone, Copy)]
enum Outcome {
    Success,
    Empty,
    Failure,
    Unknown,
    Partial,
    ZeroUsage,
    FullyCached,
    Blocked,
}

struct RecordingVisionGateway {
    outcome: Outcome,
    attempts: AtomicUsize,
    dispatches: AtomicUsize,
    entered: Notify,
    response_returned: Notify,
    pool: sqlx::PgPool,
    admission: Arc<dyn ProviderDispatchAdmission>,
    binding_id: Uuid,
    account_id: Uuid,
    provider_catalog_id: Uuid,
    model_catalog_id: Uuid,
}

#[async_trait]
impl LlmGateway for RecordingVisionGateway {
    async fn generate(&self, _: ChatRequest) -> Result<ChatResponse> {
        bail!("unexpected chat call")
    }
    async fn embed(&self, _: EmbeddingRequest) -> Result<EmbeddingResponse> {
        bail!("unexpected embedding call")
    }
    async fn embed_many(&self, _: EmbeddingBatchRequest) -> Result<EmbeddingBatchResponse> {
        bail!("unexpected embedding batch")
    }
    async fn vision_extract(&self, request: VisionRequest) -> Result<VisionResponse> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let authority =
            request.test_dispatch_authority().context("missing image dispatch authority")?;
        assert_eq!(authority.kind(), ProviderDispatchAuthority::OrdinaryVision);
        let context = authority.attest(ProviderSurface::Chat, None);
        let evidence = DispatchRequestEvidence {
            method: &reqwest::Method::POST,
            url: &reqwest::Url::parse("https://provider.example/v1/chat/completions")?,
            body: &json!({"model": request.model_name}),
        };
        let mut permit = self.admission.admit(&context, &evidence).await.map_err(|refusal| {
            ProviderCallError::admission(ProviderBudgetError::Dispatch(refusal))
        })?;
        assert_eq!(context.account_id(), Some(self.account_id));
        // Admission is observed from a separate DB connection at the I/O boundary.
        let reserved: i64 = sqlx::query_scalar(
            "select count(*) from billing_provider_call where call_state='started'",
        )
        .fetch_one(&self.pool)
        .await?;
        assert_eq!(reserved, 1, "native image provider I/O must have a durable reservation");
        let call_id = Uuid::parse_str(
            &ironrag_backend::observability::current_provider_call_id()
                .context("provider attempt must carry its durable event identity")?,
        )?;
        assert_eq!(permit.send_id(), Some(call_id));
        let exists: bool =
            sqlx::query_scalar("select exists(select 1 from billing_provider_call where id=$1)")
                .bind(call_id)
                .fetch_one(&self.pool)
                .await?;
        assert!(exists);
        if matches!(self.outcome, Outcome::Failure) {
            // Exercise the actual retry owner used by UnifiedGateway. A single
            // native reservation must not hide two transport dispatches.
            let failure = ironrag_backend::integrations::retry::with_retry(
                || async {
                    self.dispatches.fetch_add(1, Ordering::SeqCst);
                    Err::<(), _>(ProviderCallError::http_status(
                        "synthetic",
                        reqwest::StatusCode::SERVICE_UNAVAILABLE,
                        &reqwest::header::HeaderMap::new(),
                        "synthetic provider failure with unknown liability",
                    ))
                },
                ironrag_backend::integrations::retry::RetryPolicy::idempotent_provider_call(
                    2,
                    std::time::Duration::ZERO,
                    std::time::Duration::ZERO,
                ),
            )
            .await;
            permit.fail_send();
            failure?;
        }
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if matches!(self.outcome, Outcome::Blocked) {
            std::future::pending::<()>().await;
        }
        let usage_json = match self.outcome {
            Outcome::Unknown => json!({}),
            Outcome::Partial => json!({"prompt_tokens": 17}),
            Outcome::ZeroUsage => json!({"prompt_tokens": 0, "completion_tokens": 0}),
            Outcome::FullyCached => {
                json!({"prompt_tokens": 17, "completion_tokens": 5, "prompt_tokens_details":{"cached_tokens":17}})
            }
            _ => json!({"prompt_tokens": 17, "completion_tokens": 5, "total_tokens":22}),
        };
        permit.complete_send();
        self.response_returned.notify_one();
        Ok(VisionResponse {
            provider_kind: request.provider_kind.clone(),
            model_name: request.model_name.clone(),
            output_text: if matches!(self.outcome, Outcome::Empty) {
                " "
            } else {
                " A separate visual description. "
            }
            .into(),
            usage_json,
        })
    }
}

async fn configure_vision(
    fixture: &mut McpReadFixture,
    outcome: Outcome,
) -> Result<Arc<RecordingVisionGateway>> {
    let pool = &fixture.state.persistence.postgres;
    let provider = ai_repository::list_provider_catalog(pool)
        .await?
        .into_iter()
        .find(|row| row.provider_kind == "openai")
        .context("seeded provider")?;
    let model = ai_repository::list_model_catalog(pool, Some(provider.id))
        .await?
        .into_iter()
        .find(|row| {
            ["extract_text", "agent"]
                .into_iter()
                .all(|wanted| row.allowed_binding_purposes.iter().any(|purpose| purpose == wanted))
        })
        .context("seeded vision model")?;
    // Synthetic prices make full, partial and explicit-zero receipts observable
    // independently of changes to the seeded catalog's real model prices.
    sqlx::query("update ai_model_catalog set currency_code='USD', input_price_per_1m=1, cached_input_price_per_1m=3, output_price_per_1m=2, long_context_threshold_tokens=null, long_context_input_price_per_1m=null, long_context_cached_input_price_per_1m=null, long_context_output_price_per_1m=null where id=$1")
        .bind(model.id).execute(pool).await?;
    let binding = bind_vision(fixture, provider.id, model.id, "extract_text", None).await?;
    let gateway = Arc::new(RecordingVisionGateway {
        outcome,
        attempts: AtomicUsize::new(0),
        dispatches: AtomicUsize::new(0),
        entered: Notify::new(),
        response_returned: Notify::new(),
        pool: pool.clone(),
        admission: Arc::clone(&fixture.state.dispatch_admission),
        binding_id: binding.id,
        account_id: binding.account_id,
        provider_catalog_id: provider.id,
        model_catalog_id: model.id,
    });
    fixture.state.llm_gateway = gateway.clone();
    Ok(gateway)
}

async fn bind_vision(
    fixture: &McpReadFixture,
    provider_catalog_id: Uuid,
    model_catalog_id: Uuid,
    purpose: &str,
    base_url: Option<&str>,
) -> Result<ai_repository::AiBindingRow> {
    let pool = &fixture.state.persistence.postgres;
    let account_id = Uuid::now_v7();
    let encrypted = fixture.state.credential_cipher.encrypt(
        SecretPurpose::AiAccountApiKey,
        account_id,
        "synthetic-irg315-not-a-provider-key",
    )?;
    let account = ai_repository::create_account(
        pool,
        ai_repository::NewAiAccount {
            account_id,
            scope_kind: "workspace",
            workspace_id: Some(fixture.workspace_id),
            library_id: None,
            provider_catalog_id,
            label: &format!("Image read fixture {purpose}"),
            base_url,
            created_by_principal_id: None,
        },
        base_url.is_none().then_some(&encrypted),
    )
    .await?;
    Ok(ai_repository::create_binding(
        pool,
        ai_repository::CreateAiBindingInput {
            scope_kind: "library",
            workspace_id: Some(fixture.workspace_id),
            library_id: Some(fixture.library_id),
            binding_purpose: purpose,
            account_id: account.id,
            provider_catalog_id,
            model_catalog_id,
            system_prompt: None,
            temperature: None,
            top_p: None,
            max_output_tokens_override: None,
            extra_parameters_json: json!({}),
            binding_state: "active",
            updated_by_principal_id: None,
        },
    )
    .await?)
}

fn grayscale_png(shade: u8) -> Result<Vec<u8>> {
    // Different pixels must produce valid images of exactly the same length.
    let mut bytes = Vec::new();
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Uncompressed, FilterType::NoFilter)
        .write_image(&[shade; 64 * 64], 64, 64, ExtendedColorType::L8)?;
    Ok(bytes)
}

async fn image_document(fixture: &McpReadFixture) -> Result<(Uuid, Uuid)> {
    fixture
        .create_source_document_state(
            "irg315-image",
            "ready",
            Some("canonical OCR text"),
            "image/png",
            Some(&grayscale_png(0)?),
        )
        .await
}

async fn calls(
    fixture: &McpReadFixture,
) -> Result<Vec<billing_repository::BillingProviderCallRow>> {
    Ok(sqlx::query_as("select id, workspace_id, library_id, binding_id, owning_execution_kind::text as owning_execution_kind, owning_execution_id, runtime_execution_id, runtime_task_kind::text as runtime_task_kind, provider_catalog_id, model_catalog_id, call_kind, call_state::text as call_state, started_at, completed_at from billing_provider_call order by started_at")
        .fetch_all(&fixture.state.persistence.postgres).await?)
}

async fn cancel_native_read(
    fixture: &McpReadFixture,
    token: &str,
    session_id: &str,
    request_id: &str,
) -> Result<()> {
    let response = mcp_tool_call_support::post_session_json(
        fixture.app(), "/v1/mcp", token, session_id,
        json!({"jsonrpc":"2.0", "method":"notifications/cancelled", "params":{"requestId":request_id}}),
    ).await?;
    assert_eq!(response.status(), axum::http::StatusCode::ACCEPTED);
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis; recording fake makes no provider requests"]
async fn image_tools_only_use_bytes_matching_the_published_revision() -> Result<()> {
    let mut fixture = Box::pin(McpReadFixture::create(Settings::from_env()?)).await?;
    let result: Result<()> = async {
        let gateway = configure_vision(&mut fixture, Outcome::Success).await?;
        bind_vision(&fixture, gateway.provider_catalog_id, gateway.model_catalog_id, "agent", None)
            .await?;
        let (document, revision) = image_document(&fixture).await?;
        let token = fixture.bearer_token(&["documents:read"], "image-original").await?;
        let row = content_revision_repository::get_revision_by_id(
            &fixture.state.persistence.postgres,
            revision,
        )
        .await?
        .context("published image")?;
        let key = row.storage_key.context("stored image")?;
        let bytes = grayscale_png(0)?;
        let different = grayscale_png(255)?;
        assert_eq!(different.len(), bytes.len());
        assert_ne!(different, bytes);
        let args = json!({"documentId": document, "maxBytes": bytes.len()});
        let read_args = json!({"documentId": document, "expectedRevisionId": revision});
        let limited = fixture
            .mcp_tool_call(
                &token,
                "view_document_image",
                json!({"documentId": document, "maxBytes": bytes.len() - 1}),
            )
            .await?;
        assert_eq!(limited["result"]["structuredContent"]["errorKind"], "bad_request");
        assert!(limited["result"]["structuredContent"].get("data").is_none());

        for invalid in [different.as_slice(), &bytes[..bytes.len() - 1]] {
            fixture.state.content_storage.write_revision_source_raw(&key, invalid).await?;
            let changed =
                fixture.mcp_tool_call(&token, "view_document_image", args.clone()).await?;
            let read = fixture.mcp_tool_call(&token, "read_document", read_args.clone()).await?;
            assert_eq!(read["result"]["structuredContent"]["content"], "canonical OCR text");
            assert!(read["result"]["structuredContent"]["visualDescription"].is_null());
            assert_eq!(gateway.attempts.load(Ordering::SeqCst), 0);
            assert!(calls(&fixture).await?.is_empty());
            assert_eq!(changed["result"]["structuredContent"]["errorKind"], "conflict");
            assert!(changed["result"]["structuredContent"].get("data").is_none());
            assert!(changed["result"]["structuredContent"].get("imageUrl").is_none());
        }

        fixture.state.content_storage.write_revision_source_raw(&key, &bytes).await?;
        sqlx::query("update knowledge_revision set storage_ref = null where revision_id = $1")
            .bind(revision)
            .execute(&fixture.state.persistence.postgres)
            .await?;
        let view = fixture.mcp_tool_call(&token, "view_document_image", args).await?;
        assert_eq!(view["result"]["isError"], false);
        assert_eq!(view["result"]["structuredContent"]["revisionId"], json!(revision));
        assert_eq!(view["result"]["structuredContent"]["byteSize"], bytes.len());
        assert_eq!(view["result"]["structuredContent"]["data"], STANDARD.encode(&bytes));
        assert_eq!(gateway.attempts.load(Ordering::SeqCst), 0);
        assert!(calls(&fixture).await?.is_empty());
        let read = fixture.mcp_tool_call(&token, "read_document", read_args).await?;
        assert_eq!(
            read["result"]["structuredContent"]["visualDescription"],
            "A separate visual description."
        );
        assert_eq!(gateway.dispatches.load(Ordering::SeqCst), 1);
        assert_eq!(calls(&fixture).await?.len(), 1);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis; recording fake makes no provider requests"]
async fn native_image_reads_account_success_failure_and_unknown_usage() -> Result<()> {
    for outcome in [
        Outcome::Success,
        Outcome::Empty,
        Outcome::Failure,
        Outcome::Unknown,
        Outcome::Partial,
        Outcome::ZeroUsage,
        Outcome::FullyCached,
    ] {
        let mut fixture = Box::pin(McpReadFixture::create(Settings::from_env()?)).await?;
        let result: Result<()> = async {
            let gateway = configure_vision(&mut fixture, outcome).await?;
            let (document, revision) = image_document(&fixture).await?;
            let token = fixture.bearer_token(&["documents:read"], "irg315-authorized").await?;
            // An ordinary Markdown document never dispatches a provider.
            let (markdown, _) = fixture.create_source_document_state("irg315-markdown", "ready", Some("# Plain Markdown"), "text/markdown", None).await?;
            let response = fixture.mcp_tool_call(&token, "read_document", json!({"documentId":markdown})).await?;
            assert_eq!(response["result"]["isError"], false);
            assert_eq!(gateway.attempts.load(Ordering::SeqCst), 0);
            assert!(calls(&fixture).await?.is_empty());
            let foreign = catalog_repository::create_workspace(&fixture.state.persistence.postgres, &format!("irg315-foreign-{}", Uuid::now_v7().simple()), "Foreign workspace", None).await?;
            let foreign_token = iam_token_support::mint_api_token(&fixture.state.persistence.postgres, Some(foreign.id), "workspace", "irg315-foreign", &["documents:read"]).await?;
            let response = fixture.mcp_tool_call(&foreign_token.plaintext, "read_document", json!({"documentId":document})).await?;
            assert!(response.get("error").is_some() || response["result"]["isError"] == true);
            assert_eq!(gateway.attempts.load(Ordering::SeqCst), 0);
            assert!(calls(&fixture).await?.is_empty());
            // Scope and tenant denial must happen before admission or provider I/O.
            let denied = fixture.bearer_token(&["audit:read"], "irg315-denied").await?;
            let response = fixture.mcp_tool_call(&denied, "read_document", json!({"documentId":document})).await?;
            assert!(response.get("error").is_some() || response["result"]["isError"] == true);
            assert_eq!(gateway.attempts.load(Ordering::SeqCst), 0);
            assert!(calls(&fixture).await?.is_empty());
            let response = fixture.mcp_tool_call(&token, "read_document", json!({"documentId":document,"mode":"full"})).await?;
            assert_eq!(gateway.attempts.load(Ordering::SeqCst), 1, "native read response: {response}");
            assert_eq!(gateway.dispatches.load(Ordering::SeqCst), 1, "expected one native image dispatch: {response}");
            assert_eq!(response["result"]["isError"], false);
            let payload = &response["result"]["structuredContent"];
            assert_eq!(payload["latestRevisionId"], json!(revision));
            assert_eq!(payload["mimeType"], "image/png");
            assert_eq!(payload["sourceUri"], "irg315-image.txt");
            assert_eq!(payload["content"], "canonical OCR text");
            assert_eq!(payload["sliceStartOffset"], 0);
            assert_eq!(payload["sliceEndOffset"], 18);
            assert_eq!(payload["totalContentLength"], 18);
            if matches!(outcome, Outcome::Failure | Outcome::Empty) { assert!(payload["visualDescription"].is_null()); }
            else { assert_eq!(payload["visualDescription"], "A separate visual description."); }
            let rows = calls(&fixture).await?;
            assert_eq!(rows.len(), 1, "one durable event per native image attempt");
            let call = &rows[0];
            assert_eq!(call.workspace_id, fixture.workspace_id);
            assert_eq!(call.library_id, fixture.library_id);
            assert_eq!(call.owning_execution_kind, "mcp_document_read");
            assert_eq!(call.binding_id, Some(gateway.binding_id));
            assert_eq!(call.provider_catalog_id, gateway.provider_catalog_id);
            assert_eq!(call.model_catalog_id, gateway.model_catalog_id);
            assert_eq!(call.call_state, if matches!(outcome, Outcome::Failure) {"failed"} else {"completed"});
            let usage: Vec<(String, rust_decimal::Decimal)> = sqlx::query_as("select usage_kind::text, quantity from billing_usage where provider_call_id=$1 order by usage_kind")
                .bind(call.id).fetch_all(&fixture.state.persistence.postgres).await?;
            let expected_usage: Vec<(String, rust_decimal::Decimal)> = match outcome {
                Outcome::Success | Outcome::Empty => vec![("completion_tokens".to_owned(), 5.into()), ("prompt_tokens".to_owned(), 17.into())],
                Outcome::Partial => vec![("prompt_tokens".to_owned(), 17.into())],
                Outcome::ZeroUsage => vec![("completion_tokens".to_owned(), 0.into()), ("prompt_tokens".to_owned(), 0.into())],
                Outcome::FullyCached => vec![("cached_input_tokens".to_owned(), 17.into()), ("completion_tokens".to_owned(), 5.into()), ("prompt_tokens".to_owned(), 0.into())],
                _ => Vec::new(),
            };
            assert_eq!(usage, expected_usage, "exact returned dimensions must survive; absent usage is not zero");
            let cost = fixture.state.application_services.billing.roll_up_execution_cost(&fixture.state, &call.owning_execution_kind, call.owning_execution_id).await?.context("durable cost coverage")?;
            // Only a completed call is a settled observation. The failed attempt
            // stays durable and unpriced, so it must not disappear from the
            // ledger while it also must not pass as a settled call.
            let settled_calls = i32::from(!matches!(outcome, Outcome::Failure));
            assert_eq!(
                cost.provider_call_count, settled_calls,
                "a failed attempt is not a settled provider call",
            );
            let attributed_document: Uuid = sqlx::query_scalar("select knowledge_document_id from billing_execution_cost where owning_execution_id=$1")
                .bind(call.owning_execution_id).fetch_one(&fixture.state.persistence.postgres).await?;
            assert_eq!(attributed_document, document);
            let fully_known = matches!(outcome, Outcome::Success | Outcome::Empty | Outcome::ZeroUsage | Outcome::FullyCached);
            assert_eq!(cost.unpriced_provider_call_count, i32::from(!fully_known));
            let expected_cost = match outcome {
                Outcome::Success | Outcome::Empty => rust_decimal::Decimal::new(27, 6),
                Outcome::Partial => rust_decimal::Decimal::new(17, 6),
                Outcome::FullyCached => rust_decimal::Decimal::new(61, 6),
                _ => rust_decimal::Decimal::ZERO,
            };
            let measured = fully_known || matches!(outcome, Outcome::Partial);
            assert_eq!(cost.currency_code.as_deref(), measured.then_some("USD"));
            assert_eq!(cost.total_cost, measured.then_some(expected_cost));
            let charge_count: i64 = sqlx::query_scalar("select count(*) from billing_charge c join billing_usage u on u.id=c.usage_id where u.provider_call_id=$1")
                .bind(call.id).fetch_one(&fixture.state.persistence.postgres).await?;
            assert_eq!(charge_count, i64::try_from(expected_usage.len())?);
            Ok(())
        }.await;
        fixture.cleanup().await?;
        result?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis; image requests stay on the local test server"]
async fn native_image_send_requires_a_current_publication_until_body_handoff() -> Result<()> {
    use ironrag_backend::{
        infra::repositories::admission_repository::{
            VisibilityAdmissionRequest, admit_visibility_intent_with_failpoint,
        },
        integrations::llm::UnifiedGateway,
        shared::provider_http::{
            ProviderDispatchContext, ProviderDispatchPermit, ProviderDispatchRefusal,
        },
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum HideAt {
        Never,
        BeforeAdmission,
        AfterAdmission,
    }

    struct VisibilityGate {
        admission: Arc<dyn ProviderDispatchAdmission>,
        provider_origin: String,
        pool: sqlx::PgPool,
        intent: VisibilityAdmissionRequest,
        boundary: HideAt,
    }

    #[async_trait]
    impl ProviderDispatchAdmission for VisibilityGate {
        async fn admit(
            &self,
            context: &ProviderDispatchContext,
            evidence: &DispatchRequestEvidence<'_>,
        ) -> Result<ProviderDispatchPermit, ProviderDispatchRefusal> {
            assert_eq!(context.authority(), ProviderDispatchAuthority::OrdinaryVision);
            assert_eq!(evidence.url.origin().ascii_serialization(), self.provider_origin);
            let hide = || async {
                admit_visibility_intent_with_failpoint(&self.pool, &self.intent, None)
                    .await
                    .expect("hide the image before transport");
            };
            if self.boundary == HideAt::BeforeAdmission {
                hide().await;
            }
            let permit = self.admission.admit(context, evidence).await?;
            if self.boundary == HideAt::AfterAdmission {
                hide().await;
            }
            Ok(permit)
        }
    }

    for boundary in [HideAt::Never, HideAt::AfterAdmission, HideAt::BeforeAdmission] {
        let mut fixture = Box::pin(McpReadFixture::create(Settings::from_env()?)).await?;
        let (listener, provider_origin) = crate::provider_listener::bind().await?;
        let base_url = format!("{provider_origin}/v1");
        let received = Arc::new(AtomicUsize::new(0));
        let counter = received.clone();
        let app =
            axum::Router::new().fallback(move |axum::Json(body): axum::Json<Value>| async move {
                counter.fetch_add(1, Ordering::SeqCst);
                assert!(body.to_string().contains("data:image/"));
                axum::Json(json!({
                    "choices": [{"message": {"role":"assistant", "content":"Image received"}}],
                    "usage": {"prompt_tokens": 17, "completion_tokens": 5}
                }))
            });
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let result: Result<()> = async {
            let pool = &fixture.state.persistence.postgres;
            let provider = ai_repository::list_provider_catalog(pool)
                .await?
                .into_iter()
                .find(|row| row.provider_kind == "ollama")
                .context("local vision provider")?;
            let model = ai_repository::create_model_catalog(
                pool,
                ai_repository::NewModelCatalog {
                    provider_catalog_id: provider.id,
                    model_name: "vision-fixture",
                    context_window: Some(8192),
                    max_output_tokens: None,
                    lifecycle_state: "active",
                    metadata_json: json!({"modalities":["text","image"]}),
                    pricing: None,
                    allowed_binding_purposes: &["extract_text".to_string()],
                },
            )
            .await?;
            bind_vision(&fixture, provider.id, model.id, "extract_text", Some(&base_url)).await?;
            let (document, revision) = image_document(&fixture).await?;
            let replacement =
                content_revision_repository::get_revision_replacement_identity(pool, revision)
                    .await?
                    .context("image replacement")?;
            let gate = VisibilityGate {
                pool: pool.clone(),
                provider_origin,
                admission: Arc::clone(&fixture.state.dispatch_admission),
                boundary,
                intent: VisibilityAdmissionRequest {
                    workspace_id: fixture.workspace_id,
                    library_id: fixture.library_id,
                    document_id: document,
                    requested_by_principal_id: None,
                    request_surface: "rest".to_string(),
                    intent: ironrag_contracts::documents::CreateVisibilityIntentRequest {
                        idempotency_key: "hide-image".to_string(),
                        source_identity: "image-source".to_string(),
                        materialization_token: None,
                        replacement,
                    },
                },
            };
            fixture.state.llm_gateway =
                Arc::new(UnifiedGateway::from_settings(&fixture.state.settings, Arc::new(gate))?);
            let token = fixture.bearer_token(&["documents:read"], "image-publication").await?;
            let response = fixture
                .mcp_tool_call(&token, "read_document", json!({"documentId":document}))
                .await?;
            let rows = calls(&fixture).await?;
            assert_eq!(
                received.load(Ordering::SeqCst),
                usize::from(boundary == HideAt::Never),
                "provider received the wrong number of images at {boundary:?}"
            );
            assert_eq!(rows.len(), usize::from(boundary != HideAt::BeforeAdmission));
            if boundary == HideAt::Never {
                assert_eq!(
                    response["result"]["structuredContent"]["visualDescription"],
                    "Image received"
                );
                assert_eq!(rows[0].call_state, "completed");
            } else {
                assert!(response.to_string().contains("provider_admission_refused"));
                if let Some(row) = rows.first() {
                    assert_eq!(row.call_state, "failed");
                }
            }
            Ok(())
        }
        .await;
        server.abort();
        fixture.cleanup().await?;
        result?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis; recording fake makes no provider requests"]
async fn native_image_admission_failure_prevents_provider_io() -> Result<()> {
    let mut fixture = Box::pin(McpReadFixture::create(Settings::from_env()?)).await?;
    let result: Result<()> = async {
        let gateway = configure_vision(&mut fixture, Outcome::Success).await?;
        let (document, _) = image_document(&fixture).await?;
        let token = fixture.bearer_token(&["documents:read"], "irg315-admission-denial").await?;
        sqlx::raw_sql("create function irg315_deny_provider_admission() returns trigger language plpgsql as $$ begin raise exception 'IRG-315 synthetic admission denial'; end $$; create trigger irg315_deny_provider_admission before insert on billing_provider_call for each row execute function irg315_deny_provider_admission();")
            .execute(&fixture.state.persistence.postgres).await?;
        let response = fixture.mcp_tool_call(&token, "read_document", json!({"documentId":document})).await?;
        assert!(response.get("error").is_some() || response["result"]["isError"] == true);
        let rendered = response.to_string();
        assert!(
            rendered.contains("provider_admission_refused"),
            "the read must fail with the native admission refusal, got {rendered}"
        );
        // The recording gateway counts an entered attempt before it admits, so
        // the provider-I/O signal is the dispatch counter, which only moves
        // after admission succeeds.
        assert_eq!(gateway.dispatches.load(Ordering::SeqCst), 0);
        assert!(calls(&fixture).await?.is_empty());
        Ok(())
    }.await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis; recording fake makes no provider requests"]
async fn native_image_cancellation_retains_unknown_liability() -> Result<()> {
    let mut fixture = Box::pin(McpReadFixture::create(Settings::from_env()?)).await?;
    let result: Result<()> = async {
        let gateway = configure_vision(&mut fixture, Outcome::Blocked).await?;
        let (document, _) = image_document(&fixture).await?;
        let mut terminal = sqlx::postgres::PgListener::connect(&fixture.temp_database.database_url).await?;
        terminal.listen("irg315_call_terminal").await?;
        sqlx::raw_sql("create function irg315_notify_cancel() returns trigger language plpgsql as $$ begin perform pg_notify('irg315_call_terminal', new.id::text); return new; end $$; create trigger irg315_notify_cancel after update on billing_provider_call for each row when (new.call_state='canceled') execute function irg315_notify_cancel();")
            .execute(&fixture.state.persistence.postgres).await?;
        let token = fixture.bearer_token(&["documents:read"], "irg315-cancel").await?;
        let session = mcp_tool_call_support::initialize_session(fixture.app(), "/v1/mcp", &token, "init").await?;
        let mut read = Box::pin(mcp_tool_call_support::post_session_json(fixture.app(), "/v1/mcp", &token, &session.id,
            json!({"jsonrpc":"2.0", "id":"irg315-cancel", "method":"tools/call", "params":{"name":"read_document", "arguments":{"documentId":document}}})));
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            tokio::select! {
                result = &mut read => panic!("blocked provider returned: {result:?}"),
                () = gateway.entered.notified() => (),
            }
        }).await?;
        // Disconnecting HTTP does not cancel a durable MCP tool. Use the
        // protocol cancellation owner and drain its response instead.
        cancel_native_read(&fixture, &token, &session.id, "irg315-cancel").await?;
        let response = tokio::time::timeout(std::time::Duration::from_secs(20), &mut read).await??;
        // Cancellation closes the native reply channel; JSON dispatch maps
        // that terminal transport outcome to HTTP 202 (jsonrpc.rs).
        assert_eq!(response.status(), axum::http::StatusCode::ACCEPTED);
        drop(read);
        // Await the committed transition, not an arbitrary delay or DB poll.
        let notification = tokio::time::timeout(std::time::Duration::from_secs(20), terminal.recv()).await??;
        let rows = calls(&fixture).await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(notification.payload(), rows[0].id.to_string());
        assert_eq!(rows[0].call_state, "canceled");
        let cost = fixture.state.application_services.billing.roll_up_execution_cost(&fixture.state, &rows[0].owning_execution_kind, rows[0].owning_execution_id).await?.context("canceled cost coverage")?;
        // The canceled reservation is durable but unsettled, so it is unknown
        // liability rather than a settled call.
        assert_eq!(
            cost.provider_call_count, 0,
            "a canceled reservation is not a settled provider call",
        );
        assert_eq!(cost.unpriced_provider_call_count, 1);
        let quantities: i64 = sqlx::query_scalar("select count(*) from billing_usage").fetch_one(&fixture.state.persistence.postgres).await?;
        assert_eq!(quantities, 0);
        assert_eq!(gateway.attempts.load(Ordering::SeqCst), 1);
        mcp_tool_call_support::terminate_session(fixture.app(), "/v1/mcp", &token, &session.id).await?;
        Ok(())
    }.await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis; recording fake makes no provider requests"]
async fn native_image_cancellation_after_receipt_preserves_returned_usage() -> Result<()> {
    let mut fixture = Box::pin(McpReadFixture::create(Settings::from_env()?)).await?;
    let result: Result<()> = async {
        let gateway = configure_vision(&mut fixture, Outcome::Success).await?;
        let (document, _) = image_document(&fixture).await?;
        let token = fixture.bearer_token(&["documents:read"], "irg315-paid-receipt-cancel").await?;
        let mut terminal = sqlx::postgres::PgListener::connect(&fixture.temp_database.database_url).await?;
        terminal.listen("irg315_receipt_committed").await?;
        sqlx::raw_sql("create function irg315_hold_completion() returns trigger language plpgsql as $$ begin perform pg_advisory_xact_lock(315315); perform pg_notify('irg315_receipt_committed', new.id::text); return new; end $$; create trigger irg315_hold_completion before update on billing_provider_call for each row when (new.call_state='completed') execute function irg315_hold_completion();")
            .execute(&fixture.state.persistence.postgres).await?;
        let mut blocker = fixture.state.persistence.postgres.begin().await?;
        sqlx::query("select pg_advisory_xact_lock(315315)").execute(&mut *blocker).await?;
        let session = mcp_tool_call_support::initialize_session(fixture.app(), "/v1/mcp", &token, "init").await?;
        let mut read = Box::pin(mcp_tool_call_support::post_session_json(fixture.app(), "/v1/mcp", &token, &session.id,
            json!({"jsonrpc":"2.0", "id":"irg315-receipt", "method":"tools/call", "params":{"name":"read_document", "arguments":{"documentId":document}}})));
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            tokio::select! {
                result = &mut read => panic!("blocked completion returned: {result:?}"),
                () = gateway.response_returned.notified() => (),
            }
        }).await?;
        cancel_native_read(&fixture, &token, &session.id, "irg315-receipt").await?;
        let response = tokio::time::timeout(std::time::Duration::from_secs(20), &mut read).await??;
        assert_eq!(response.status(), axum::http::StatusCode::ACCEPTED);
        drop(read);
        blocker.commit().await?;
        let notification = tokio::time::timeout(std::time::Duration::from_secs(20), terminal.recv()).await??;
        let rows = calls(&fixture).await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(notification.payload(), rows[0].id.to_string());
        assert_eq!(rows[0].call_state, "completed", "returned usage must never downgrade to canceled");
        let usage: Vec<(String, rust_decimal::Decimal)> = sqlx::query_as("select usage_kind::text, quantity from billing_usage where provider_call_id=$1 order by usage_kind")
            .bind(rows[0].id).fetch_all(&fixture.state.persistence.postgres).await?;
        assert_eq!(usage, vec![("completion_tokens".into(), 5.into()), ("prompt_tokens".into(), 17.into())]);
        assert_eq!(gateway.attempts.load(Ordering::SeqCst), 1);
        assert_eq!(gateway.dispatches.load(Ordering::SeqCst), 1);
        mcp_tool_call_support::terminate_session(fixture.app(), "/v1/mcp", &token, &session.id).await?;
        Ok(())
    }.await;
    fixture.cleanup().await?;
    result
}
