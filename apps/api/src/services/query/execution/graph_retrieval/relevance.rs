use std::collections::BTreeSet;

use uuid::Uuid;

use crate::{
    domains::query_ir::{QueryAct, QueryIR, QueryScope, QueryTargetKind},
    services::query::{
        planner::RuntimeQueryPlan,
        text_match::{near_token_overlap_count, normalized_alnum_tokens},
    },
};

use super::super::{
    QueryGraphIndex, RuntimeMatchedEntity, RuntimeMatchedRelationship,
    tuning::EXACT_LABEL_TERM_SENSE_DOMINANCE_RATIO,
};
use super::{
    retrieval::{compare_entity_rank, map_edge_hit, score_desc_entities, score_desc_relationships},
    target_profiles::{
        GraphTargetEntityCoverageField, GraphTargetEntityCoverageFieldKind,
        GraphTargetEntityProfile, graph_target_entity_coverage_score,
    },
};

#[derive(Debug, Clone)]
pub(in super::super) struct GraphQueryRelevanceProfile {
    keywords: Vec<String>,
    pub(in super::super) keyword_tokens: BTreeSet<String>,
    relationship_keywords: Vec<String>,
    target_types: BTreeSet<QueryTargetKind>,
    inventory_support_fallback: bool,
}

pub(super) fn graph_relevance_profile(
    plan: &RuntimeQueryPlan,
    query_ir: Option<&QueryIR>,
) -> GraphQueryRelevanceProfile {
    let keywords = graph_relevance_keywords(plan, query_ir);
    let keyword_tokens = keywords.iter().cloned().collect::<BTreeSet<_>>();
    let relationship_keywords = plan.keywords.clone();
    let target_types = graph_target_types(query_ir);
    let inventory_support_fallback = should_use_inventory_support_fallback(query_ir);
    GraphQueryRelevanceProfile {
        keywords,
        keyword_tokens,
        relationship_keywords,
        target_types,
        inventory_support_fallback,
    }
}

/// Lexical node relevance prepared once per graph retrieval request. Entity
/// hits drop document nodes before sense dominance; evidence-target hits keep
/// document nodes and apply dominance to that full set.
#[derive(Debug, Clone)]
pub(crate) struct PreparedGraphQueryRelevance {
    entity_lexical_hits: Vec<PreparedGraphHit>,
    graph_evidence_target_lexical_hits: Vec<PreparedGraphHit>,
    inventory_support_fallback: bool,
}

#[derive(Debug, Clone, Copy)]
struct PreparedGraphHit {
    node_id: Uuid,
    score: f32,
}

impl PreparedGraphQueryRelevance {
    pub(crate) fn entity_hits(
        &self,
        graph_index: &QueryGraphIndex,
        limit: usize,
    ) -> Vec<RuntimeMatchedEntity> {
        self.limited_hits(&self.entity_lexical_hits, graph_index, limit)
    }

    pub(crate) fn graph_evidence_target_hits(
        &self,
        graph_index: &QueryGraphIndex,
        limit: usize,
    ) -> Vec<RuntimeMatchedEntity> {
        self.limited_hits(&self.graph_evidence_target_lexical_hits, graph_index, limit)
    }

    fn limited_hits(
        &self,
        hits: &[PreparedGraphHit],
        graph_index: &QueryGraphIndex,
        limit: usize,
    ) -> Vec<RuntimeMatchedEntity> {
        if hits.is_empty() && self.inventory_support_fallback {
            return support_ranked_entity_hits(graph_index, limit);
        }
        materialize_graph_hits(hits, graph_index, limit)
    }
}

pub(crate) struct GraphQueryRelevance<'a> {
    profile: GraphQueryRelevanceProfile,
    targets: &'a [GraphTargetEntityProfile],
    index: &'a QueryGraphIndex,
    prepared: tokio::sync::OnceCell<PreparedGraphQueryRelevance>,
}

impl<'a> GraphQueryRelevance<'a> {
    pub(crate) fn new(
        plan: &RuntimeQueryPlan,
        query_ir: Option<&QueryIR>,
        targets: &'a [GraphTargetEntityProfile],
        index: &'a QueryGraphIndex,
    ) -> Self {
        Self {
            profile: graph_relevance_profile(plan, query_ir),
            targets,
            index,
            prepared: tokio::sync::OnceCell::new(),
        }
    }

    pub(crate) async fn get(&self) -> &PreparedGraphQueryRelevance {
        self.prepared
            .get_or_init(|| {
                super::super::retrieve::timed_stage(
                    "retrieve.graph_node_relevance",
                    rank_graph_nodes(&self.profile, self.targets, self.index),
                )
            })
            .await
    }
}

