//! Canonical purpose-eligibility gate for AI bindings (IRG-182).
//!
//! `validate_binding_target` is the one validation both the write path
//! (`binding_operations`) and the read path (`runtime_resolution`) call
//! before a binding may be stored or resolved. A decision provider
//! (`capabilities.decision` supported) may store or activate a binding only
//! for a decision purpose (`AiBindingPurpose::is_decision`); a chat model
//! stays eligible for a decision purpose through its own
//! `allowed_binding_purposes`. Both decision purposes are shipped:
//! `query_rerank` by IRG-187 and `graph_entity_type` by IRG-185, so no
//! decision purpose fails closed here any more.

use super::*;

/// The provider account, model and purpose a binding write or read targets.
pub(super) struct BindingTarget<'a> {
    pub(super) purpose: AiBindingPurpose,
    pub(super) provider: &'a ProviderCatalogEntry,
    pub(super) model: &'a ModelCatalogEntry,
    pub(super) account_credential_state: &'a str,
}

/// Validates a binding target in the fixed order the plan specifies: model
/// ownership, provider/model lifecycle, account credential state, the
/// purpose-capability rule, and the model's own allowed-purpose contract.
pub(super) fn validate_binding_target(target: BindingTarget<'_>) -> Result<(), ApiError> {
    let BindingTarget { purpose, provider, model, account_credential_state } = target;
    if model.provider_catalog_id != provider.id {
        return Err(ApiError::BadRequest(
            "binding links a provider account to a model from another provider".to_string(),
        ));
    }
    if provider.lifecycle_state == "disabled" {
        return Err(ApiError::BadRequest("provider is disabled".to_string()));
    }
    if model.lifecycle_state == "disabled" {
        return Err(ApiError::BadRequest("model is disabled".to_string()));
    }
    if account_credential_state != "active" {
        return Err(ApiError::BadRequest("provider account is not active".to_string()));
    }
    validate_purpose_capability(purpose, provider)?;
    validate_model_runtime_for_purpose(purpose, provider, &model.metadata_json)?;
    validate_model_binding_purpose(purpose, model)?;
    Ok(())
}

/// Whether `provider` is a decision-only runtime (`typesafe_system_one`).
/// Multi-capability providers such as `NVIDIA NIM` or `LiteLLM` declare
/// `capabilities.decision == Supported` alongside chat/embeddings and may serve
/// generative purposes through their generative models.
fn is_decision_only_provider(provider: &ProviderCatalogEntry) -> bool {
    provider.profile.runtime.kind == TYPESAFE_SYSTEM_ONE_RUNTIME_KIND
        || (provider.capabilities.decision == ProviderCapabilityState::Supported
            && provider.capabilities.chat == ProviderCapabilityState::Unsupported
            && provider.capabilities.embeddings == ProviderCapabilityState::Unsupported)
}

/// A decision-only provider may serve only a decision purpose. A generative or
/// multi-capability provider is unaffected: nothing here blocks it from
/// serving any purpose its models allow, decision purposes included — a fast
/// chat model stays a valid alternative for `graph_entity_type`/`query_rerank`
/// through its own `allowed_binding_purposes`.
fn validate_purpose_capability(
    purpose: AiBindingPurpose,
    provider: &ProviderCatalogEntry,
) -> Result<(), ApiError> {
    if is_decision_only_provider(provider) && !purpose.is_decision() {
        return Err(ApiError::BadRequest(format!(
            "a decision-only provider cannot serve {}; bind it to query_rerank or graph_entity_type",
            binding_purpose_key(purpose)
        )));
    }
    Ok(())
}

/// A model declaring `metadataJson.runtimeKind == "typesafe_system_one"` may
/// exist only on a provider with `capabilities.decision == Supported` and may
/// serve only decision purposes (`query_rerank`, `graph_entity_type`).
fn validate_model_runtime_for_purpose(
    purpose: AiBindingPurpose,
    provider: &ProviderCatalogEntry,
    metadata_json: &serde_json::Value,
) -> Result<(), ApiError> {
    let is_decision_model = crate::domains::provider_profiles::model_runtime_kind(metadata_json)
        .map_err(ApiError::BadRequest)?
        == Some(TYPESAFE_SYSTEM_ONE_RUNTIME_KIND);
    if !is_decision_model {
        return Ok(());
    }
    if provider.capabilities.decision != ProviderCapabilityState::Supported {
        return Err(ApiError::BadRequest(format!(
            "provider {} does not support decision runtime models",
            provider.provider_kind
        )));
    }
    if !purpose.is_decision() {
        return Err(ApiError::BadRequest(format!(
            "a decision runtime model cannot serve {}; bind it to query_rerank or graph_entity_type",
            binding_purpose_key(purpose)
        )));
    }
    Ok(())
}

/// The same purpose-capability rule as `validate_binding_target`, applied to
/// a model's full allowed-purpose list on create/update: a decision provider
/// or decision-runtime model must not gain a generative purpose.
pub(super) fn validate_model_purposes_for_provider_and_metadata(
    provider: &ProviderCatalogEntry,
    purposes: &[AiBindingPurpose],
    metadata_json: &serde_json::Value,
) -> Result<(), ApiError> {
    for purpose in purposes {
        validate_purpose_capability(*purpose, provider)?;
        validate_model_runtime_for_purpose(*purpose, provider, metadata_json)?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn validate_model_purposes_for_provider(
    provider: &ProviderCatalogEntry,
    purposes: &[AiBindingPurpose],
) -> Result<(), ApiError> {
    validate_model_purposes_for_provider_and_metadata(provider, purposes, &serde_json::json!({}))
}
