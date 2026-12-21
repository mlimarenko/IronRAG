use crate::{
    app::state::AppState,
    domains::{
        ai::AiBindingPurpose,
        catalog::CatalogLifecycleState,
        provider_profiles::{
            ProviderAuthScheme, ProviderBaseUrlMode, ProviderBaseUrlPolicy, ProviderCapabilities,
            ProviderCapabilityState, ProviderCredentialPolicy, ProviderCredentialValidationMode,
            ProviderModelDiscovery, ProviderModelDiscoveryMode, ProviderRuntimeProfile,
            ProviderStructuredOutputMode, ProviderTokenLimitParameter,
        },
    },
    infra::repositories::iam_repository,
    interfaces::http::{
        auth::AuthContext,
        authorization::{authorize_workspace_discovery, library_discovery_ids},
        router_support::ApiError,
    },
    services::catalog_service::{CatalogService, SearchCatalogLibraryPage},
    services::iam::service::BootstrapStatusOutcome,
};
use ironrag_contracts::{
    auth::{
        BootstrapAiSetup, BootstrapCredentialSource, BootstrapProviderBinding,
        BootstrapProviderBindingBundle, BootstrapStatus, UiLocale,
    },
    provider::{
        ProviderAuthScheme as ContractProviderAuthScheme,
        ProviderBaseUrlMode as ContractProviderBaseUrlMode,
        ProviderBaseUrlPolicy as ContractProviderBaseUrlPolicy,
        ProviderCapabilities as ContractProviderCapabilities,
        ProviderCapabilityState as ContractProviderCapabilityState,
        ProviderCredentialPolicy as ContractProviderCredentialPolicy,
        ProviderCredentialValidationMode as ContractProviderCredentialValidationMode,
        ProviderModelDiscovery as ContractProviderModelDiscovery,
        ProviderModelDiscoveryMode as ContractProviderModelDiscoveryMode,
        ProviderModelDiscoveryPath as ContractProviderModelDiscoveryPath,
        ProviderRuntimeProfile as ContractProviderRuntimeProfile,
        ProviderStructuredOutputMode as ContractProviderStructuredOutputMode,
        ProviderTokenLimitParameter as ContractProviderTokenLimitParameter,
    },
    shell::{LibrarySummary, ShellBootstrap, ShellRole, ShellViewer, WorkspaceSummary},
};

use crate::infra::repositories::iam_repository::SystemRole;

const SHELL_BOOTSTRAP_LIBRARY_LIMIT: u32 = 8;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ShellSelection {
    pub active_workspace_id: Option<uuid::Uuid>,
    pub active_library_id: Option<uuid::Uuid>,
}

