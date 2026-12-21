select
   b.bundle_id, b.workspace_id, b.library_id, b.query_execution_id,
   b.bundle_state, b.bundle_strategy, b.requested_mode, b.resolved_mode,
   b.selected_fact_ids, b.verification_state, b.verification_warnings,
   b.freshness_snapshot, b.candidate_summary, b.assembly_diagnostics,
   b.created_at, b.updated_at,
   coalesce(chunk_refs.items, '[]'::jsonb) as chunk_references,
   coalesce(entity_refs.items, '[]'::jsonb) as entity_references,
   coalesce(relation_refs.items, '[]'::jsonb) as relation_references,
   coalesce(evidence_refs.items, '[]'::jsonb) as evidence_references
from knowledge_context_bundle b
left join lateral (
   select jsonb_agg(
       jsonb_build_object(
           'bundle_id', edge.bundle_id,
           'chunk_id', edge.chunk_id,
           'rank', edge.rank,
           'score', edge.score,
           'inclusion_reason', edge.inclusion_reason,
           'created_at', edge.created_at
       )
       order by edge.rank asc, edge.score desc, edge.chunk_id asc
   ) as items
   from knowledge_bundle_chunk edge
   where edge.bundle_id = b.bundle_id
) chunk_refs on true
left join lateral (
   select jsonb_agg(
       jsonb_build_object(
           'bundle_id', edge.bundle_id,
           'entity_id', edge.entity_id,
           'rank', edge.rank,
           'score', edge.score,
           'inclusion_reason', edge.inclusion_reason,
           'created_at', edge.created_at
       )
       order by edge.rank asc, edge.score desc, edge.entity_id asc
   ) as items
   from knowledge_bundle_entity edge
   where edge.bundle_id = b.bundle_id
) entity_refs on true
left join lateral (
   select jsonb_agg(
       jsonb_build_object(
           'bundle_id', edge.bundle_id,
           'relation_id', edge.relation_id,
           'rank', edge.rank,
           'score', edge.score,
           'inclusion_reason', edge.inclusion_reason,
           'created_at', edge.created_at
       )
       order by edge.rank asc, edge.score desc, edge.relation_id asc
   ) as items
   from knowledge_bundle_relation edge
   where edge.bundle_id = b.bundle_id
) relation_refs on true
left join lateral (
   select jsonb_agg(
       jsonb_build_object(
           'bundle_id', edge.bundle_id,
           'evidence_id', edge.evidence_id,
           'rank', edge.rank,
           'score', edge.score,
           'inclusion_reason', edge.inclusion_reason,
           'created_at', edge.created_at
       )
       order by edge.rank asc, edge.score desc, edge.evidence_id asc
   ) as items
   from knowledge_bundle_evidence edge
   where edge.bundle_id = b.bundle_id
) evidence_refs on true
