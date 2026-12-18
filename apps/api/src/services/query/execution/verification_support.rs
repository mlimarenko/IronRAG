use std::{borrow::Cow, collections::HashMap};

use crate::{
    infra::knowledge_rows::KnowledgeTechnicalFactRow,
    services::query::assistant_grounding::AssistantGroundingEvidence,
    shared::extraction::{
        address_tokens,
        technical_facts::{HTTP_METHODS, trim_address_literal, url_request_target},
    },
    shared::text_tokens::literal_wildcard_prefixes,
};

use super::{
    source_profile::SOURCE_PROFILE_CHUNK_KIND,
    types::{AuthoritativeAnswerEvidence, RuntimeMatchedChunk},
    verification_claims::{
        FormalExactClaim, FormalExactClaimKind, decoded_verification_text,
        normalize_boundary_verification_text, normalize_verification_literal,
        numeric_parameter_default,
    },
};

const VERIFICATION_LITERAL_COMPONENT_MAX_NORMALIZED_SPAN: usize = 256;

pub(super) fn literal_is_user_supplied_wildcard_scope(
    literal: &str,
    question_wildcard_prefixes: &[String],
) -> bool {
    if question_wildcard_prefixes.is_empty() {
        return false;
    }
    let literal_prefixes = literal_wildcard_prefixes(literal, 2);
    !literal_prefixes.is_empty()
        && literal_prefixes
            .iter()
            .any(|prefix| question_wildcard_prefixes.iter().any(|candidate| candidate == prefix))
}

pub(super) fn has_authoritative_grounding_evidence(
    evidence: &AuthoritativeAnswerEvidence,
    chunks: &[RuntimeMatchedChunk],
    assistant_grounding: &AssistantGroundingEvidence,
) -> bool {
    !evidence.chunk_rows.is_empty()
        || !evidence.structured_blocks.is_empty()
        || !evidence.technical_facts.is_empty()
        || !chunks.is_empty()
        || assistant_grounding.source_texts().next().is_some()
}

pub(super) fn build_verification_corpus(
    evidence: &AuthoritativeAnswerEvidence,
    chunks: &[RuntimeMatchedChunk],
    assistant_grounding: &AssistantGroundingEvidence,
) -> Vec<String> {
    build_verification_corpus_with(
        evidence,
        chunks,
        assistant_grounding,
        normalize_verification_literal,
    )
}

pub(super) fn build_boundary_verification_corpus(
    evidence: &AuthoritativeAnswerEvidence,
    chunks: &[RuntimeMatchedChunk],
    assistant_grounding: &AssistantGroundingEvidence,
) -> Vec<String> {
    build_verification_corpus_with(
        evidence,
        chunks,
        assistant_grounding,
        normalize_boundary_verification_text,
    )
}

#[derive(Default)]
pub(super) struct ExactRelationships<'a> {
    assignments: Vec<String>,
    request_lines: Vec<Cow<'a, str>>,
    request_fields: Vec<(&'a str, &'a str)>,
    fact_addresses: Vec<Cow<'a, str>>,
}

pub(super) fn build_exact_relationship_verification_corpus<'a>(
    evidence: &'a AuthoritativeAnswerEvidence,
    chunks: &'a [RuntimeMatchedChunk],
    assistant_grounding: &'a AssistantGroundingEvidence,
) -> ExactRelationships<'a> {
    let mut corpus = ExactRelationships::default();
    for fact in &evidence.technical_facts {
        corpus.fact_addresses.extend(
            [fact.display_value.as_str(), fact.normalized_value_exact.as_str()]
                .into_iter()
                .map(decoded_verification_text)
                .filter(|value| is_request_target(value)),
        );
        corpus.push_assignments(&fact.display_value);
        corpus.push_assignments(&fact.normalized_value_text);
        corpus.push_assignments(&fact.normalized_value_exact);
    }
    for block in &evidence.structured_blocks {
        corpus.push_source(&block.text);
        corpus.push_assignments(&block.normalized_text);
    }
    for chunk in &evidence.chunk_rows {
        corpus.push_source(&chunk.content_text);
        corpus.push_assignments(&chunk.normalized_text);
        if chunk.chunk_kind.as_deref() != Some(SOURCE_PROFILE_CHUNK_KIND)
            && let Some(pair) = labelled_http_request(&chunk.content_text)
        {
            corpus.request_fields.push(pair);
        }
    }
    for chunk in chunks {
        corpus.push_source(&chunk.source_text);
    }
    for text in assistant_grounding.source_texts() {
        corpus.push_source(text);
    }
    corpus.assignments.sort_unstable();
    corpus.assignments.dedup();
    corpus
}