pub(crate) async fn build_shell_bootstrap(
    state: &AppState,
    auth: &AuthContext,
    selection: ShellSelection,
) -> Result<ShellBootstrap, ApiError> {
    let workspaces = state
        .application_services
        .catalog
        .list_workspaces(state, None)
        .await?
        .into_iter()
        .filter(|workspace| authorize_workspace_discovery(auth, workspace.id).is_ok())
        .collect::<Vec<_>>();

    let active_workspace_id = selection
        .active_workspace_id
        .filter(|workspace_id| workspaces.iter().any(|workspace| workspace.id == *workspace_id))
        .or(auth.workspace_id.filter(|workspace_id| {
            workspaces.iter().any(|workspace| workspace.id == *workspace_id)
        }))
        .or_else(|| workspaces.first().map(|workspace| workspace.id));

    let library_page = if let Some(workspace_id) = active_workspace_id {
        let visible_library_ids = library_discovery_ids(auth, workspace_id);
        Some(
            CatalogService
                .search_library_page(
                    state,
                    SearchCatalogLibraryPage {
                        workspace_id,
                        search: None,
                        visible_library_ids: visible_library_ids.as_deref(),
                        pinned_library_id: selection.active_library_id,
                        offset: 0,
                        limit: SHELL_BOOTSTRAP_LIBRARY_LIMIT,
                    },
                )
                .await?,
        )
    } else {
        None
    };
    let library_total_count =
        library_page.as_ref().and_then(|page| u64::try_from(page.total_count).ok()).unwrap_or(0);
    let libraries =
        cap_shell_bootstrap_libraries(library_page.map_or_else(Vec::new, |page| page.items));
    let active_library_id = libraries.first().map(|library| library.id);

    let user =
        iam_repository::get_user_by_principal_id(&state.persistence.postgres, auth.principal_id)
            .await
            .map_err(|e| ApiError::internal_with_log(e, "internal"))?
            .ok_or(ApiError::Unauthorized)?;

    // The shell role is the persisted system role stored on the user (it gates
    // the UI capability matrix). `is_admin` mirrors the auth context's
    // system-admin flag, which is grant-derived and remains the server-side
    // authorization boundary.
    let role = map_shell_role(user.system_role());
    let is_admin = matches!(role, ShellRole::Admin);

    Ok(ShellBootstrap {
        viewer: ShellViewer {
            principal_id: auth.principal_id,
            login: user.login,
            display_name: user.display_name,
            access_label: shell_role_access_label(role).to_string(),
            role,
            is_admin,
        },
        locale: parse_ui_locale(&state.ui_runtime.default_locale),
        workspaces: workspaces
            .into_iter()
            .map(|workspace| WorkspaceSummary {
                id: workspace.id,
                slug: workspace.slug,
                name: workspace.display_name,
                lifecycle_state: catalog_lifecycle_label(&workspace.lifecycle_state).to_string(),
            })
            .collect(),
        active_workspace_id,
        libraries: libraries
            .into_iter()
            .map(|library| {
                let ingestion_ready = library.ingestion_readiness.ready;
                let query_ready =
                    shell_library_query_ready(&library.runtime_readiness.missing_binding_purposes);
                let missing_binding_purposes = library.runtime_readiness.missing_binding_purposes;
                LibrarySummary {
                    id: library.id,
                    workspace_id: library.workspace_id,
                    slug: library.slug,
                    name: library.display_name,
                    description: library.description,
                    lifecycle_state: catalog_lifecycle_label(&library.lifecycle_state).to_string(),
                    ingestion_ready,
                    missing_binding_purposes,
                    query_ready: Some(query_ready),
                }
            })
            .collect(),
        library_total_count,
        active_library_id,
        workspace_memberships: Vec::new(),
        effective_grants: Vec::new(),
        capabilities: Vec::new(),
        warnings: Vec::new(),
    })
}

fn cap_shell_bootstrap_libraries<T>(mut libraries: Vec<T>) -> Vec<T> {
    libraries.truncate(SHELL_BOOTSTRAP_LIBRARY_LIMIT as usize);
    libraries
}

const fn map_shell_role(role: SystemRole) -> ShellRole {
    match role {
        SystemRole::Viewer => ShellRole::Viewer,
        SystemRole::Operator => ShellRole::Operator,
        SystemRole::Admin => ShellRole::Admin,
    }
}

const fn shell_role_access_label(role: ShellRole) -> &'static str {
    match role {
        ShellRole::Admin => "Admin",
        ShellRole::Operator => "Operator",
        ShellRole::Viewer => "Viewer",
    }
}

pub(crate) fn parse_ui_locale(locale: &str) -> UiLocale {
    match locale.trim().to_ascii_lowercase().as_str() {
        "ru" => UiLocale::Ru,
        _ => UiLocale::En,
    }
}

const fn map_contract_provider_auth_scheme(
    value: ProviderAuthScheme,
) -> ContractProviderAuthScheme {
    match value {
        ProviderAuthScheme::Bearer => ContractProviderAuthScheme::Bearer,
        ProviderAuthScheme::RawAuthorization => ContractProviderAuthScheme::RawAuthorization,
        ProviderAuthScheme::AnthropicApiKey => ContractProviderAuthScheme::AnthropicApiKey,
        ProviderAuthScheme::GoogleApiKey => ContractProviderAuthScheme::GoogleApiKey,
    }
}

const fn map_contract_provider_token_limit_parameter(
    value: ProviderTokenLimitParameter,
) -> ContractProviderTokenLimitParameter {
    match value {
        ProviderTokenLimitParameter::MaxCompletionTokens => {
            ContractProviderTokenLimitParameter::MaxCompletionTokens
        }
        ProviderTokenLimitParameter::MaxTokens => ContractProviderTokenLimitParameter::MaxTokens,
    }
}

const fn map_contract_provider_structured_output_mode(
    value: ProviderStructuredOutputMode,
) -> ContractProviderStructuredOutputMode {
    match value {
        ProviderStructuredOutputMode::JsonSchema => {
            ContractProviderStructuredOutputMode::JsonSchema
        }
        ProviderStructuredOutputMode::JsonObject => {
            ContractProviderStructuredOutputMode::JsonObject
        }
        ProviderStructuredOutputMode::PromptOnlyJsonObject => {
            ContractProviderStructuredOutputMode::PromptOnlyJsonObject
        }
        ProviderStructuredOutputMode::Unsupported => {
            ContractProviderStructuredOutputMode::Unsupported
        }
    }
}

