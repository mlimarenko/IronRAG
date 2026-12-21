use super::{UnifiedGateway, embeddings::EmbeddingInputRole};

#[test]
fn embedding_request_body_includes_extra_parameters_without_overriding_core_fields() {
    let body = UnifiedGateway::embedding_request_body(
        "text-embedding-3-large",
        serde_json::json!(["alpha", "beta"]),
        EmbeddingInputRole::Passage,
        &serde_json::json!({
            "dimensions": 1024,
            "encoding_format": "float",
            "model": "ignored",
            "input": "ignored",
            "_providerProfile": {"runtime": {"authScheme": "bearer"}}
        }),
    );

    assert_eq!(
        body.get("model").and_then(serde_json::Value::as_str),
        Some("text-embedding-3-large")
    );
    assert_eq!(body.get("input"), Some(&serde_json::json!(["alpha", "beta"])));
    assert_eq!(body.get("dimensions").and_then(serde_json::Value::as_i64), Some(1024));
    assert_eq!(body.get("encoding_format").and_then(serde_json::Value::as_str), Some("float"));
    assert!(body.get("_providerProfile").is_none());
    assert!(body.get("input_type").is_none(), "symmetric models must not emit input_type");
}

#[test]
fn asymmetric_embedding_request_body_emits_role_specific_input_type_without_leaking_control_key() {
    let model_projected = serde_json::json!({
        "truncate": "END",
        "_providerEmbeddingInputTypeMode": "asymmetric_passage_query"
    });
    let passage = UnifiedGateway::embedding_request_body(
        "nvidia/nemotron-3.5-embed-1b",
        serde_json::json!(["chunk"]),
        EmbeddingInputRole::Passage,
        &model_projected,
    );
    assert_eq!(passage.get("input_type").and_then(serde_json::Value::as_str), Some("passage"));
    assert_eq!(passage.get("truncate").and_then(serde_json::Value::as_str), Some("END"));
    assert!(passage.get("_providerEmbeddingInputTypeMode").is_none());

    let query = UnifiedGateway::embedding_request_body(
        "nvidia/nemotron-3.5-embed-1b",
        serde_json::json!("what is chunk"),
        EmbeddingInputRole::Query,
        &serde_json::json!({"embeddingInputTypeMode": "asymmetric_passage_query"}),
    );
    assert_eq!(query.get("input_type").and_then(serde_json::Value::as_str), Some("query"));
    assert!(query.get("embeddingInputTypeMode").is_none());
}

#[test]
fn embedding_vector_parser_rejects_invalid_elements_instead_of_dropping_them() {
    assert_eq!(
        UnifiedGateway::parse_embedding_vector(&serde_json::json!([0.25, -0.5])).unwrap(),
        vec![0.25, -0.5],
    );
    assert!(
        UnifiedGateway::parse_embedding_vector(&serde_json::json!([0.25, "invalid", -0.5]))
            .is_err()
    );
    assert!(UnifiedGateway::parse_embedding_vector(&serde_json::json!([0.25, 1.0e100])).is_err());
    assert!(UnifiedGateway::parse_embedding_vector(&serde_json::json!({})).is_err());
}