impl<'a> ExactRelationships<'a> {
    fn push_source(&mut self, text: &'a str) {
        self.push_assignments(text);
        // Normalized search text can fold the case of a route or erase a line break.
        self.request_lines.extend(
            text.lines()
                .filter(|line| line.contains('/') || line.contains("&#"))
                .map(decoded_verification_text),
        );
    }

    fn push_assignments(&mut self, text: &str) {
        self.assignments.extend(
            text.lines()
                .filter(|line| line.contains(['=', '&']))
                .map(normalize_relationship_literal),
        );
    }
}

fn normalize_relationship_literal(value: &str) -> String {
    // Formatting around the assignment separator is optional; word boundaries are not.
    normalize_boundary_verification_text(value)
        .split('=')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("=")
}

fn contains_exact_assignment(candidate: &str, literal: &str) -> bool {
    candidate.char_indices().any(|(start, _)| {
        if !candidate[start..].starts_with(literal) {
            return false;
        }
        let before = candidate[..start].chars().next_back();
        let mut after = candidate[start + literal.len()..].chars();
        let adjacent = after.next();
        let starts_inside_key = before.is_some_and(|ch| {
            ch.is_alphanumeric() || matches!(ch, '_' | '.' | ':' | '/' | '\\' | '-' | '+' | '=')
        });
        let ends_inside_value = adjacent.is_some_and(|ch| {
            ch.is_alphanumeric()
                || matches!(ch, '_' | '/' | '\\' | '-' | '+' | '%' | '?' | '#' | '=')
        }) || (adjacent.is_some_and(|ch| matches!(ch, '.' | ':'))
            && after.next().is_some_and(|ch| ch.is_alphanumeric() || ch == '_'));
        !starts_inside_key && !ends_inside_value
    })
}

fn build_verification_corpus_with(
    evidence: &AuthoritativeAnswerEvidence,
    chunks: &[RuntimeMatchedChunk],
    assistant_grounding: &AssistantGroundingEvidence,
    normalize: fn(&str) -> String,
) -> Vec<String> {
    let mut corpus = Vec::<String>::new();
    for fact in &evidence.technical_facts {
        corpus.push(normalize(&fact.display_value));
        corpus.push(normalize(&fact.normalized_value_text));
        if let Ok(qualifiers) = serde_json::from_value::<
            Vec<crate::shared::extraction::technical_facts::TechnicalFactQualifier>,
        >(fact.qualifiers_json.clone())
        {
            for qualifier in qualifiers {
                corpus.push(normalize(&qualifier.key));
                corpus.push(normalize(&qualifier.value));
            }
        }
    }
    for block in &evidence.structured_blocks {
        corpus.push(normalize(&block.text));
        corpus.push(normalize(&block.normalized_text));
    }
    for chunk in &evidence.chunk_rows {
        corpus.push(normalize(&chunk.content_text));
        corpus.push(normalize(&chunk.normalized_text));
    }
    for chunk in chunks {
        corpus.push(normalize(&chunk.source_text));
    }
    corpus.extend(assistant_grounding.source_texts().map(normalize));
    corpus.retain(|value| !value.is_empty());
    corpus
}

pub(super) fn literal_is_supported_by_evidence_corpus(
    literal: &str,
    boundary_corpus: &[String],
    grounding_corpus: &[String],
    relationships: &ExactRelationships<'_>,
) -> bool {
    let normalized_literal = normalize_verification_literal(literal);
    if normalized_literal.is_empty() {
        return true;
    }
    if literal.split_once('=').is_some() {
        let assignment = normalize_relationship_literal(literal);
        return relationships
            .assignments
            .iter()
            .any(|candidate| contains_exact_assignment(candidate, &assignment));
    }
    if literal.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
        && literal.chars().any(|ch| ch.is_alphabetic() || ch == '_')
    {
        let identifier = normalize_boundary_verification_text(literal);
        return boundary_corpus
            .iter()
            .any(|candidate| contains_verbatim_answer(candidate, &identifier));
    }
    if grounding_corpus.iter().any(|candidate| candidate.contains(&normalized_literal)) {
        return true;
    }
    if decorated_version_literal_is_supported_by_corpus(literal, grounding_corpus) {
        return true;
    }
    if slash_alternative_literal_is_supported_by_corpus(literal, grounding_corpus) {
        return true;
    }
    structural_literal_is_supported_by_corpus(literal, grounding_corpus)
}