#[cfg(test)]
pub(crate) fn prepare_graph_query_relevance(
    plan: &RuntimeQueryPlan,
    query_ir: Option<&QueryIR>,
    target_entity_profiles: &[GraphTargetEntityProfile],
    graph_index: &QueryGraphIndex,
) -> PreparedGraphQueryRelevance {
    futures::executor::block_on(rank_graph_nodes(
        &graph_relevance_profile(plan, query_ir),
        target_entity_profiles,
        graph_index,
    ))
}

async fn rank_graph_nodes(
    relevance_profile: &GraphQueryRelevanceProfile,
    target_entity_profiles: &[GraphTargetEntityProfile],
    graph_index: &QueryGraphIndex,
) -> PreparedGraphQueryRelevance {
    let mut relevance_hits = Vec::new();
    for (position, node) in graph_index.nodes().enumerate() {
        // Keep CPU work inside the admitted request while letting sibling SQL futures run.
        if position != 0 && position % 128 == 0 {
            tokio::task::yield_now().await;
        }
        if let Some(hit) = graph_node_relevance(node, relevance_profile, target_entity_profiles) {
            relevance_hits.push(hit);
        }
    }
    let entity_hits = prepared_graph_hits(
        relevance_hits.iter().filter(|relevance| relevance.node.node_type != "document").copied(),
        target_entity_profiles,
    );
    let graph_evidence_target_hits =
        prepared_graph_hits(relevance_hits.into_iter(), target_entity_profiles);
    PreparedGraphQueryRelevance {
        entity_lexical_hits: entity_hits,
        graph_evidence_target_lexical_hits: graph_evidence_target_hits,
        inventory_support_fallback: relevance_profile.inventory_support_fallback,
    }
}

fn prepared_graph_hits<'a>(
    relevance_hits: impl IntoIterator<Item = GraphNodeRelevance<'a>>,
    target_entity_profiles: &[GraphTargetEntityProfile],
) -> Vec<PreparedGraphHit> {
    let relevance_hits = relevance_hits.into_iter().collect::<Vec<_>>();

    // When any active profile uses exact-label-term matching (short identifier
    // mentions), apply a sense-dominance filter before seeding neighborhood
    // expansion. All nodes that matched via an exact_label_terms profile are
    // inspected; only those whose support_count is within
    // EXACT_LABEL_TERM_SENSE_DOMINANCE_RATIO of the strongest match are kept.
    // This prevents high-homograph short identifiers from expanding into the
    // wrong sense neighborhood.
    let has_exact_label_profile =
        target_entity_profiles.iter().any(|p| !p.exact_label_terms.is_empty());

    let mut relevance_hits = if has_exact_label_profile {
        apply_exact_label_sense_dominance_filter(relevance_hits, target_entity_profiles)
    } else {
        relevance_hits
    };

    relevance_hits.sort_by(|left, right| {
        compare_entity_rank(
            (left.score, &left.node.node_type, &left.node.label, left.node.id),
            (right.score, &right.node.node_type, &right.node.label, right.node.id),
        )
    });
    relevance_hits
        .into_iter()
        .map(|relevance| PreparedGraphHit { node_id: relevance.node.id, score: relevance.score })
        .collect()
}

#[cfg(test)]
pub(super) fn lexical_entity_hits(
    plan: &RuntimeQueryPlan,
    query_ir: Option<&QueryIR>,
    target_entity_profiles: &[GraphTargetEntityProfile],
    graph_index: &QueryGraphIndex,
) -> Vec<RuntimeMatchedEntity> {
    let prepared =
        prepare_graph_query_relevance(plan, query_ir, target_entity_profiles, graph_index);
    materialize_graph_hits(&prepared.entity_lexical_hits, graph_index, usize::MAX)
}

