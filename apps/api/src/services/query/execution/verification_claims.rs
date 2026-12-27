use std::{borrow::Cow, collections::HashSet};

use super::technical_literals::iso_date_literal;
use crate::services::query::latest_versions::prefixed_semver_like_literal_at;
use uuid::Uuid;

const MAX_FORMAL_EXACT_LITERAL_BYTES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FormalExactClaimKind {
    Numeric,
    IsoDate,
    PrefixedVersion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FormalExactClaim {
    literal: String,
    kind: FormalExactClaimKind,
}

impl FormalExactClaim {
    pub(super) fn new(literal: impl Into<String>, kind: FormalExactClaimKind) -> Self {
        Self { literal: literal.into(), kind }
    }

    pub(super) fn literal(&self) -> &str {
        &self.literal
    }

    pub(super) fn kind(&self) -> FormalExactClaimKind {
        self.kind
    }
}

pub(super) fn extract_answer_literals(mut answer: &str) -> (Vec<String>, Vec<String>) {
    let mut inline = Vec::new();
    let mut fenced = Vec::new();
    let mut seen_inline = HashSet::new();
    let mut seen_fenced = HashSet::new();
    while let Some((_, rest)) = answer.split_once('`') {
        if let Some(after_fence) = rest.strip_prefix("``") {
            let Some((body, tail)) = after_fence.split_once("```") else { break };
            // The first line is the optional info string, not evidence.
            for line in body.lines().skip(1).map(str::trim) {
                if !line.is_empty() && seen_fenced.insert(line) {
                    fenced.push(line.to_owned());
                }
            }
            answer = tail;
        } else {
            let Some((literal, tail)) = rest.split_once('`') else { break };
            let literal = literal.trim();
            if !literal.is_empty() && seen_inline.insert(literal) {
                inline.push(literal.to_owned());
            }
            answer = tail;
        }
    }
    (inline, fenced)
}

pub(super) fn extract_formal_exact_claims(answer: &str) -> Vec<FormalExactClaim> {
    let mut claims = Vec::new();
    let mut seen = HashSet::new();
    for line in answer.lines() {
        for token in strip_markdown_ordered_list_marker(line).split_whitespace() {
            for claim in formal_exact_claim_candidates(token) {
                if seen.insert(normalize_verification_literal(claim.literal())) {
                    claims.push(claim);
                }
            }
        }
    }
    claims
}

pub(super) fn source_address_literal(literal: &str) -> Option<(Uuid, Uuid)> {
    let (document_id, revision_id) = literal.split_once('@')?;
    if document_id.len() != 36 || revision_id.len() != 36 {
        return None;
    }
    Some((Uuid::parse_str(document_id).ok()?, Uuid::parse_str(revision_id).ok()?))
}

fn strip_markdown_ordered_list_marker(line: &str) -> &str {
    let trimmed = line.trim_start();
    let digit_bytes = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digit_bytes == 0 {
        return line;
    }
    let remainder = &trimmed[digit_bytes..];
    let Some(body) = remainder.strip_prefix('.').or_else(|| remainder.strip_prefix(')')) else {
        return line;
    };
    if body.is_empty() {
        return body;
    }
    if !body.chars().next().is_some_and(char::is_whitespace) {
        return line;
    }
    body.trim_start()
}

fn formal_exact_claim_candidates(token: &str) -> Vec<FormalExactClaim> {
    // An inline source address is checked as a citation, not as two numbers.
    let inline = token
        .trim_start_matches(['(', '[', '«'])
        .trim_end_matches(['.', ',', ';', ':', ')', ']', '»'])
        .strip_prefix('`')
        .and_then(|literal| literal.strip_suffix('`'));
    if inline.and_then(source_address_literal).is_some() {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    let bytes = token.as_bytes();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let Some(ch) = token[cursor..].chars().next() else {
            break;
        };
        if let Some((next_cursor, claim)) = prefixed_version_claim_at(token, cursor, ch) {
            candidates.push(claim);
            cursor = next_cursor;
            continue;
        }
        if let Some((next_cursor, claim)) = numeric_claim_at(token, bytes, cursor, ch) {
            candidates.push(claim);
            cursor = next_cursor;
            continue;
        }
        cursor += ch.len_utf8();
    }
    candidates
}

fn prefixed_version_claim_at(
    token: &str,
    cursor: usize,
    ch: char,
) -> Option<(usize, FormalExactClaim)> {
    if !matches!(ch, 'v' | 'V') {
        return None;
    }
    let literal = prefixed_semver_like_literal_at(token, cursor)?;
    (literal.len() <= MAX_FORMAL_EXACT_LITERAL_BYTES).then(|| {
        (
            cursor + literal.len(),
            FormalExactClaim::new(literal, FormalExactClaimKind::PrefixedVersion),
        )
    })
}

fn numeric_claim_at(
    token: &str,
    bytes: &[u8],
    cursor: usize,
    ch: char,
) -> Option<(usize, FormalExactClaim)> {
    if ch == '-'
        && let Some(value) = numeric_parameter_default(token, cursor)
    {
        return Some((
            cursor + 1 + value.len(),
            FormalExactClaim::new(value, numeric_claim_kind(value)?),
        ));
    }
    if !numeric_literal_starts_at(token, bytes, cursor, ch) {
        return None;
    }

    let end = numeric_literal_end(bytes, cursor + ch.len_utf8());
    let candidate = numeric_claim_candidate(token, cursor, end)?;
    let kind = numeric_claim_kind(candidate)?;
    Some((end, FormalExactClaim::new(candidate, kind)))
}

/// In `${NAME:-42}` the dash belongs to the operator. A negative default
/// has its own sign, as in `${NAME:--42}`.
pub(super) fn numeric_parameter_default(text: &str, dash: usize) -> Option<&str> {
    if text.as_bytes().get(dash) != Some(&b'-') {
        return None;
    }
    let head = text[..dash].strip_suffix(':')?;
    let prefix = head.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let name = &head[prefix.len()..];
    if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || prefix.strip_suffix("${")?.ends_with(['$', '\\'])
    {
        return None;
    }
    let rest = &text[dash + 1..];
    let end = numeric_literal_end(rest.as_bytes(), 0);
    let value = &rest[..end];
    (rest[end..].starts_with('}') && is_exact_numeric_literal(value)).then_some(value)
}

fn numeric_literal_end(bytes: &[u8], mut cursor: usize) -> usize {
    while cursor < bytes.len()
        && (bytes[cursor].is_ascii_digit()
            || matches!(bytes[cursor], b'.' | b':' | b'/' | b'-' | b'+' | b'%'))
    {
        cursor += 1;
    }
    cursor
}

fn numeric_claim_candidate(token: &str, start: usize, end: usize) -> Option<&str> {
    (!token[end..].chars().next().is_some_and(is_claim_identifier_char))
        .then(|| token[start..end].trim_end_matches(['.', ':', '/', '-', '+']))
}

fn numeric_claim_kind(candidate: &str) -> Option<FormalExactClaimKind> {
    if !is_exact_numeric_literal(candidate) {
        return None;
    }
    Some(if iso_date_literal(candidate.as_bytes()).is_some() {
        FormalExactClaimKind::IsoDate
    } else {
        FormalExactClaimKind::Numeric
    })
}

fn numeric_literal_starts_at(token: &str, bytes: &[u8], start: usize, ch: char) -> bool {
    let before = token[..start].chars().next_back();
    if matches!(ch, '+' | '-') {
        return bytes.get(start + 1).is_some_and(u8::is_ascii_digit)
            && before.is_none_or(|candidate| !is_claim_identifier_char(candidate));
    }
    if !ch.is_ascii_digit() {
        return false;
    }
    match before {
        None => true,
        Some(candidate) if is_claim_identifier_char(candidate) => false,
        Some('.' | '/' | '%' | '+' | '-') => false,
        Some(':') => !token[..start - 1].chars().next_back().is_some_and(|candidate| {
            candidate.is_ascii_digit() || matches!(candidate, '.' | ':' | '/' | '-' | '+')
        }),
        Some(_) => true,
    }
}

fn is_claim_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

pub(super) fn is_exact_numeric_literal(candidate: &str) -> bool {
    let digit_count = candidate.bytes().filter(u8::is_ascii_digit).count();
    digit_count >= 1
        && candidate.len() <= MAX_FORMAL_EXACT_LITERAL_BYTES
        && candidate.bytes().all(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'.' | b':' | b'/' | b'-' | b'+' | b'%')
        })
}