pub(super) fn answer_is_verbatim_supported_by_corpus(answer: &str, corpus: &[String]) -> bool {
    let normalized_answer = normalize_verbatim_answer(answer);
    !normalized_answer.is_empty()
        && corpus.iter().any(|candidate| {
            contains_verbatim_answer(&normalize_verbatim_answer(candidate), &normalized_answer)
        })
}

fn contains_verbatim_answer(candidate: &str, answer: &str) -> bool {
    let is_word_char = |ch: char| ch.is_alphanumeric() || ch == '_';
    candidate.char_indices().any(|(start, _)| {
        if !candidate[start..].starts_with(answer) {
            return false;
        }
        let end = start + answer.len();
        let starts_inside_word = answer.chars().next().is_some_and(is_word_char)
            && candidate[..start].chars().next_back().is_some_and(is_word_char);
        let ends_inside_word = answer.chars().next_back().is_some_and(is_word_char)
            && candidate[end..].chars().next().is_some_and(is_word_char);
        !starts_inside_word && !ends_inside_word
    })
}

fn normalize_verbatim_answer(value: &str) -> String {
    normalize_boundary_verification_text(value).replace('`', "")
}

pub(super) fn formal_exact_claim_is_supported_by_corpus(
    claim: &FormalExactClaim,
    corpus: &[String],
) -> bool {
    match claim.kind() {
        FormalExactClaimKind::Numeric | FormalExactClaimKind::IsoDate => {
            exact_numeric_literal_is_supported_by_corpus(claim.literal(), corpus)
        }
        FormalExactClaimKind::PrefixedVersion => {
            prefixed_version_is_supported_by_corpus(claim.literal(), corpus)
        }
    }
}

pub(super) fn exact_numeric_literal_is_supported_by_corpus(
    literal: &str,
    corpus: &[String],
) -> bool {
    let needle = normalize_boundary_verification_text(literal);
    !needle.is_empty()
        && corpus.iter().any(|candidate| contains_exact_numeric_with_boundaries(candidate, &needle))
}

fn contains_exact_numeric_with_boundaries(candidate: &str, needle: &str) -> bool {
    candidate.match_indices(needle).any(|(start, matched)| {
        if numeric_parameter_default(candidate, start).is_some() {
            return false;
        }
        if start > 0
            && let Some(value) = numeric_parameter_default(candidate, start - 1)
        {
            return value == matched;
        }
        has_numeric_boundaries(candidate, start, start + matched.len())
    })
}

pub(super) fn has_numeric_boundaries(candidate: &str, start: usize, end: usize) -> bool {
    numeric_boundary_before(candidate, start) && numeric_boundary_after(candidate, end)
}

fn numeric_boundary_before(candidate: &str, start: usize) -> bool {
    let before = candidate[..start].chars().next_back();
    if before.is_some_and(|ch| ch.is_alphanumeric() || ch == '_') {
        return false;
    }
    // A sign is part of the value, not punctuation around it: positive `90`
    // must not be accepted from authoritative evidence containing `-90` or `+90`.
    if before.is_some_and(|ch| matches!(ch, '-' | '+')) {
        return false;
    }
    if before.is_some_and(|ch| matches!(ch, '.' | ':' | '/')) {
        return !candidate[..start].chars().rev().nth(1).is_some_and(|ch| ch.is_ascii_digit());
    }
    true
}

fn numeric_boundary_after(candidate: &str, end: usize) -> bool {
    let mut after = candidate[end..].chars();
    let adjacent = after.next();
    if adjacent.is_some_and(|ch| ch.is_alphanumeric() || ch == '_') {
        return false;
    }
    if adjacent.is_some_and(|ch| matches!(ch, '.' | ':' | '/' | '-' | '+')) {
        return !after.next().is_some_and(|ch| ch.is_ascii_digit());
    }
    true
}

