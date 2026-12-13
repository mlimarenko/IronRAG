//! Typed, non-secret witness for one serving process.
//!
//! This is an internal operator contract, not a public health surface. It is
//! intentionally free of addresses, ports, credentials and probe payloads.

use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::{
    app::state::AppState,
    interfaces::http::{health, router_support::ApiError},
    shared::release_identity::ReleaseIdentity,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BenchmarkWitnessResponse {
    pub startup_id: String,
    pub identity_sha256: String,
    pub service: String,
    pub version: String,
    pub environment: String,
    pub role: String,
    pub binary_sha256: String,
    pub resolved_config_sha256: String,
    pub runtime_resources_sha256: String,
    pub postgres: BenchmarkPostgresWitness,
    pub redis: BenchmarkRedisWitness,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BenchmarkPostgresWitness {
    pub deployment_id: String,
    pub instance_fingerprint_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BenchmarkRedisWitness {
    pub run_id_sha256: String,
    pub logical_db: i64,
}

pub(crate) fn unavailable() -> ApiError {
    ApiError::ServiceUnavailable {
        message: "benchmark witness is unavailable".to_string(),
        kind: "benchmark_witness_unavailable",
    }
}

/// Builds the same identity preflight, guard and endpoint publish.
pub(crate) fn snapshot(state: &AppState) -> Result<BenchmarkWitnessResponse, ApiError> {
    snapshot_with_identity(state, ReleaseIdentity::current())
}

/// Testable canonical identity seam. Production always passes
/// [`ReleaseIdentity::current`]; no runtime override exists.
pub(crate) fn snapshot_with_identity(
    state: &AppState,
    release_identity: ReleaseIdentity,
) -> Result<BenchmarkWitnessResponse, ApiError> {
    let witness = state.persistence.process_witness.snapshot();
    if !witness.ordinary_available() || witness.startup_id.is_empty() {
        return Err(unavailable());
    }
    let postgres = witness.postgres.identity().ok_or_else(unavailable)?;
    let redis = witness.redis.identity().ok_or_else(unavailable)?;
    let binary_sha256 = health::running_binary_sha256().ok_or_else(unavailable)?;
    let resolved_config_sha256 = health::resolved_config_sha256(state);
    let runtime_resources_sha256 = health::runtime_resources_sha256(&health::runtime_resources());
    let service = state.settings.service_name.clone();
    let version = release_identity.version().ok_or_else(unavailable)?.to_string();
    let environment = state.settings.environment.clone();
    let role = state.settings.service_role.clone();
    let identity_payload = serde_json::json!({
        "startupId": witness.startup_id.clone(),
        "service": service.clone(),
        "version": version.clone(),
        "environment": environment.clone(),
        "role": role.clone(),
        "binarySha256": binary_sha256.clone(),
        "resolvedConfigSha256": resolved_config_sha256.clone(),
        "runtimeResourcesSha256": runtime_resources_sha256.clone(),
        "postgres": {
            "deploymentId": postgres.deployment_id.clone(),
            "instanceFingerprintSha256": postgres.instance_discriminator_sha256.clone(),
        },
        "redis": {
            "runIdSha256": redis.run_id_sha256.clone(),
            "logicalDb": redis.logical_db,
        },
    });
    let identity_bytes = serde_json::to_vec(&identity_payload).map_err(|_| ApiError::Internal)?;
    let identity_sha256 = hex::encode(Sha256::digest(identity_bytes));
    Ok(BenchmarkWitnessResponse {
        startup_id: witness.startup_id,
        identity_sha256,
        service,
        version,
        environment,
        role,
        binary_sha256,
        resolved_config_sha256,
        runtime_resources_sha256,
        postgres: BenchmarkPostgresWitness {
            deployment_id: postgres.deployment_id.clone(),
            instance_fingerprint_sha256: postgres.instance_discriminator_sha256.clone(),
        },
        redis: BenchmarkRedisWitness {
            run_id_sha256: redis.run_id_sha256.clone(),
            logical_db: redis.logical_db,
        },
    })
}