fn map_contract_provider_runtime_profile(
    value: &ProviderRuntimeProfile,
) -> ContractProviderRuntimeProfile {
    ContractProviderRuntimeProfile {
        kind: value.kind.clone(),
        auth_scheme: map_contract_provider_auth_scheme(value.auth_scheme),
        token_limit_parameter: map_contract_provider_token_limit_parameter(
            value.token_limit_parameter,
        ),
        structured_output: map_contract_provider_structured_output_mode(value.structured_output),
        chat_path: value.chat_path.clone(),
        tool_protocol: value.tool_protocol,
        embeddings_path: value.embeddings_path.clone(),
        decision_path: value.decision_path.clone(),
        models_path: value.models_path.clone(),
    }
}

const fn map_contract_provider_base_url_mode(
    value: ProviderBaseUrlMode,
) -> ContractProviderBaseUrlMode {
    match value {
        ProviderBaseUrlMode::Fixed => ContractProviderBaseUrlMode::Fixed,
        ProviderBaseUrlMode::Required => ContractProviderBaseUrlMode::Required,
        ProviderBaseUrlMode::Optional => ContractProviderBaseUrlMode::Optional,
    }
}

const fn map_contract_provider_credential_validation_mode(
    value: ProviderCredentialValidationMode,
) -> ContractProviderCredentialValidationMode {
    match value {
        ProviderCredentialValidationMode::ChatRoundTrip => {
            ContractProviderCredentialValidationMode::ChatRoundTrip
        }
        ProviderCredentialValidationMode::ModelList => {
            ContractProviderCredentialValidationMode::ModelList
        }
        ProviderCredentialValidationMode::None => ContractProviderCredentialValidationMode::None,
    }
}

fn map_contract_provider_credential_policy(
    value: &ProviderCredentialPolicy,
) -> ContractProviderCredentialPolicy {
    ContractProviderCredentialPolicy {
        api_key_required: value.api_key_required,
        base_url_required: value.base_url_required,
        base_url_mode: map_contract_provider_base_url_mode(value.base_url_mode),
        validation_mode: map_contract_provider_credential_validation_mode(value.validation_mode),
    }
}

fn map_contract_provider_base_url_policy(
    value: &ProviderBaseUrlPolicy,
) -> ContractProviderBaseUrlPolicy {
    ContractProviderBaseUrlPolicy {
        allow_override: value.allow_override,
        require_https: value.require_https,
        allow_private_network: value.allow_private_network,
        trim_suffixes: value.trim_suffixes.clone(),
    }
}

const fn map_contract_provider_model_discovery_mode(
    value: ProviderModelDiscoveryMode,
) -> ContractProviderModelDiscoveryMode {
    match value {
        ProviderModelDiscoveryMode::Shared => ContractProviderModelDiscoveryMode::Shared,
        ProviderModelDiscoveryMode::Credential => ContractProviderModelDiscoveryMode::Credential,
        ProviderModelDiscoveryMode::Unsupported => ContractProviderModelDiscoveryMode::Unsupported,
    }
}

fn map_contract_provider_model_discovery(
    value: &ProviderModelDiscovery,
) -> ContractProviderModelDiscovery {
    ContractProviderModelDiscovery {
        mode: map_contract_provider_model_discovery_mode(value.mode),
        paths: value
            .paths
            .iter()
            .map(|path| ContractProviderModelDiscoveryPath {
                capability_kind: path.capability_kind,
                path: path.path.clone(),
            })
            .collect(),
        listed_pricing_currency: value.listed_pricing_currency.clone(),
    }
}

const fn map_contract_provider_capability_state(
    value: ProviderCapabilityState,
) -> ContractProviderCapabilityState {
    match value {
        ProviderCapabilityState::Supported => ContractProviderCapabilityState::Supported,
        ProviderCapabilityState::Unsupported => ContractProviderCapabilityState::Unsupported,
        ProviderCapabilityState::Unknown => ContractProviderCapabilityState::Unknown,
    }
}