fn prefixed_version_is_supported_by_corpus(literal: &str, corpus: &[String]) -> bool {
    let normalized = normalize_verification_literal(literal);
    let Some(unprefixed) = normalized.strip_prefix('v') else {
        return false;
    };
    if unprefixed.is_empty() {
        return false;
    }
    corpus.iter().any(|candidate| {
        contains_version_with_boundaries(candidate, &normalized)
            || contains_version_with_boundaries(candidate, unprefixed)
    })
}

fn contains_version_with_boundaries(candidate: &str, needle: &str) -> bool {
    candidate.match_indices(needle).any(|(start, matched)| {
        let end = start + matched.len();
        let before = candidate[..start].chars().next_back();
        let after = candidate[end..].chars().next();
        let before_supported = before.is_none_or(version_boundary);
        let after_supported = after.is_none_or(version_boundary);
        before_supported && after_supported
    })
}

fn version_boundary(ch: char) -> bool {
    !ch.is_alphanumeric() && ch != '_' && !matches!(ch, '.' | '-' | '+')
}

fn decorated_version_literal_is_supported_by_corpus(literal: &str, corpus: &[String]) -> bool {
    let normalized_literal = normalize_verification_literal(literal);
    let version_tokens = extract_numeric_version_tokens(literal);
    if version_tokens.is_empty() {
        return false;
    }
    let literal_without_versions = version_tokens
        .iter()
        .fold(normalized_literal.clone(), |accumulator, version| accumulator.replace(version, ""));
    if literal_without_versions.chars().filter(|ch| ch.is_alphanumeric()).count() > 32 {
        return false;
    }
    let mut components = version_tokens;
    if literal_without_versions.chars().any(char::is_alphanumeric) {
        components.push(literal_without_versions);
    }
    corpus.iter().any(|candidate| candidate_contains_components_within_span(candidate, &components))
}

fn extract_numeric_version_tokens(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars = value.chars().collect::<Vec<_>>();
    let mut start: Option<usize> = None;
    for (index, ch) in chars.iter().copied().enumerate() {
        if ch.is_ascii_digit() || ch == '.' {
            start.get_or_insert(index);
            continue;
        }
        if let Some(start_index) = start.take() {
            push_version_token(&chars[start_index..index], &mut tokens);
        }
    }
    if let Some(start_index) = start {
        push_version_token(&chars[start_index..], &mut tokens);
    }
    tokens.sort();
    tokens.dedup();
    tokens
}

fn push_version_token(chars: &[char], tokens: &mut Vec<String>) {
    let token = chars.iter().collect::<String>().trim_matches('.').to_string();
    if token.is_empty() {
        return;
    }
    let parts = token.split('.').collect::<Vec<_>>();
    let has_version_shape = (2..=3).contains(&parts.len())
        && parts.iter().all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()));
    if has_version_shape {
        tokens.push(token);
    }
}

fn slash_alternative_literal_is_supported_by_corpus(literal: &str, corpus: &[String]) -> bool {
    if !literal.contains('/') {
        return false;
    }
    let alternatives = expand_slash_literal_alternatives(literal);
    if alternatives.len() < 2 {
        return false;
    }
    corpus
        .iter()
        .any(|candidate| candidate_contains_components_within_span(candidate, &alternatives))
}

fn expand_slash_literal_alternatives(literal: &str) -> Vec<String> {
    let parts = literal
        .split('/')
        .map(|part| {
            part.trim_matches(|ch: char| {
                ch.is_whitespace()
                    || matches!(ch, '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']')
            })
        })
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let Some(first) = parts.first().copied() else {
        return Vec::new();
    };
    let prefix = shared_prefix_for_slash_tail(first);
    let mut alternatives = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        let candidate = if index == 0 || part.chars().any(|ch| matches!(ch, '.' | '_' | '-' | ':'))
        {
            (*part).to_string()
        } else if let Some(prefix) = prefix {
            format!("{prefix}{part}")
        } else {
            (*part).to_string()
        };
        let normalized = normalize_verification_literal(&candidate);
        if !normalized.is_empty() {
            alternatives.push(normalized);
        }
    }
    alternatives.sort();
    alternatives.dedup();
    alternatives
}