/// Applies the sense-dominance filter to hits collected during exact-label-term
/// matching. Nodes that matched via an exact_label_terms profile are separated
/// from those that matched by other profile paths. Among the exact-matched nodes,
/// only those with `support_count >= max_support / RATIO` survive. Nodes that
/// did not match via exact_label_terms are passed through unchanged.
fn apply_exact_label_sense_dominance_filter<'a>(
    hits: Vec<GraphNodeRelevance<'a>>,
    target_entity_profiles: &[GraphTargetEntityProfile],
) -> Vec<GraphNodeRelevance<'a>> {
    // Partition into exact-matched vs other. "Exact-matched" means the node's
    // label or alias equals one of the exact_label_terms in any active profile.
    let exact_profiles: Vec<&GraphTargetEntityProfile> =
        target_entity_profiles.iter().filter(|p| !p.exact_label_terms.is_empty()).collect();

    let (mut exact_hits, other_hits): (Vec<_>, Vec<_>) = hits.into_iter().partition(|relevance| {
        let label_lower = relevance.node.label.trim().to_lowercase();
        let aliases = crate::shared::json_coercion::from_value_or_default::<Vec<String>>(
            "runtime_graph_node.aliases_json",
            &relevance.node.aliases_json,
        );
        exact_profiles.iter().any(|p| {
            p.exact_label_terms.iter().any(|term| {
                let term_lower = term.to_lowercase();
                label_lower == term_lower
                    || aliases.iter().any(|a| a.trim().to_lowercase() == term_lower)
            })
        })
    });

    if exact_hits.len() <= 1 {
        // Nothing to filter: zero or one exact hit means no ambiguity.
        exact_hits.extend(other_hits);
        return exact_hits;
    }

    let max_support = exact_hits.iter().map(|r| r.node.support_count).max().unwrap_or(0);

    let threshold = (max_support as f32 / EXACT_LABEL_TERM_SENSE_DOMINANCE_RATIO).floor() as i32;

    let mut result: Vec<GraphNodeRelevance<'_>> =
        exact_hits.into_iter().filter(|r| r.node.support_count >= threshold).collect();
    result.extend(other_hits);
    result
}

#[cfg(test)]
pub(crate) fn query_relevant_entity_hits(
    plan: &RuntimeQueryPlan,
    query_ir: Option<&QueryIR>,
    target_entity_profiles: &[GraphTargetEntityProfile],
    graph_index: &QueryGraphIndex,
    limit: usize,
) -> Vec<RuntimeMatchedEntity> {
    let prepared =
        prepare_graph_query_relevance(plan, query_ir, target_entity_profiles, graph_index);
    prepared.entity_hits(graph_index, limit)
}

fn materialize_graph_hits(
    hits: &[PreparedGraphHit],
    graph_index: &QueryGraphIndex,
    limit: usize,
) -> Vec<RuntimeMatchedEntity> {
    hits.iter()
        .take(limit)
        .filter_map(|hit| {
            let node = graph_index.node(hit.node_id)?;
            Some(RuntimeMatchedEntity {
                node_id: node.id,
                label: node.label.clone(),
                node_type: node.node_type.clone(),
                summary: node.summary.clone(),
                score: Some(hit.score),
            })
        })
        .collect()
}

fn support_ranked_entity_hits(
    graph_index: &QueryGraphIndex,
    limit: usize,
) -> Vec<RuntimeMatchedEntity> {
    let mut hits = graph_index
        .nodes()
        .filter(|node| node.node_type != "document")
        .map(|node| RuntimeMatchedEntity {
            node_id: node.id,
            label: node.label.clone(),
            node_type: node.node_type.clone(),
            summary: node.summary.clone(),
            score: Some(0.1 + node.support_count.max(0) as f32 * 0.001),
        })
        .collect::<Vec<_>>();
    hits.sort_by(score_desc_entities);
    hits.truncate(limit);
    hits
}

fn graph_relevance_keywords(plan: &RuntimeQueryPlan, query_ir: Option<&QueryIR>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut keywords = Vec::new();
    let mut push = |value: &str| {
        for token in normalized_alnum_tokens(value, 3) {
            if seen.insert(token.clone()) {
                keywords.push(token);
            }
        }
    };

    let primary_keywords =
        if plan.entity_keywords.is_empty() { &plan.keywords } else { &plan.entity_keywords };
    for keyword in primary_keywords {
        push(keyword);
    }
    for keyword in &plan.keywords {
        push(keyword);
    }
    if let Some(ir) = query_ir {
        if let Some(document_focus) = ir.document_focus.as_ref() {
            push(&document_focus.hint);
        }
        for mention in &ir.target_entities {
            push(&mention.label);
        }
    }
    keywords
}

#[derive(Clone, Copy)]
struct GraphNodeRelevance<'a> {
    node: &'a crate::infra::repositories::RuntimeGraphQueryNodeRow,
    score: f32,
}

