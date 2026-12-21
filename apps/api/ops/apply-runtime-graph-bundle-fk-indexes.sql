\set ON_ERROR_STOP on

-- Additive live indexes for the reverse foreign keys from context bundles to
-- the runtime graph.
--
-- Pruning an old graph projection deletes millions of runtime_graph_evidence,
-- runtime_graph_node and runtime_graph_edge rows. Each delete fires the
-- ON DELETE CASCADE from knowledge_bundle_evidence, knowledge_bundle_entity or
-- knowledge_bundle_relation, and PostgreSQL looks the child rows up by
-- evidence_id, entity_id or relation_id. Those columns had no usable index: the
-- only bundle indexes start with bundle_id, so every cascaded delete scanned
-- 12k-44k child rows. Measured on piping-eu, one prune spent 953 seconds on
-- 2 185 750 evidence deletes.
--
-- Run outside an explicit transaction because CREATE INDEX CONCURRENTLY cannot
-- run inside one:
--
--   psql "<database-url>" -v ON_ERROR_STOP=1 \
--     -f apps/api/ops/apply-runtime-graph-bundle-fk-indexes.sql
--
-- The repository boots from one baseline migration and the migration lint
-- rejects a second file, so these indexes are operator-applied for existing
-- databases. The fresh-install gap in apps/api/migrations/0001_init.sql is
-- tracked by IRG-521 and must be closed with a baseline-delta command, not by
-- editing the frozen baseline in place.

CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_knowledge_bundle_evidence_evidence_fk
    ON public.knowledge_bundle_evidence USING btree (evidence_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_knowledge_bundle_entity_entity_fk
    ON public.knowledge_bundle_entity USING btree (entity_id);

CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_knowledge_bundle_relation_relation_fk
    ON public.knowledge_bundle_relation USING btree (relation_id);

-- A same-name index that is invalid or not ready would have been skipped by
-- IF NOT EXISTS, so fail instead of reporting a successful run.
DO $$
DECLARE
    required record;
    index_state record;
BEGIN
    FOR required IN
        SELECT *
        FROM (
            VALUES
                ('idx_knowledge_bundle_evidence_evidence_fk', 'knowledge_bundle_evidence'),
                ('idx_knowledge_bundle_entity_entity_fk', 'knowledge_bundle_entity'),
                ('idx_knowledge_bundle_relation_relation_fk', 'knowledge_bundle_relation')
        ) AS definitions(index_name, table_name)
    LOOP
        SELECT index_metadata.indisvalid,
               index_metadata.indisready,
               index_metadata.indislive
        INTO index_state
        FROM pg_catalog.pg_class AS index_relation
        JOIN pg_catalog.pg_index AS index_metadata
            ON index_metadata.indexrelid = index_relation.oid
        JOIN pg_catalog.pg_class AS table_relation
            ON table_relation.oid = index_metadata.indrelid
        WHERE index_relation.relnamespace = 'public'::regnamespace
          AND index_relation.relname = required.index_name
          AND table_relation.relname = required.table_name;

        IF NOT FOUND
           OR NOT index_state.indisvalid
           OR NOT index_state.indisready
           OR NOT index_state.indislive THEN
            RAISE EXCEPTION 'IRG-521 did not create a valid ready index %', required.index_name;
        END IF;
    END LOOP;
END
$$;