fn shared_prefix_for_slash_tail(first: &str) -> Option<&str> {
    let delimiter_index = first
        .char_indices()
        .rev()
        .find(|(_, ch)| matches!(ch, '.' | '_' | '-' | ':'))
        .map(|(index, ch)| index + ch.len_utf8())?;
    (delimiter_index < first.len()).then(|| &first[..delimiter_index])
}

#[derive(Debug, Default)]
struct StructuralLiteralComponents {
    has_marker: bool,
    has_placeholder_or_ellipsis: bool,
    has_non_placeholder_bracket: bool,
    components: Vec<String>,
}

fn structural_literal_is_supported_by_corpus(literal: &str, corpus: &[String]) -> bool {
    let mut parsed = parse_structural_literal_components(literal);
    if !parsed.has_marker {
        return false;
    }
    parsed.components.sort();
    parsed.components.dedup();
    if parsed.components.is_empty() {
        return false;
    }

    let component_shape_supported = parsed.has_non_placeholder_bracket
        || parsed.components.len() >= 2
        || (parsed.has_placeholder_or_ellipsis && parsed.components.len() == 1);
    component_shape_supported
        && corpus.iter().any(|candidate| {
            structural_components_match_candidate_within_span(&parsed.components, candidate)
        })
}

fn parse_structural_literal_components(literal: &str) -> StructuralLiteralComponents {
    let mut parsed = StructuralLiteralComponents::default();
    let mut scrubbed = String::new();
    let chars: Vec<char> = literal.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '['
            && let Some(end) = chars[index + 1..].iter().position(|candidate| *candidate == ']')
        {
            let end_index = index + 1 + end;
            parsed.has_marker = true;
            parsed.has_non_placeholder_bracket = true;
            scrubbed.push(' ');
            scrubbed.extend(chars[index..=end_index].iter());
            scrubbed.push(' ');
            index = end_index + 1;
            continue;
        }
        if ch == '<'
            && let Some(end) = chars[index + 1..].iter().position(|candidate| *candidate == '>')
        {
            let end_index = index + 1 + end;
            let content: String = chars[index + 1..end_index].iter().collect();
            if is_placeholder_angle_content(&content) {
                parsed.has_marker = true;
                parsed.has_placeholder_or_ellipsis = true;
                scrubbed.push(' ');
                index = end_index + 1;
                continue;
            }
        }
        if ch == '…' {
            parsed.has_marker = true;
            parsed.has_placeholder_or_ellipsis = true;
            scrubbed.push(' ');
            index += 1;
            continue;
        }
        if ch == '.'
            && index + 2 < chars.len()
            && chars[index + 1] == '.'
            && chars[index + 2] == '.'
        {
            parsed.has_marker = true;
            parsed.has_placeholder_or_ellipsis = true;
            scrubbed.push(' ');
            index += 3;
            continue;
        }
        scrubbed.push(ch);
        index += 1;
    }

    parsed.components = scrubbed
        .split(is_structural_component_separator)
        .map(|component| {
            component
                .trim_matches(|ch: char| {
                    ch.is_whitespace()
                        || matches!(ch, '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '{' | '}')
                })
                .to_string()
        })
        .filter(|component| !component.is_empty())
        .map(|component| normalize_verification_literal(&component))
        .filter(|component| !component.is_empty())
        .collect();
    parsed
}

fn is_placeholder_angle_content(content: &str) -> bool {
    let trimmed = content.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 40
        && trimmed.chars().any(|ch| ch.is_alphabetic())
        && trimmed.chars().all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | ' '))
}

fn is_structural_component_separator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '=' | ':' | ',' | ';')
}

fn structural_components_match_candidate_within_span(
    components: &[String],
    candidate: &str,
) -> bool {
    let normalized_components = components
        .iter()
        .filter_map(|component| {
            if candidate.contains(component) {
                Some(component.clone())
            } else {
                component
                    .strip_prefix('[')
                    .and_then(|value| value.strip_suffix(']'))
                    .filter(|inner| !inner.is_empty() && candidate.contains(*inner))
                    .map(ToOwned::to_owned)
            }
        })
        .collect::<Vec<_>>();
    normalized_components.len() == components.len()
        && candidate_contains_components_within_span(candidate, &normalized_components)
}

