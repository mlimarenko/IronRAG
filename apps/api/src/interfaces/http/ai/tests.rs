use uuid::Uuid;

use super::support::configured_api_key_summary;
use super::{AiScopeKind, CreateAiAccountRequest, UpdateAiAccountRequest};

#[test]
fn model_patch_requires_an_explicit_pricing_choice() {
    let mut request = serde_json::json!({"lifecycleState": "active"});
    let parse = serde_json::from_value::<super::UpdateModelCatalogRequest>;
    assert!(parse(request.clone()).is_err());
    request["pricing"] = serde_json::Value::Null;
    assert!(parse(request.clone()).expect("explicit removal").pricing.is_none());
    request["pricing"] = serde_json::json!({
        "currencyCode": "USD", "inputPricePer1m": "0", "outputPricePer1m": "0"
    });
    let rates = parse(request).expect("free model").pricing.expect("explicit tariff");
    assert_eq!(rates.input_price_per_1m, rust_decimal::Decimal::ZERO);
    assert_eq!(rates.cached_input_price_per_1m, None);
}

#[test]
fn account_request_debug_redacts_key_and_untrusted_base_url() {
    let create = CreateAiAccountRequest {
        scope_kind: AiScopeKind::Instance,
        workspace_id: None,
        library_id: None,
        provider_catalog_id: Uuid::now_v7(),
        label: "synthetic".into(),
        api_key: Some("provider-key-regression".into()),
        base_url: Some("https://user:url-secret@host.example/?token=query-secret".into()),
    };
    let update = UpdateAiAccountRequest {
        label: "synthetic".into(),
        api_key: Some("updated-key-regression".into()),
        base_url: Some("https://host.example/?token=updated-query-secret".into()),
        credential_state: "active".into(),
        expected_updated_at: ironrag_contracts::Timestamp::now(),
    };

    let debug = format!("{create:?} {update:?}");
    for secret in [
        "provider-key-regression",
        "updated-key-regression",
        "url-secret",
        "query-secret",
        "updated-query-secret",
    ] {
        assert!(!debug.contains(secret), "Debug exposed {secret}");
    }
}

#[test]
fn account_key_summary_never_discloses_key_fragments() {
    assert_eq!(configured_api_key_summary(true), "configured");
    assert_eq!(configured_api_key_summary(false), "not_configured");
}
