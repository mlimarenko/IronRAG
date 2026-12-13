use super::iteration::tool_failure_diagnostics::{
    model_tool_validation_failure, redacted_tool_failure_detail,
};
use super::*;

#[test]
fn malformed_tool_diagnostic_contains_shape_without_values() {
    let private_value = "private argument value";
    let call = ChatToolCall {
        id: "call-malformed".to_string(),
        name: GROUNDED_ANSWER_TOOL_NAME.to_string(),
        arguments_json: serde_json::json!({
            "unexpectedField": private_value,
            "topK": [1, 2]
        })
        .to_string(),
    };
    let schema = serde_json::json!({
        "type": "object",
        "required": ["query"],
        "properties": {
            "query": {"type": "string"},
            "topK": {"type": "integer"}
        }
    });
    let outcome =
        invalid_mcp_tool_call_outcome("invalid grounded_answer arguments: missing field `query`");

    let diagnostic = model_tool_validation_failure(&call, &schema, &outcome)
        .expect("invalid MCP arguments must produce a redacted diagnostic");
    let rendered = diagnostic.to_string();

    assert!(rendered.contains("invalid_mcp_tool_call"));
    assert!(rendered.contains("unexpectedField:string"));
    assert!(rendered.contains("topK:array"));
    assert!(rendered.contains("missing:query"));
    assert!(rendered.contains("unexpected:unexpectedField"));
    assert!(rendered.contains("type:topK:array->integer"));
    assert!(!rendered.contains(private_value));
}

#[test]
fn tool_failure_detail_reports_codes_without_content() {
    let private_content = "private question and provider response";
    let mut outcome = tool_execution_error(private_content);
    outcome.result_json = Some(serde_json::json!({
        "content": [{"type": "text", "text": private_content}],
        "structuredContent": {
            "errorKind": "query_execution_failed",
            "failureCode": "query_agent_loop_failed",
            "message": private_content,
            "retryable": true,
            "repairHint": "retry_same_request"
        },
        "isError": true
    }));

    let detail = redacted_tool_failure_detail(Some(&outcome));

    assert_eq!(detail.error_kind, Some("query_execution_failed"));
    assert_eq!(detail.failure_code, Some("query_agent_loop_failed"));
    assert_eq!(detail.retryable, Some(true));
    assert_eq!(detail.repair_hint, Some("retry_same_request"));
    assert!(!format!("{detail:?}").contains(private_content));
}

#[test]
fn tool_failure_detail_rejects_content_shaped_codes() {
    let mut outcome = tool_execution_error("private content");
    outcome.result_json = Some(serde_json::json!({
        "structuredContent": {
            "errorKind": "private content must not become a log field",
            "failureCode": "UPPERCASE_PRIVATE_CONTENT",
            "repairHint": "retry_same_request"
        },
        "isError": true
    }));

    let detail = redacted_tool_failure_detail(Some(&outcome));

    assert_eq!(detail.error_kind, None);
    assert_eq!(detail.failure_code, None);
    assert_eq!(detail.repair_hint, Some("retry_same_request"));
}

/// Native provider tools forbidden by the envelope are refused before sending.
#[test]
fn native_tool_request_under_a_tool_forbidding_envelope_keeps_the_financial_refusal() {
    use crate::integrations::provider_budget::ProviderBudgetError;
    use crate::shared::provider_http::ProviderDispatchRefusal;

    let refusal = ProviderCallError::admission(ProviderBudgetError::Dispatch(
        ProviderDispatchRefusal::Envelope,
    ));
    let contextual =
        anyhow::Error::new(refusal).context("MCP-backed assistant agent LLM call failed");
    let error = QueryServiceError::from(contextual);

    assert_eq!(error.kind(), "QueryServiceError::ProviderAdmissionRefused");
}

#[tokio::test]
async fn rate_limit_past_deadline_does_not_retry_beyond_the_deadline() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        "60".parse().expect("retry-after header should parse"),
    );
    let mut attempts = 0_u32;

    let (result, telemetry) =
        crate::integrations::retry::with_provider_retry_execution(Duration::from_secs(1), async {
            let result = crate::integrations::retry::with_retry(
                || {
                    attempts = attempts.saturating_add(1);
                    std::future::ready(Err::<(), _>(
                        crate::integrations::retry::ProviderCallError::http_status(
                            "provider-alpha",
                            reqwest::StatusCode::TOO_MANY_REQUESTS,
                            &headers,
                            "rate limited",
                        ),
                    ))
                },
                crate::integrations::retry::RetryPolicy::idempotent_provider_call(
                    2,
                    Duration::ZERO,
                    Duration::from_millis(1),
                ),
            )
            .await;
            (result, crate::integrations::retry::current_provider_retry_telemetry())
        })
        .await;
    let error = result.expect_err("retry-after cannot fit inside the execution deadline");

    assert_eq!(attempts, 1);
    assert!(error.is_rate_limited());
    assert_eq!(telemetry.provider_429_count, 1);
    assert_eq!(telemetry.provider_retry_count, 0);
}
