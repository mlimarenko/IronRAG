use super::*;

#[test]
fn binary_embeddings_reject_invalid_components_before_binding() {
    assert!(pg_embedding(&[]).is_err());
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(pg_embedding(&[1.0, bad]).is_err());
    }
}

#[tokio::test]
#[ignore = "requires local postgres service with pgvector"]
async fn binary_vector_bulk_upsert_and_read_roundtrip() -> anyhow::Result<()> {
    let settings = crate::app::config::Settings::from_env()?;
    let database = temp_postgres_database::TempPostgresDatabase::create_empty(
        &settings.database_url,
        "vector_upsert",
    )
    .await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&database.database_url)
        .await?;
    let result = async {
        sqlx::query("create extension vector").execute(&pool).await?;
        for (dim, storage) in [(3, "vector"), (2001, "halfvec")] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "create table chunk_vectors (
                    key text, vector_id uuid, workspace_id uuid, library_id uuid,
                    chunk_id uuid, revision_id uuid, embedding_model_key text, vector_kind text,
                    dimensions integer, embedding {storage}({dim}), freshness_generation bigint,
                    created_at timestamptz, occurred_at timestamptz, occurred_until timestamptz,
                    unique (library_id, chunk_id, revision_id, embedding_model_key, vector_kind, freshness_generation)
                )"
            )))
            .execute(&pool)
            .await?;
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "create table entity_vectors (
                    key text, vector_id uuid, workspace_id uuid, library_id uuid, entity_id uuid,
                    embedding_model_key text, vector_kind text, dimensions integer,
                    embedding {storage}({dim}), freshness_generation bigint, created_at timestamptz,
                    unique (library_id, entity_id, embedding_model_key, vector_kind, freshness_generation)
                )"
            )))
            .execute(&pool)
            .await?;
            let mut chunk = KnowledgeChunkVectorRow {
                vector_id: Uuid::new_v4(),
                workspace_id: Uuid::new_v4(),
                library_id: Uuid::new_v4(),
                chunk_id: Uuid::new_v4(),
                revision_id: Uuid::new_v4(),
                embedding_model_key: "profile".into(),
                vector_kind: "chunk".into(),
                dimensions: dim,
                vector: vec![0.5; dim as usize],
                freshness_generation: 1,
                created_at: Timestamp::now().truncate_to_micros(),
                occurred_at: Some("1970-01-01T01:59:59.999999+02:00".parse()?),
                occurred_until: None,
            };
            let mut entity = KnowledgeEntityVectorRow {
                vector_id: Uuid::new_v4(),
                workspace_id: chunk.workspace_id,
                library_id: chunk.library_id,
                entity_id: Uuid::new_v4(),
                embedding_model_key: "profile".into(),
                vector_kind: "entity".into(),
                dimensions: dim,
                vector: vec![0.5; dim as usize],
                freshness_generation: 1,
                created_at: chunk.created_at,
            };
            for value in [0.5, -0.25] {
                chunk.vector.fill(value);
                entity.vector.fill(value);
                PgSearchStore::upsert_chunk_vectors_in_relation_bulk_with_executor(
                    "chunk_vectors", &[&chunk], &pool,
                )
                .await?;
                PgSearchStore::upsert_entity_vectors_in_relation_bulk_with_executor(
                    "entity_vectors", &[&entity], &pool,
                )
                .await?;
                let chunk_row = sqlx::query_as::<_, PgChunkVectorRow>(
                    "select vector_id, workspace_id, library_id, chunk_id, revision_id,
                     embedding_model_key, vector_kind, dimensions, embedding::vector as embedding,
                     freshness_generation, created_at, occurred_at, occurred_until from chunk_vectors",
                )
                .fetch_one(&pool)
                .await?;
                let entity_row = sqlx::query_as::<_, PgEntityVectorRow>(
                    "select vector_id, workspace_id, library_id, entity_id, embedding_model_key,
                     vector_kind, dimensions, embedding::vector as embedding, freshness_generation,
                     created_at from entity_vectors",
                )
                .fetch_one(&pool)
                .await?;
                let stored_chunk = chunk_vector_from_pg(chunk_row);
                let stored_entity = entity_vector_from_pg(entity_row);
                assert_eq!(stored_chunk.vector, chunk.vector);
                assert_eq!(stored_entity.vector, entity.vector);
                assert_eq!(stored_chunk.created_at, chunk.created_at);
                assert_eq!(stored_entity.created_at, entity.created_at);
                assert_eq!(stored_chunk.occurred_at.map(Timestamp::unix_micros), Some(-1));
                assert_eq!(stored_chunk.occurred_until, None);
            }
            sqlx::query("drop table chunk_vectors, entity_vectors").execute(&pool).await?;
        }
        Ok(())
    }
    .await;
    pool.close().await;
    database.drop().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres service with pgvector"]