fn graph_target_types(query_ir: Option<&QueryIR>) -> BTreeSet<QueryTargetKind> {
    let Some(ir) = query_ir else {
        return BTreeSet::new();
    };
    if !matches!(ir.act, QueryAct::Enumerate | QueryAct::Meta | QueryAct::RetrieveValue)
        && ir.scope != QueryScope::LibraryMeta
    {
        return BTreeSet::new();
    }
    if !ir.target_entities.is_empty() && !matches!(ir.act, QueryAct::Enumerate | QueryAct::Meta) {
        return BTreeSet::new();
    }
    ir.target_types.iter().copied().collect()
}

fn should_use_inventory_support_fallback(query_ir: Option<&QueryIR>) -> bool {
    let Some(ir) = query_ir else {
        return false;
    };
    matches!(ir.act, QueryAct::Enumerate | QueryAct::Meta)
        && ir.scope == QueryScope::LibraryMeta
        && ir.target_entities.is_empty()
        && ir.target_types.is_empty()
}

fn graph_node_relevance<'a>(
    node: &'a crate::infra::repositories::RuntimeGraphQueryNodeRow,
    relevance_profile: &GraphQueryRelevanceProfile,
    target_entity_profiles: &[GraphTargetEntityProfile],
) -> Option<GraphNodeRelevance<'a>> {
    let label = node.label.to_lowercase();
    let summary = node.summary.as_deref().unwrap_or_default().to_lowercase();
    let aliases = crate::shared::json_coercion::from_value_or_default::<Vec<String>>(
        "runtime_graph_node.aliases_json",
        &node.aliases_json,
    )
    .into_iter()
    .map(|alias| alias.to_lowercase())
    .collect::<Vec<_>>();

    if !target_entity_profiles.is_empty() {
        let mut target_fields = Vec::with_capacity(2 + aliases.len());
        target_fields.push(GraphTargetEntityCoverageField {
            text: &label,
            kind: GraphTargetEntityCoverageFieldKind::Label,
        });
        target_fields.extend(aliases.iter().map(|alias| GraphTargetEntityCoverageField {
            text: alias,
            kind: GraphTargetEntityCoverageFieldKind::Alias,
        }));
        if !summary.is_empty() {
            target_fields.push(GraphTargetEntityCoverageField {
                text: &summary,
                kind: GraphTargetEntityCoverageFieldKind::Summary,
            });
        }
        let score = graph_target_entity_coverage_score(&target_fields, target_entity_profiles);
        if score > 0 {
            return Some(GraphNodeRelevance { node, score: score as f32 });
        }
    }

    let node_type = node.node_type.to_lowercase();
    let exact_match = relevance_profile.keywords.iter().any(|keyword| {
        label.contains(keyword.as_str())
            || summary.contains(keyword.as_str())
            || node_type.contains(keyword.as_str())
            || aliases.iter().any(|alias| alias.contains(keyword.as_str()))
    });
    let label_tokens = normalized_alnum_tokens(&label, 3);
    let summary_tokens = normalized_alnum_tokens(&summary, 3);
    let node_type_tokens = normalized_alnum_tokens(&node_type, 3);
    let alias_tokens =
        aliases.iter().flat_map(|alias| normalized_alnum_tokens(alias, 3)).collect::<BTreeSet<_>>();
    let token_overlap = near_token_overlap_count(&relevance_profile.keyword_tokens, &label_tokens)
        + near_token_overlap_count(&relevance_profile.keyword_tokens, &summary_tokens)
        + near_token_overlap_count(&relevance_profile.keyword_tokens, &node_type_tokens)
        + near_token_overlap_count(&relevance_profile.keyword_tokens, &alias_tokens);

    if exact_match || token_overlap > 0 {
        let score = 0.22 + (token_overlap.min(8) as f32 * 0.02);
        return Some(GraphNodeRelevance { node, score });
    }

    if QueryTargetKind::from_wire(&node.node_type)
        .is_some_and(|target| relevance_profile.target_types.contains(&target))
    {
        return Some(GraphNodeRelevance { node, score: 0.18 });
    }

    None
}

pub(super) fn lexical_relationship_hits(
    relevance_profile: &GraphQueryRelevanceProfile,
    graph_index: &QueryGraphIndex,
) -> Vec<RuntimeMatchedRelationship> {
    let mut hits = graph_index
        .edges()
        .filter(|edge| {
            relevance_profile
                .relationship_keywords
                .iter()
                .any(|keyword| edge.relation_type.to_ascii_lowercase().contains(keyword))
        })
        .filter_map(|edge| map_edge_hit(edge.id, Some(0.2), graph_index))
        .collect::<Vec<_>>();
    hits.sort_by(score_desc_relationships);
    hits
}