fn map_contract_provider_capabilities(
    value: &ProviderCapabilities,
) -> ContractProviderCapabilities {
    ContractProviderCapabilities {
        chat: map_contract_provider_capability_state(value.chat),
        embeddings: map_contract_provider_capability_state(value.embeddings),
        vision: map_contract_provider_capability_state(value.vision),
        streaming: map_contract_provider_capability_state(value.streaming),
        tools: map_contract_provider_capability_state(value.tools),
        model_discovery: map_contract_provider_capability_state(value.model_discovery),
        decision: map_contract_provider_capability_state(value.decision),
        flex_tier: map_contract_provider_capability_state(value.flex_tier),
    }
}

pub(crate) fn to_bootstrap_contract(value: &BootstrapStatusOutcome) -> BootstrapStatus {
    let ai_setup = value.ai_setup.as_ref().map(|descriptor| BootstrapAiSetup {
        binding_bundles: descriptor
            .binding_bundles
            .iter()
            .map(|bundle| BootstrapProviderBindingBundle {
                provider_catalog_id: bundle.provider_catalog_id,
                provider_kind: bundle.provider_kind.clone(),
                display_name: bundle.display_name.clone(),
                credential_source: match bundle.credential_source {
                    crate::services::ai_catalog_service::BootstrapAiCredentialSource::Missing => {
                        BootstrapCredentialSource::Missing
                    }
                    crate::services::ai_catalog_service::BootstrapAiCredentialSource::Env => {
                        BootstrapCredentialSource::Env
                    }
                },
                default_base_url: bundle.default_base_url.clone(),
                api_key_required: bundle.api_key_required,
                base_url_required: bundle.base_url_required,
                credential_policy: map_contract_provider_credential_policy(
                    &bundle.credential_policy,
                ),
                base_url_policy: map_contract_provider_base_url_policy(&bundle.base_url_policy),
                model_discovery: map_contract_provider_model_discovery(&bundle.model_discovery),
                capabilities: map_contract_provider_capabilities(&bundle.capabilities),
                runtime: map_contract_provider_runtime_profile(&bundle.runtime),
                ui_hints: bundle.ui_hints.clone(),
                bindings: bundle
                    .bindings
                    .iter()
                    .map(|binding| BootstrapProviderBinding {
                        binding_purpose: binding.binding_purpose,
                        model_catalog_id: binding.model_catalog_id,
                        model_name: binding.model_name.clone(),
                        system_prompt: binding.system_prompt.clone(),
                        temperature: binding.temperature,
                        top_p: binding.top_p,
                        max_output_tokens_override: binding.max_output_tokens_override,
                    })
                    .collect(),
            })
            .collect(),
    });
    BootstrapStatus {
        setup_required: value.setup_required,
        sso_available: value.sso_available,
        telemetry_enabled: value.telemetry_enabled,
        ai_setup,
    }
}

const fn catalog_lifecycle_label(value: &CatalogLifecycleState) -> &'static str {
    match value {
        CatalogLifecycleState::Active => "active",
        CatalogLifecycleState::Disabled => "disabled",
        CatalogLifecycleState::Archived => "archived",
    }
}

fn shell_library_query_ready(missing: &[AiBindingPurpose]) -> bool {
    !missing.iter().any(|purpose| {
        matches!(
            purpose,
            AiBindingPurpose::EmbedChunk
                | AiBindingPurpose::QueryCompile
                | AiBindingPurpose::QueryAnswer
                | AiBindingPurpose::Agent
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LARGE_LIBRARY_SET_SIZE: usize = 2_154;

    #[test]
    fn shell_bootstrap_library_set_stays_capped() {
        let libraries =
            cap_shell_bootstrap_libraries((0..LARGE_LIBRARY_SET_SIZE).collect::<Vec<_>>());

        assert_eq!(libraries.len(), SHELL_BOOTSTRAP_LIBRARY_LIMIT as usize);
        assert_eq!(libraries.first(), Some(&0));
    }

    #[test]
    fn shell_query_readiness_blocks_on_required_query_and_agent_purposes() {
        assert!(shell_library_query_ready(&[AiBindingPurpose::ExtractText]));
        assert!(!shell_library_query_ready(&[AiBindingPurpose::QueryCompile]));
        assert!(!shell_library_query_ready(&[AiBindingPurpose::QueryAnswer]));
        assert!(!shell_library_query_ready(&[AiBindingPurpose::EmbedChunk]));
        assert!(!shell_library_query_ready(&[AiBindingPurpose::Agent]));
        assert!(shell_library_query_ready(&[]));
    }
}
