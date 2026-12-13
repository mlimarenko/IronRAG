//! One serving-process witness for the connections that answer queries.
//!
//! This is deliberately not a cluster or configuration reconstruction. A
//! physical connection is observed at the owner that creates it, and the
//! process receipt is available only while every observed connection agrees.

use std::{
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Context as _;
use redis::aio::{ConnectionLike, MultiplexedConnection};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::observability::{DatabaseInstanceIdentity, read_database_instance_identity};

const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(2);

tokio::task_local! {
    static ORDINARY_GUARD_UNOBSERVABLE: Arc<AtomicBool>;
}

/// Tracks unverifiable Redis connections for one guarded request.
pub async fn scope_ordinary_guard<F>(flag: Arc<AtomicBool>, future: F) -> F::Output
where
    F: Future,
{
    ORDINARY_GUARD_UNOBSERVABLE.scope(flag, future).await
}

/// Withholds this request's receipt without invalidating the process identity.
pub fn mark_ordinary_unobservable() {
    let _ = ORDINARY_GUARD_UNOBSERVABLE.try_with(|flag| flag.store(true, Ordering::SeqCst));
}

#[must_use]
pub fn ordinary_guard_active() -> bool {
    ORDINARY_GUARD_UNOBSERVABLE.try_with(|_| ()).is_ok()
}

/// Checks Redis identity before the caller's first command.
pub async fn witnessed_multiplexed_connection(
    client: &redis::Client,
    witness: Option<&Arc<ProcessWitness>>,
    context: &'static str,
) -> anyhow::Result<MultiplexedConnection> {
    let mut connection = match client.get_multiplexed_async_connection().await {
        Ok(connection) => connection,
        Err(error) => {
            // A cache miss can still lead to a successful response.
            mark_ordinary_unobservable();
            return Err(error).context(context);
        }
    };
    if let Some(witness) = witness
        && !witness.observe_redis(&mut connection).await
    {
        mark_ordinary_unobservable();
    }
    Ok(connection)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PostgresWitness {
    pub deployment_id: String,
    pub instance_discriminator_sha256: String,
    pub postmaster_started_at: Option<String>,
}

impl PostgresWitness {
    fn from_identity(identity: DatabaseInstanceIdentity) -> Option<Self> {
        let address = identity.server_address?;
        let port = identity.server_port?;
        let discriminator = format!("{address}:{port}");
        Some(Self {
            deployment_id: identity.deployment_id,
            instance_discriminator_sha256: hex::encode(Sha256::digest(discriminator.as_bytes())),
            postmaster_started_at: identity.postmaster_started_at,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RedisWitness {
    pub run_id_sha256: String,
    pub logical_db: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DependencyWitness<T> {
    identity: Option<T>,
    drifted: bool,
    unidentified: bool,
}

impl<T: Clone + PartialEq> DependencyWitness<T> {
    #[must_use]
    pub fn identity(&self) -> Option<&T> {
        self.identity.as_ref()
    }

    #[must_use]
    pub const fn drifted(&self) -> bool {
        self.drifted
    }

    #[must_use]
    pub const fn unidentified(&self) -> bool {
        self.unidentified
    }

    #[must_use]
    pub fn available(&self) -> bool {
        self.identity.is_some() && !self.drifted && !self.unidentified
    }

    fn observe(&mut self, identity: Option<T>) {
        match identity {
            None => self.unidentified = true,
            Some(identity) => match &self.identity {
                None => self.identity = Some(identity),
                Some(first) if first != &identity => self.drifted = true,
                Some(_) => {}
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProcessWitnessSnapshot {
    pub startup_id: String,
    pub postgres: DependencyWitness<PostgresWitness>,
    pub redis: DependencyWitness<RedisWitness>,
}

impl ProcessWitnessSnapshot {
    #[must_use]
    pub fn ordinary_available(&self) -> bool {
        self.postgres.available() && self.redis.available()
    }
}

#[derive(Debug)]
pub struct ProcessWitness {
    snapshot: Mutex<ProcessWitnessSnapshot>,
}

impl Default for ProcessWitness {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessWitness {
    #[must_use]
    pub fn new() -> Self {
        Self {
            snapshot: Mutex::new(ProcessWitnessSnapshot {
                startup_id: Uuid::now_v7().to_string(),
                ..ProcessWitnessSnapshot::default()
            }),
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> ProcessWitnessSnapshot {
        self.lock().clone()
    }

    /// Observes one freshly opened main-pool connection without failing it.
    pub async fn observe_postgres(&self, connection: &mut PgConnection) {
        let identity = match tokio::time::timeout(
            OBSERVATION_TIMEOUT,
            read_database_instance_identity(connection),
        )
        .await
        {
            Ok(Ok(identity)) => PostgresWitness::from_identity(identity),
            _ => None,
        };
        self.lock().postgres.observe(identity);
    }

    /// Observes one cache connection on the same socket that will serve cache
    /// commands and reports whether the identity was attested. A denied or
    /// unsupported `INFO`/`CLIENT INFO` makes the process receipt unavailable,
    /// but inside a guarded request it invalidates only that request, so one
    /// transient failure cannot poison an otherwise attested process.
    pub async fn observe_redis<C>(&self, connection: &mut C) -> bool
    where
        C: ConnectionLike + Send,
    {
        let identity = observe_redis_identity(connection).await;
        let attested = identity.is_some();
        if attested || !ordinary_guard_active() {
            self.lock().redis.observe(identity);
        }
        attested
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ProcessWitnessSnapshot> {
        self.snapshot.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn seed_for_tests(&self, postgres: PostgresWitness, redis: RedisWitness) {
        let mut snapshot = self.lock();
        if snapshot.startup_id.is_empty() {
            snapshot.startup_id = Uuid::now_v7().to_string();
        }
        snapshot.postgres.observe(Some(postgres));
        snapshot.redis.observe(Some(redis));
    }
}

async fn observe_redis_identity<C>(connection: &mut C) -> Option<RedisWitness>
where
    C: ConnectionLike + Send,
{
    let (info, client_info): (String, String) = tokio::time::timeout(
        OBSERVATION_TIMEOUT,
        redis::pipe().cmd("INFO").arg("server").cmd("CLIENT").arg("INFO").query_async(connection),
    )
    .await
    .ok()?
    .ok()?;
    parse_redis_witness(&info, &client_info)
}

fn parse_redis_witness(info: &str, client_info: &str) -> Option<RedisWitness> {
    let run_id = info.lines().find_map(|line| line.strip_prefix("run_id:"))?.trim();
    if run_id.len() != 40 || !run_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let logical_db =
        client_info.split_whitespace().find_map(|field| field.strip_prefix("db="))?.parse().ok()?;
    Some(RedisWitness { run_id_sha256: hex::encode(Sha256::digest(run_id.as_bytes())), logical_db })
}

#[cfg(test)]
mod tests {
    use super::{DependencyWitness, ProcessWitnessSnapshot, RedisWitness, parse_redis_witness};

    fn redis(run_id: &str, logical_db: i64) -> RedisWitness {
        RedisWitness { run_id_sha256: format!("hash:{run_id}"), logical_db }
    }

    #[test]
    fn absent_postgres_instance_discriminator_is_unavailable() {
        use crate::observability::DatabaseInstanceIdentity;

        let base = DatabaseInstanceIdentity {
            deployment_id: "deployment".to_string(),
            server_address: Some("10.0.0.1".to_string()),
            server_port: Some(5432),
            postmaster_started_at: Some("start".to_string()),
        };
        assert!(super::PostgresWitness::from_identity(base.clone()).is_some());
        let mut absent = base.clone();
        absent.server_address = None;
        assert!(super::PostgresWitness::from_identity(absent).is_none());
        let mut absent_port = base;
        absent_port.server_port = None;
        assert!(super::PostgresWitness::from_identity(absent_port).is_none());
    }

    #[test]
    fn same_identity_on_another_connection_is_not_drift() {
        let mut witness = DependencyWitness::default();
        witness.observe(Some(redis("a", 0)));
        witness.observe(Some(redis("a", 0)));
        assert!(witness.available());
        assert!(!witness.drifted());
    }

    #[test]
    fn a_b_a_is_drift_even_after_returning_to_the_first_identity() {
        let mut witness = DependencyWitness::default();
        witness.observe(Some(redis("a", 0)));
        witness.observe(Some(redis("b", 0)));
        witness.observe(Some(redis("a", 0)));
        assert!(witness.drifted());
        assert!(!witness.available());
    }

    #[test]
    fn an_unidentified_connection_makes_the_receipt_unavailable() {
        let mut witness = DependencyWitness::default();
        witness.observe(Some(redis("a", 0)));
        witness.observe(None);
        assert!(witness.unidentified());
        assert!(!witness.available());
    }

    #[test]
    fn absent_witness_is_not_available() {
        assert!(!ProcessWitnessSnapshot::default().ordinary_available());
    }

    #[tokio::test]
    #[ignore = "requires local PostgreSQL and IRONRAG_DATABASE_URL"]
    async fn main_pool_connection_is_witnessed_from_its_own_socket() {
        use std::sync::Arc;

        use sqlx::postgres::PgPoolOptions;

        let database_url = std::env::var("IRONRAG_DATABASE_URL")
            .expect("IRONRAG_DATABASE_URL must point at the local fixture");
        let witness = Arc::new(super::ProcessWitness::new());
        let after_connect_witness = Arc::clone(&witness);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .after_connect(move |connection, _| {
                let witness = Arc::clone(&after_connect_witness);
                Box::pin(async move {
                    witness.observe_postgres(connection).await;
                    Ok::<(), sqlx::Error>(())
                })
            })
            .connect(&database_url)
            .await
            .expect("connect PostgreSQL fixture");
        let _: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&pool)
            .await
            .expect("query PostgreSQL fixture");
        let snapshot = witness.snapshot();
        assert!(snapshot.postgres.available(), "main pool connection must be witnessed");
        assert_eq!(
            crate::observability::resolve_deployment_id(&pool).await,
            snapshot.postgres.identity().map(|identity| identity.deployment_id.clone())
        );
        assert!(!snapshot.ordinary_available(), "Redis is not observed in this test");
        pool.close().await;
    }

    #[test]
    fn redis_witness_requires_run_id_and_logical_db() {
        let info = "redis_version:8.10.2\nrun_id:0123456789abcdef0123456789abcdef01234567\n";
        let client = "id=1 addr=127.0.0.1:1 db=3 name= lib-name= lib-ver=\n";
        let witness = parse_redis_witness(info, client).expect("identity");
        assert_eq!(witness.logical_db, 3);
        assert_eq!(witness.run_id_sha256.len(), 64);
        assert!(parse_redis_witness("run_id:short\n", client).is_none());
        assert!(parse_redis_witness(info, "id=1 addr=127.0.0.1:1").is_none());
    }
}