async fn filtered_hnsw_configuration_is_bounded_and_transaction_local() -> anyhow::Result<()> {
    let settings = crate::app::config::Settings::from_env()?;
    let database = temp_postgres_database::TempPostgresDatabase::create_empty(
        &settings.database_url,
        "vector_settings",
    )
    .await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&database.database_url)
        .await?;
    let result = async {
        sqlx::query("create extension vector").execute(&pool).await?;
        let vectors = [pg_embedding(&[0.125, -0.5, 1.0])?, pg_embedding(&[1.0, 0.0, 0.0])?];
        let round_trip: Vec<(pgvector::Vector, pgvector::Vector, f64)> = sqlx::query_as(
            "select embedding, embedding::halfvec(3)::vector, embedding <=> $2::vector
             from unnest($1::vector[]) with ordinality as x(embedding, n) order by n",
        )
        .bind(vectors.as_slice())
        .bind(&vectors[1])
        .fetch_all(&pool)
        .await?;
        assert_eq!(round_trip.len(), vectors.len());
        for ((full, half, _), expected) in round_trip.iter().zip(&vectors) {
            assert_eq!(full, expected);
            assert_eq!(half, expected);
        }
        assert_eq!(round_trip[1].2, 0.0);
        sqlx::query("set plan_cache_mode = force_generic_plan").execute(&pool).await?;
        let settings_sql =
            "select current_setting('hnsw.ef_search'), current_setting('hnsw.iterative_scan'),
        current_setting('hnsw.max_scan_tuples'), current_setting('hnsw.scan_mem_multiplier')";
        let before: (String, String, String, String) =
            sqlx::query_as(settings_sql).fetch_one(&pool).await?;
        let plan_sql = "select current_setting('plan_cache_mode')";
        let mut tx = pool.begin().await?;
        configure_hnsw_search(
            &mut tx,
            pg_hnsw_search_params_from_overrides(
                Some(u64::MAX),
                None,
                Some(u64::MAX),
                Some(u64::MAX),
            ),
            VectorPlan::PrimaryChunk,
        )
        .await?;
        assert_eq!(
            sqlx::query_scalar::<_, String>(plan_sql).fetch_one(&mut *tx).await?,
            "force_custom_plan"
        );
        let inside: (String, String, String, String) =
            sqlx::query_as(settings_sql).fetch_one(&mut *tx).await?;
        assert_eq!(
            inside,
            (
                PG_HNSW_MAX_EF_SEARCH.to_string(),
                "strict_order".to_string(),
                PG_HNSW_MAX_SCAN_TUPLES.to_string(),
                PG_HNSW_MAX_SCAN_MEM_MULTIPLIER.to_string()
            )
        );
        tx.commit().await?;
        let after: (String, String, String, String) =
            sqlx::query_as(settings_sql).fetch_one(&pool).await?;
        assert_eq!(after, before);
        let mut tx = pool.begin().await?;
        configure_hnsw_search(&mut tx, pg_hnsw_search_params(None), VectorPlan::Session).await?;
        assert_eq!(
            sqlx::query_scalar::<_, String>(plan_sql).fetch_one(&mut *tx).await?,
            "force_generic_plan"
        );
        tx.rollback().await?;
        Ok(())
    }
    .await;
    pool.close().await;
    database.drop().await?;
    result
}

