use super::{
    ChatRequest, ChatRequestSeed, EmbeddingBatchRequest, EmbeddingRequest, ToolUseRequest,
    VisionRequest,
};

pub(super) fn raster_bytes(format: image::ImageFormat) -> Vec<u8> {
    let mut output = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1).write_to(&mut output, format).unwrap();
    output.into_inner()
}

pub(super) fn assert_png_data_url(url: &serde_json::Value) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let data = url.as_str().unwrap().strip_prefix("data:image/png;base64,").unwrap();
    assert_eq!(STANDARD.decode(data).unwrap(), raster_bytes(image::ImageFormat::Png));
}

#[test]
fn tool_image_is_validated_ephemeral_and_redacted() {
    use super::{ChatMessage, ToolImage};

    let source = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    for (mime, format) in [
        ("image/png", image::ImageFormat::Png),
        ("image/jpeg", image::ImageFormat::Jpeg),
        ("image/webp", image::ImageFormat::WebP),
    ] {
        let bytes = raster_bytes(format);
        let image = ToolImage::new(source, mime, bytes.clone()).unwrap();
        assert_eq!(image.pixels, 1);
        assert_eq!(image.byte_len(), bytes.len());
        assert_eq!(format!("{image:?}"), "ToolImage(<redacted>)");
        let mut message = ChatMessage::tool_result("call", "view", "result");
        message.tool_image = Some(image.clone());
        let serialized = serde_json::to_value(&message).unwrap();
        assert!(serialized.get("tool_image").is_none());
        let restored: ChatMessage = serde_json::from_value(serialized).unwrap();
        assert!(restored.tool_image.is_none());
        assert!(ToolImage::new(source, "image/gif", bytes.clone()).is_none());
        assert!(ToolImage::new(source, "image/svg+xml", bytes).is_none());
    }
    assert!(ToolImage::new(source, "image/png", vec![]).is_none());
    assert!(ToolImage::new(source, "image/png", b"not an image".to_vec()).is_none());
    assert!(ToolImage::new(source, "image/jpeg", raster_bytes(image::ImageFormat::Png)).is_none());
}

fn assert_runtime_secret_is_redacted(
    value: &(impl serde::Serialize + std::fmt::Debug),
    secret: &str,
) {
    let serialized = serde_json::to_value(value).expect("request should serialize safely");
    let debug = format!("{value:?}");

    assert!(serialized.get("api_key_override").is_none());
    assert!(!serialized.to_string().contains(secret));
    assert!(!debug.contains(secret));
    assert!(debug.contains("<redacted>"));
}

#[test]
fn internal_chat_request_never_serializes_provider_credentials() {
    let request = ChatRequest {
        provider_kind: "provider-alpha".to_string(),
        model_name: "model-alpha".to_string(),
        prompt: "synthetic prompt".to_string(),
        api_key_override: Some("serialization-regression-secret".to_string()),
        base_url_override: Some("https://example.com".to_string()),
        system_prompt: None,
        temperature: None,
        top_p: None,
        max_output_tokens_override: None,
        response_format: None,
        extra_parameters_json: serde_json::json!({}),
        dispatch: None,
    };

    assert_runtime_secret_is_redacted(&request, "serialization-regression-secret");

    let seed = ChatRequestSeed {
        provider_kind: "provider-alpha".to_string(),
        model_name: "model-alpha".to_string(),
        api_key_override: Some("seed-regression-secret".to_string()),
        base_url_override: Some("https://example.com".to_string()),
        system_prompt: None,
        temperature: None,
        top_p: None,
        max_output_tokens_override: None,
        extra_parameters_json: serde_json::json!({}),
        dispatch: None,
    };
    assert_runtime_secret_is_redacted(&seed, "seed-regression-secret");

    let tool = ToolUseRequest {
        provider_kind: "provider-alpha".to_string(),
        model_name: "model-alpha".to_string(),
        api_key_override: Some("tool-regression-secret".to_string()),
        base_url_override: Some("https://example.com".to_string()),
        temperature: None,
        top_p: None,
        max_output_tokens_override: None,
        messages: Vec::new(),
        tools: Vec::new(),
        extra_parameters_json: serde_json::json!({}),
        require_tool_call: false,
        dispatch: None,
    };
    assert_runtime_secret_is_redacted(&tool, "tool-regression-secret");

    let embedding = EmbeddingRequest {
        provider_kind: "provider-alpha".to_string(),
        model_name: "model-alpha".to_string(),
        input: "synthetic input".to_string(),
        api_key_override: Some("embedding-regression-secret".to_string()),
        base_url_override: Some("https://example.com".to_string()),
        extra_parameters_json: serde_json::json!({}),
        dispatch: None,
    };
    assert_runtime_secret_is_redacted(&embedding, "embedding-regression-secret");

    let embedding_batch = EmbeddingBatchRequest {
        provider_kind: "provider-alpha".to_string(),
        model_name: "model-alpha".to_string(),
        inputs: vec!["synthetic input".to_string()],
        api_key_override: Some("batch-regression-secret".to_string()),
        base_url_override: Some("https://example.com".to_string()),
        extra_parameters_json: serde_json::json!({}),
        dispatch: None,
    };
    assert_runtime_secret_is_redacted(&embedding_batch, "batch-regression-secret");

    let vision = VisionRequest {
        provider_kind: "provider-alpha".to_string(),
        model_name: "model-alpha".to_string(),
        prompt: "synthetic prompt".to_string(),
        image_bytes: vec![0],
        mime_type: "image/png".to_string(),
        api_key_override: Some("vision-regression-secret".to_string()),
        base_url_override: Some("https://example.com".to_string()),
        system_prompt: None,
        temperature: None,
        top_p: None,
        max_output_tokens_override: None,
        extra_parameters_json: serde_json::json!({}),
        dispatch: None,
    };
    assert_runtime_secret_is_redacted(&vision, "vision-regression-secret");
}