pub(super) fn decoded_verification_text(value: &str) -> Cow<'_, str> {
    if value.contains(['&', '\\']) {
        Cow::Owned(decoded_verification_chars(value).collect())
    } else {
        Cow::Borrowed(value)
    }
}

fn decoded_verification_chars(value: &str) -> impl Iterator<Item = char> + '_ {
    let mut chars = value.chars().peekable();
    std::iter::from_fn(move || {
        let ch = chars.next()?;
        if ch == '&'
            && let Some(decoded) = decode_html_entity(&mut chars)
        {
            return Some(decoded);
        }
        if ch == '\\' && chars.peek().is_some_and(|&c| is_markdown_escaped_literal_punctuation(c)) {
            return chars.next();
        }
        Some(ch)
    })
}

pub(super) fn normalize_boundary_verification_text(value: &str) -> String {
    let mut normalized = String::new();
    for ch in decoded_verification_chars(value) {
        if ch.is_whitespace() {
            if !normalized.is_empty() && !normalized.ends_with(' ') {
                normalized.push(' ');
            }
        } else {
            normalized.extend(ch.to_lowercase());
        }
    }
    if normalized.ends_with(' ') {
        normalized.pop();
    }
    normalized
}

pub(super) fn normalize_verification_literal(value: &str) -> String {
    decoded_verification_chars(value)
        .filter(|ch| !ch.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn decode_html_entity<I>(chars: &mut std::iter::Peekable<I>) -> Option<char>
where
    I: Iterator<Item = char> + Clone,
{
    let mut entity = String::new();
    let probe = chars.clone();
    let mut saw_semicolon = false;
    for next in probe {
        if next == ';' {
            saw_semicolon = true;
            break;
        }
        if entity.len() >= 16 || next.is_whitespace() {
            return None;
        }
        entity.push(next);
    }
    if !saw_semicolon {
        return None;
    }
    let decoded = match entity.as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" | "#39" => '\'',
        value if value.starts_with("#x") || value.starts_with("#X") => {
            let codepoint = u32::from_str_radix(&value[2..], 16).ok()?;
            char::from_u32(codepoint)?
        }
        value if value.starts_with('#') => {
            let codepoint = value[1..].parse::<u32>().ok()?;
            char::from_u32(codepoint)?
        }
        _ => return None,
    };
    for _ in 0..entity.chars().count() {
        chars.next();
    }
    chars.next();
    Some(decoded)
}

fn is_markdown_escaped_literal_punctuation(ch: char) -> bool {
    ch.is_ascii_punctuation() && ch != '/' && ch != '\\'
}

#[cfg(test)]
mod tests {
    use super::{
        FormalExactClaim, FormalExactClaimKind, extract_answer_literals,
        extract_formal_exact_claims,
    };

    #[test]
    fn exact_claim_extraction_is_structural_and_typed() {
        assert_eq!(
            extract_formal_exact_claims("value=1 port=9090 date=2029-04-05 build=v2.4.1"),
            [
                FormalExactClaim::new("1", FormalExactClaimKind::Numeric),
                FormalExactClaim::new("9090", FormalExactClaimKind::Numeric),
                FormalExactClaim::new("2029-04-05", FormalExactClaimKind::IsoDate),
                FormalExactClaim::new("v2.4.1", FormalExactClaimKind::PrefixedVersion),
            ]
        );
    }

    #[test]
    fn prefixed_version_accepts_sentence_punctuation_but_not_longer_identifiers() {
        assert_eq!(
            extract_formal_exact_claims("The selected version is v2.4."),
            [FormalExactClaim::new("v2.4", FormalExactClaimKind::PrefixedVersion)]
        );
        assert_eq!(
            extract_formal_exact_claims("build=v2.4-beta metadata=v2.4+build.7"),
            [
                FormalExactClaim::new("v2.4-beta", FormalExactClaimKind::PrefixedVersion),
                FormalExactClaim::new("v2.4+build.7", FormalExactClaimKind::PrefixedVersion),
            ]
        );
        assert!(extract_formal_exact_claims("v2.4.alpha").is_empty());
        assert!(extract_formal_exact_claims("v2.4.-beta").is_empty());
        assert!(extract_formal_exact_claims("v2.4_candidate").is_empty());
        assert!(extract_formal_exact_claims("v2.4.,").is_empty());
    }

    #[test]
    fn exact_claim_extraction_ignores_order_markers_and_identifier_fragments() {
        assert_eq!(
            extract_formal_exact_claims(
                "15. First neutral step.\n16) Second neutral step with value=9090."
            ),
            [FormalExactClaim::new("9090", FormalExactClaimKind::Numeric)]
        );
        assert!(extract_formal_exact_claims("item9090 release2029alpha 2029λ").is_empty());
        assert!(extract_formal_exact_claims("build=v2.4.-beta").is_empty());
    }

    #[test]
    fn exact_claim_extraction_does_not_classify_prose_by_case() {
        assert!(extract_formal_exact_claims("ExampleOwner ALPHA_STATUS BetaNode").is_empty());
    }

    #[test]
    fn keeps_distinct_literals_in_source_order_and_ignores_unclosed_fences() {
        let (inline, fenced) = extract_answer_literals(
            "📌 `α` `β` `α`\n```text\r\n  α\r\nβ\r\nα\r\n```\n```text\n`γ`",
        );
        assert_eq!(inline, ["α", "β"]);
        assert_eq!(fenced, ["α", "β"]);
    }

    #[test]
    fn unfenced_info_line_is_not_dropped_as_a_language_hint() {
        let (inline, fenced) = extract_answer_literals("```\nNODE_9\n```");

        assert!(inline.is_empty());
        assert_eq!(fenced, ["NODE_9"]);
    }

    #[test]
    fn explicit_fence_info_string_is_not_treated_as_content() {
        let (inline, fenced) = extract_answer_literals("```text\nNODE_9\n```");

        assert!(inline.is_empty());
        assert_eq!(fenced, ["NODE_9"]);
    }
}