/// Fragments the ANN chunk-similarity SQL must carry to join active chunks to
/// their readable, prepared revisions before the top-k bound.
const CHUNK_VECTOR_SIMILARITY_FRAGMENTS: &[&str] = &[
    "join knowledge_chunk c",
    "c.document_id",
    "c.workspace_id = v.workspace_id",
    "join knowledge_document d",
    "d.workspace_id = c.workspace_id",
    "current_revision.revision_id = v.revision_id",
    "d.document_state = 'active'",
    "d.deleted_at is null",
    "join knowledge_structured_revision sr",
    "sr.revision_id = v.revision_id",
    "sr.document_id = c.document_id",
    "sr.workspace_id = v.workspace_id",
    "sr.library_id = v.library_id",
    "sr.preparation_state = 'prepared'",
    "and c.chunk_state = 'ready'",
    "order by v.embedding <=> $3::vector(3)",
];

fn assert_chunk_vector_joins_active_chunks(sql: &str) {
    for fragment in CHUNK_VECTOR_SIMILARITY_FRAGMENTS {
        assert!(sql.contains(*fragment), "chunk vector SQL is missing {fragment:?}");
    }
    assert!(
        sql.find("sr.preparation_state = 'prepared'").unwrap() < sql.rfind("limit $7").unwrap(),
        "preparing revisions must be excluded before the ANN top-k bound",
    );
    assert!(!sql.contains("preparation_state = 'preparing'"));
}

#[test]
fn chunk_vector_sql_joins_active_chunks_before_top_k() {
    let sql = chunk_vector_similarity_sql("\"knowledge_chunk_vector_3\"", "vector(3)");
    assert_chunk_vector_joins_active_chunks(&sql);
}

/// Guards the decision that the primary chunk lane keeps `order by embedding <=> $3`
/// on the base scan so pgvector can select the HNSW index. A materialized lane
/// (`with lane as materialized` + `candidate_chunks`) is the rejected shape: it
/// computes and sorts the whole lane and makes `hnsw.ef_search` /
/// `hnsw.iterative_scan` unreachable for the chunk lane. See
/// docs/en/CAPACITY-PLANNING.md, "Filtered HNSW query bounds".
#[test]
fn chunk_vector_sql_keeps_the_ann_order_on_the_base_scan() {
    let sql = chunk_vector_similarity_sql("\"knowledge_chunk_vector_d3\"", "vector(3)");

    assert!(
        sql.contains("order by v.embedding <=> $3::vector(3), v.chunk_id asc"),
        "the primary chunk query must order the base scan by the ANN distance, \
         not by a precomputed materialized-lane column",
    );
    assert!(
        !sql.contains("with lane as materialized") && !sql.contains("candidate_chunks"),
        "a materialized lane structurally forecloses pgvector HNSW and is not the chosen shape",
    );
    assert!(
        sql.find("join knowledge_chunk c").unwrap() < sql.rfind("limit $7").unwrap(),
        "the active-chunk join must stay on the base scan before the bounded ANN top-k",
    );

    let exact = chunk_vector_exact_similarity_sql("\"knowledge_chunk_vector_d3\"", "vector(3)");
    assert!(
        exact.contains("order by (v.embedding <=> $3::vector(3)) + 0.0, v.chunk_id asc"),
        "the exact retry keeps its distinct `+ 0.0` order that disables ANN selection",
    );
    assert_ne!(exact, sql, "the exact retry is a distinct bounded shape, not a second copy");
}