fn candidate_contains_components_within_span(candidate: &str, components: &[String]) -> bool {
    if components.is_empty() {
        return false;
    }
    let mut ranges_by_component = Vec::<Vec<(usize, usize)>>::with_capacity(components.len());
    for component in components {
        if component.is_empty() {
            return false;
        }
        let ranges = find_component_ranges(candidate, component, 32);
        if ranges.is_empty() {
            return false;
        }
        ranges_by_component.push(ranges);
    }
    let anchor_index = ranges_by_component
        .iter()
        .enumerate()
        .min_by_key(|(_, ranges)| ranges.len())
        .map(|(index, _)| index)
        .unwrap_or(0);
    for &(anchor_start, anchor_end) in &ranges_by_component[anchor_index] {
        let mut min_start = anchor_start;
        let mut max_end = anchor_end;
        let mut matched = true;
        for (index, ranges) in ranges_by_component.iter().enumerate() {
            if index == anchor_index {
                continue;
            }
            let Some((next_start, next_end)) = ranges
                .iter()
                .copied()
                .filter(|(start, end)| {
                    max_end.max(*end).saturating_sub(min_start.min(*start))
                        <= VERIFICATION_LITERAL_COMPONENT_MAX_NORMALIZED_SPAN
                })
                .min_by_key(|(start, end)| max_end.max(*end).saturating_sub(min_start.min(*start)))
            else {
                matched = false;
                break;
            };
            min_start = min_start.min(next_start);
            max_end = max_end.max(next_end);
        }
        if matched
            && max_end.saturating_sub(min_start)
                <= VERIFICATION_LITERAL_COMPONENT_MAX_NORMALIZED_SPAN
        {
            return true;
        }
    }
    false
}

fn find_component_ranges(
    candidate: &str,
    component: &str,
    max_ranges: usize,
) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut cursor = 0usize;
    while cursor <= candidate.len() {
        let Some(relative) = candidate[cursor..].find(component) else {
            break;
        };
        let start = cursor + relative;
        let end = start + component.len();
        ranges.push((start, end));
        if ranges.len() >= max_ranges {
            break;
        }
        cursor = start.saturating_add(component.len().max(1));
    }
    ranges
}

fn split_http_literal(literal: &str) -> Option<(&str, &str)> {
    let (method, rest) = literal.trim().split_once(char::is_whitespace)?;
    let target = rest.trim();
    (HTTP_METHODS.contains(&method)
        && !target.contains(char::is_whitespace)
        && is_request_target(target))
    .then_some((method, target))
}

fn is_request_target(value: &str) -> bool {
    value.starts_with('/') || is_http_url(value)
}

pub(super) fn formatted_address(literal: &str) -> Option<String> {
    let value = decoded_verification_text(literal);
    let value = value.trim();
    ((is_request_target(value) && !value.contains(char::is_whitespace))
        || split_http_literal(value).is_some())
    .then(|| value.to_owned())
}

impl ExactRelationships<'_> {
    pub(super) fn supports_address(&self, literal: &str) -> bool {
        let mut lines = self.request_lines.iter().flat_map(|text| text.lines());
        if let Some((method, target)) = split_http_literal(literal) {
            return self.request_fields.contains(&(method, target))
                || lines.any(|line| {
                    line.contains(target) && line_supports_request(line, method, target)
                });
        }
        self.fact_addresses.iter().any(|token| matches_request_target(token, literal))
            || lines.any(|line| line_supports_address(line, literal))
    }
}

fn is_http_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

pub(super) fn matches_request_target(token: &str, target: &str) -> bool {
    token == target || (is_http_url(token) && url_request_target(token) == Some(target))
}

fn line_supports_address(line: &str, target: &str) -> bool {
    line.contains(target)
        && address_tokens(line).any(|raw| {
            let token = trim_address_literal(raw);
            if is_request_target(token) {
                return matches_request_target(token, target);
            }
            if let Some((key, value)) = raw.split_once('=')
                && !key.contains('/')
                && !key.contains(['"', '\'', '`'])
            {
                let value = trim_address_literal(value);
                if is_request_target(value) {
                    return matches_request_target(value, target);
                }
            }
            if raw.starts_with('[')
                && let Some((_, link)) = raw.split_once("](")
                && let Some(href) = link.trim_end_matches(['.', ',', ';']).strip_suffix(')')
            {
                return matches_request_target(href, target);
            }
            let Some(quote) = raw.chars().find(|c| matches!(c, '"' | '\'' | '`')) else {
                return false;
            };
            raw.split(quote).skip(1).step_by(2).any(|part| matches_request_target(part, target))
        })
}