#[test]
fn document_vector_rescue_selects_one_exact_best_chunk_per_unseen_document() {
    let sql = chunk_vector_document_rescue_sql("\"knowledge_chunk_vector_d3\"", "vector(3)");

    assert!(sql.contains("with eligible as materialized"));
    assert!(sql.contains("(v.embedding <=> $3::vector(3)) + 0.0"));
    assert!(sql.contains("not (c.document_id = any($7::uuid[]))"));
    assert!(sql.contains("partition by document_id"));
    assert!(sql.contains("order by distance, chunk_id"));
    assert!(sql.contains("where document_rank = 1"));
    assert!(sql.contains("order by distance, document_id, chunk_id"));
    assert!(sql.contains("limit $8"));
    assert!(sql.contains("current_revision.revision_id = v.revision_id"));
    assert!(sql.contains("sr.preparation_state = 'prepared'"));
    assert!(sql.contains("c.chunk_state = 'ready'"));
}

#[test]
fn entity_vector_sql_filters_inactive_entities_before_top_k() {
    let sql = entity_vector_similarity_sql("\"knowledge_entity_vector_d3\"", "vector(3)");

    assert!(sql.contains("from \"knowledge_entity_vector_d3\" v"));
    assert!(sql.contains("join knowledge_entity e"));
    assert!(sql.contains("e.entity_id = v.entity_id"));
    assert!(sql.contains("e.library_id = v.library_id"));
    assert!(sql.contains("e.entity_state = 'active'"));
    assert!(
        sql.find("e.entity_state = 'active'").unwrap() < sql.rfind("limit $5").unwrap(),
        "inactive entity vectors must not consume the bounded ANN result set",
    );
}

#[test]
fn filtered_hnsw_search_parameters_are_explicit_and_bounded() {
    let defaults = pg_hnsw_search_params_from_overrides(None, None, None, None);
    assert_eq!(defaults.ef_search, PG_HNSW_DEFAULT_EF_SEARCH);
    assert_eq!(defaults.max_scan_tuples, PG_HNSW_DEFAULT_MAX_SCAN_TUPLES);
    assert_eq!(defaults.scan_mem_multiplier, PG_HNSW_DEFAULT_SCAN_MEM_MULTIPLIER);

    let bounded = pg_hnsw_search_params_from_overrides(
        Some(u64::MAX),
        Some(7),
        Some(u64::MAX),
        Some(u64::MAX),
    );
    assert_eq!(bounded.ef_search, PG_HNSW_MAX_EF_SEARCH);
    assert_eq!(bounded.max_scan_tuples, PG_HNSW_MAX_SCAN_TUPLES);
    assert_eq!(bounded.scan_mem_multiplier, PG_HNSW_MAX_SCAN_MEM_MULTIPLIER);

    let minimums = pg_hnsw_search_params_from_overrides(None, Some(0), Some(0), Some(0));
    assert_eq!(minimums.ef_search, 1);
    assert_eq!(minimums.max_scan_tuples, 1);
    assert_eq!(minimums.scan_mem_multiplier, 1);

    let configured = pg_hnsw_search_params_from_overrides(None, Some(123), Some(45_000), Some(3));
    assert_eq!(configured.ef_search, 123);
    assert_eq!(configured.max_scan_tuples, 45_000);
    assert_eq!(configured.scan_mem_multiplier, 3);

    let request_override =
        pg_hnsw_search_params_from_overrides(Some(321), Some(123), Some(45_000), Some(3));
    assert_eq!(request_override.ef_search, 321);
}

#[test]
fn exact_fallback_threshold_is_explicit_disableable_and_bounded() {
    assert_eq!(
        pg_hnsw_exact_fallback_max_rows_from_override(None),
        PG_HNSW_DEFAULT_EXACT_FALLBACK_MAX_ROWS
    );
    assert_eq!(pg_hnsw_exact_fallback_max_rows_from_override(Some(0)), 0);
    assert_eq!(
        pg_hnsw_exact_fallback_max_rows_from_override(Some(u64::MAX)),
        PG_HNSW_MAX_EXACT_FALLBACK_ROWS
    );
}

#[test]
fn ann_underfill_diagnostics_exclude_naturally_small_lanes() {
    for (found, requested, manifest, underfilled) in [
        (3, 8, 3, false),
        (3, 8, 7, false),
        (0, 8, 0, false),
        (3, 8, 8, true),
        (8, 8, 8, false),
        (0, 0, 1, true),
    ] {
        assert_eq!(
            ann_search_underfilled(found, requested, manifest),
            underfilled,
            "found={found}, requested={requested}, manifest={manifest}",
        );
    }
}

#[test]
fn exact_retry_is_limited_to_underfilled_small_manifest_lanes() {
    assert!(should_retry_exact_ann(3, 8, 1_000, 10_000));
    assert!(!should_retry_exact_ann(8, 8, 1_000, 10_000));
    assert!(!should_retry_exact_ann(3, 8, 7, 10_000));
    assert!(!should_retry_exact_ann(3, 8, 10_001, 10_000));
    assert!(!should_retry_exact_ann(3, 8, 1_000, 0));
}

#[test]
fn exact_document_rescue_obeys_the_same_hard_row_bound() {
    assert!(should_run_exact_document_rescue(1, 2, 10_000, 10_000));
    assert!(!should_run_exact_document_rescue(1, 2, 10_001, 10_000));
    assert!(!should_run_exact_document_rescue(1, 2, 10_000, 0));
    assert!(!should_run_exact_document_rescue(2, 2, 10_000, 10_000));
    assert!(!should_run_exact_document_rescue(1, 2, 1, 10_000));
}

#[test]
fn exact_retry_sql_disables_hnsw_ordering_without_removing_lane_filters() {
    let chunk_sql = chunk_vector_exact_similarity_sql("\"knowledge_chunk_vector_d3\"", "vector(3)");
    assert!(chunk_sql.contains("v.embedding_model_key = $2"));
    assert!(chunk_sql.contains("v.vector_kind = $6"));
    assert!(chunk_sql.contains("order by (v.embedding <=> $3::vector(3)) + 0.0"));

    let entity_sql =
        entity_vector_exact_similarity_sql("\"knowledge_entity_vector_d3\"", "vector(3)");
    assert!(entity_sql.contains("v.embedding_model_key = $2"));
    assert!(entity_sql.contains("v.vector_kind = $4"));
    assert!(entity_sql.contains("order by (v.embedding <=> $3::vector(3)) + 0.0"));
}

#[test]
fn chunk_vector_coverage_sql_counts_only_active_chunks() {
    let sql = active_chunk_vector_count_sql("\"knowledge_chunk_vector_d3\"");

    assert!(sql.contains("from \"knowledge_chunk_vector_d3\" v"));
    assert!(sql.contains("join knowledge_chunk c"));
    assert!(sql.contains("c.chunk_id = v.chunk_id"));
    assert!(sql.contains("c.revision_id = v.revision_id"));
    assert!(sql.contains("c.workspace_id = v.workspace_id"));
    assert!(sql.contains("c.library_id = v.library_id"));
    assert!(sql.contains("and c.chunk_state = 'ready'"));
    assert!(
        !sql.contains("knowledge_structured_revision"),
        "publication coverage must remain observable while the exact revision is preparing",
    );
}

#[test]
fn chunk_vector_census_reads_the_eligible_population_once() {
    let sql = chunk_vector_inventory_sql(
        &[
            (3, "knowledge_chunk_vector_d3".to_string()),
            (7, "knowledge_chunk_vector_d7".to_string()),
        ],
        ChunkVectorInventoryScope::Published,
    )
    .unwrap();

    assert_eq!(sql.matches("from content_current_revision").count(), 1);
    assert_eq!(sql.matches("union all").count(), 1);
    assert!(sql.contains("from \"knowledge_chunk_vector_d3\""));
    assert!(sql.contains("from \"knowledge_chunk_vector_d7\""));
}