// A Markdown list can describe one HTTP request in two fields. Never pair
// values across chunks, list levels, intervening content or repeated fields.
fn labelled_http_request(text: &str) -> Option<(&str, &str)> {
    if text.len() > super::chunk_support::MAX_EVIDENCE_SOURCE_UTF8_BYTES
        || !text.contains('/')
        || !text.contains(':')
    {
        return None;
    }
    let mut fields = text.lines().filter(|line| !line.trim().is_empty()).enumerate().filter_map(
        |(index, line)| {
            let body = line.trim_start().strip_prefix(['-', '*', '+'])?;
            if !body.starts_with([' ', '\t']) {
                return None;
            }
            let (key, value) = body.split_once(':')?;
            let key = key.trim();
            let is_method = key.eq_ignore_ascii_case("method");
            if !is_method && !key.eq_ignore_ascii_case("path") {
                return None;
            }
            let value = value.trim();
            let value = value.strip_prefix('`').and_then(|v| v.strip_suffix('`')).unwrap_or(value);
            Some((index, &line[..line.len() - body.len()], is_method, value))
        },
    );
    let (first, marker, true, method) = fields.next()? else { return None };
    let (second, next_marker, false, path) = fields.next()? else { return None };
    (second == first + 1
        && marker == next_marker
        && fields.next().is_none()
        && HTTP_METHODS.contains(&method)
        && path.starts_with('/')
        && !path.contains(char::is_whitespace)
        && !path.contains('`'))
    .then_some((method, path))
}

fn line_supports_request(line: &str, method: &str, target: &str) -> bool {
    let mut verb = None;
    let mut previous = None;
    let mut addresses = 0;
    let mut matching_target = false;
    let mut ambiguous = false;
    for token in address_tokens(line).map(trim_address_literal) {
        if HTTP_METHODS.contains(&token) {
            ambiguous |= verb.replace(token).is_some();
        } else if is_request_target(token) {
            addresses += 1;
            if matches_request_target(token, target) {
                if previous == Some(method) {
                    return true;
                }
                matching_target = true;
            }
        }
        previous = Some(token);
    }
    // Prose such as "Send a GET request to /items" must identify just one pair.
    !ambiguous
        && verb == Some(method)
        && addresses == 1
        && matching_target
        && line.len() <= VERIFICATION_LITERAL_COMPONENT_MAX_NORMALIZED_SPAN
}

pub(super) fn conflicting_fact_group_count(evidence: &AuthoritativeAnswerEvidence) -> usize {
    let mut groups = HashMap::<_, Vec<_>>::new();
    for fact in &evidence.technical_facts {
        if let Some(group_id) = &fact.conflict_group_id {
            groups.entry(group_id).or_default().push(fact);
        }
    }
    groups
        .values()
        .filter(|facts| {
            facts.iter().any(|f| f.normalized_value_text != facts[0].normalized_value_text)
                && !distinct_environment_fields(evidence, facts)
        })
        .count()
}

// A published group can predate field-aware extraction. Keep the conflict
// unless every member has an unambiguous binding in its own admitted block.
fn distinct_environment_fields(
    evidence: &AuthoritativeAnswerEvidence,
    facts: &[&KnowledgeTechnicalFactRow],
) -> bool {
    use crate::services::ingest::technical_facts::environment_binding;

    let mut bindings = HashMap::new();
    for fact in facts {
        if fact.fact_kind != "environment_variable"
            || fact.normalized_value_exact != fact.display_value
        {
            return false;
        }
        let [id] = fact.support_block_ids.as_slice() else { return false };
        let Some(block) = evidence.structured_blocks.iter().find(|block| {
            block.block_id == *id
                && block.workspace_id == fact.workspace_id
                && block.library_id == fact.library_id
                && block.document_id == fact.document_id
                && block.revision_id == fact.revision_id
        }) else {
            return false;
        };
        let name = &fact.normalized_value_exact;
        let Some(key) = environment_binding(&block.text, name) else { return false };
        if bindings.insert(key.to_ascii_lowercase(), name).is_some_and(|other| other != name) {
            return false;
        }
    }
    true
}