#[test]
fn chunk_vector_dimension_sql_rejects_manifest_dimension_relation_mismatch() {
    let result = chunk_vector_inventory_sql(
        &[(1536, "knowledge_chunk_vector_d768".to_string())],
        ChunkVectorInventoryScope::Published,
    );

    assert!(result.is_err());
}

#[test]
fn active_chunk_vector_dimensions_drop_empty_and_rank_by_live_rows() {
    let dimensions =
        rank_active_chunk_vector_dimensions(vec![(384, 0), (768, 2), (1536, 5), (1024, 5)])
            .unwrap();

    assert_eq!(dimensions, vec![1536, 1024, 768]);
}

#[test]
fn chunk_vector_profile_inventory_returns_ranked_dimensions_and_exact_count() {
    let inventory = chunk_vector_profile_inventory(9, vec![(384, 0), (768, 2), (1536, 5)]).unwrap();

    assert_eq!(inventory.expected_chunk_count, 9);
    assert_eq!(inventory.dimensions, vec![1536, 768]);
    assert_eq!(inventory.active_vector_count, 7);
    assert!(chunk_vector_profile_inventory(9, vec![(768, -1)]).is_err());
}

#[test]
fn empty_profile_inventory_has_no_dimension_or_active_vectors() {
    let inventory = chunk_vector_profile_inventory(0, vec![(384, 0), (768, 0)]).unwrap();

    assert!(inventory.dimensions.is_empty());
    assert_eq!(inventory.active_vector_count, 0);
}

#[test]
fn deferred_chunk_relation_requires_one_valid_prepared_lane() {
    let library_id = Uuid::now_v7();
    let mut first = deferred_chunk_row(library_id, 3, "profile-a");
    let second = deferred_chunk_row(library_id, 3, "profile-a");

    assert_eq!(
        deferred_chunk_vector_relation(&[first.clone(), second]).unwrap(),
        Some("knowledge_chunk_vector_d3".to_string())
    );
    first.vector.pop();
    assert!(deferred_chunk_vector_relation(&[first]).is_err());
    assert_eq!(deferred_chunk_vector_relation(&[]).unwrap(), None);
}

#[test]
fn deferred_entity_relation_rejects_cross_library_batches() {
    let first = deferred_entity_row(Uuid::now_v7(), 3, "profile-a");
    let second = deferred_entity_row(Uuid::now_v7(), 3, "profile-a");

    assert!(deferred_entity_vector_relation(&[first, second]).is_err());
}

fn deferred_chunk_row(
    library_id: Uuid,
    dimensions: i32,
    embedding_model_key: &str,
) -> KnowledgeChunkVectorRow {
    KnowledgeChunkVectorRow {
        vector_id: Uuid::now_v7(),
        workspace_id: Uuid::now_v7(),
        library_id,
        chunk_id: Uuid::now_v7(),
        revision_id: Uuid::now_v7(),
        embedding_model_key: embedding_model_key.to_string(),
        vector_kind: KNOWLEDGE_CHUNK_VECTOR_KIND.to_string(),
        dimensions,
        vector: vec![0.0; usize::try_from(dimensions).unwrap()],
        freshness_generation: 1,
        created_at: Timestamp::now(),
        occurred_at: None,
        occurred_until: None,
    }
}

fn deferred_entity_row(
    library_id: Uuid,
    dimensions: i32,
    embedding_model_key: &str,
) -> KnowledgeEntityVectorRow {
    KnowledgeEntityVectorRow {
        vector_id: Uuid::now_v7(),
        workspace_id: Uuid::now_v7(),
        library_id,
        entity_id: Uuid::now_v7(),
        embedding_model_key: embedding_model_key.to_string(),
        vector_kind: KNOWLEDGE_ENTITY_VECTOR_KIND.to_string(),
        dimensions,
        vector: vec![0.0; usize::try_from(dimensions).unwrap()],
        freshness_generation: 1,
        created_at: Timestamp::now(),
    }
}
