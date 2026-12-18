use super::*;
use crate::shared::extraction::technical_facts::{
    HTTP_METHODS, trim_address_literal, url_request_target,
};

pub(super) fn extract_url_candidates(
    block: &StructuredBlockData,
    line: &str,
) -> Vec<FactCandidate> {
    line.split_whitespace()
        .filter_map(|token| {
            extract_url_like_token(token).and_then(|url| {
                build_candidate(
                    block,
                    TechnicalFactKind::Url,
                    &url,
                    Vec::new(),
                    line,
                    "literal_url",
                )
            })
        })
        .collect()
}

pub(super) fn extract_endpoint_candidates(
    block: &StructuredBlockData,
    line: &str,
) -> Vec<FactCandidate> {
    let descriptors = endpoint_tokens(line);
    let methods = endpoint_methods(&descriptors);
    let mut facts = methods
        .iter()
        .filter_map(|method| {
            build_candidate(
                block,
                TechnicalFactKind::HttpMethod,
                method,
                Vec::new(),
                line,
                "endpoint_method",
            )
        })
        .collect::<Vec<_>>();

    let method_qualifiers = if let Some(method) = endpoint_method_qualifier(&methods) {
        vec![TechnicalFactQualifier { key: "method".to_string(), value: method.to_string() }]
    } else {
        Vec::new()
    };

    for path in endpoint_paths(&descriptors) {
        if let Some(candidate) = build_candidate(
            block,
            TechnicalFactKind::EndpointPath,
            &path,
            method_qualifiers.clone(),
            line,
            "endpoint_path",
        ) {
            facts.push(candidate);
        }
    }

    facts
}

pub(super) fn extract_port_candidates(
    block: &StructuredBlockData,
    line: &str,
) -> Vec<FactCandidate> {
    let mut ports = BTreeSet::<String>::new();

    for token in technical_tokens(line) {
        if let Some(url) = extract_url_like_token(&token)
            && let Some(port_literal) = extract_port_from_url(&url)
        {
            ports.insert(port_literal);
        }
    }

    ports
        .into_iter()
        .filter_map(|port| {
            build_candidate(block, TechnicalFactKind::Port, &port, Vec::new(), line, "network_port")
        })
        .collect()
}

pub(super) fn extract_status_code_candidates(
    block: &StructuredBlockData,
    line: &str,
) -> Vec<FactCandidate> {
    extract_http_response_status_literals(line)
        .into_iter()
        .filter_map(|status| {
            build_candidate(
                block,
                TechnicalFactKind::StatusCode,
                &status,
                Vec::new(),
                line,
                "http_status",
            )
        })
        .collect()
}

// HCL resource type and name are labels, not transports. Keep inline assignments.
fn protocol_payload(line: &str) -> &str {
    let Some((declaration, body)) = line.split_once('{') else { return line };
    let mut fields = declaration.split_whitespace();
    if !matches!(fields.next(), Some("resource" | "data" | "ephemeral")) {
        return line;
    }
    let identifier = |label: &str| {
        let name = label.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(label);
        let mut chars = name.chars();
        chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
            && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
    };
    match (fields.next(), fields.next(), fields.next()) {
        (Some(kind), Some(name), None) if identifier(kind) && identifier(name) => body,
        _ => line,
    }
}

pub(super) fn protocol_values(line: &str) -> BTreeSet<String> {
    let mut protocols = BTreeSet::<String>::new();
    for token in technical_tokens(protocol_payload(line)) {
        if let Some(url) = extract_url_like_token(&token)
            && let Some((scheme, _)) = url.split_once("://")
            && PROTOCOLS.iter().any(|protocol| protocol == &scheme)
        {
            protocols.insert(scheme.to_string());
        }
        let normalized = trim_technical_token(&token).to_ascii_lowercase();
        if PROTOCOLS.iter().any(|protocol| protocol == &normalized) {
            protocols.insert(normalized);
        }
    }

    protocols
}

pub(super) fn extract_protocol_candidates(
    block: &StructuredBlockData,
    line: &str,
) -> Vec<FactCandidate> {
    protocol_values(line)
        .into_iter()
        .filter_map(|protocol| {
            build_candidate(
                block,
                TechnicalFactKind::Protocol,
                &protocol,
                Vec::new(),
                line,
                "protocol",
            )
        })
        .collect()
}

pub(super) fn parameter_names(kind: StructuredBlockKind, line: &str) -> BTreeSet<String> {
    let mut parameters = BTreeSet::<String>::new();
    if !matches!(
        kind,
        StructuredBlockKind::EndpointBlock
            | StructuredBlockKind::TableRow
            | StructuredBlockKind::ListItem
    ) {
        return parameters;
    }

    for token in technical_tokens(line) {
        if let Some(url) = extract_url_like_token(&token) {
            for key in extract_query_parameter_keys(&url) {
                parameters.insert(key);
            }
        }
    }

    let cells = table_cells(line);
    if cells.len() >= 2
        && let Some(name) = parameter_label(&cells[0])
    {
        parameters.insert(name);
    }

    if let Some((left, _)) = line.split_once([':', '='])
        && let Some(name) = parameter_label(left)
    {
        parameters.insert(name);
    }

    parameters
}

pub(super) fn extract_parameter_candidates(
    block: &StructuredBlockData,
    line: &str,
) -> Vec<FactCandidate> {
    parameter_names(block.block_kind, line)
        .into_iter()
        .filter_map(|parameter_name| {
            build_candidate(
                block,
                TechnicalFactKind::ParameterName,
                &parameter_name,
                Vec::new(),
                line,
                "parameter_name",
            )
        })
        .collect()
}

pub(super) fn extract_auth_rule_candidates(
    block: &StructuredBlockData,
    line: &str,
) -> Vec<FactCandidate> {
    let literal = line
        .split_once(':')
        .filter(|(name, _)| name.trim().eq_ignore_ascii_case("authorization"))
        .and_then(|(_, value)| value.split_ascii_whitespace().next())
        .and_then(|scheme| {
            if scheme.eq_ignore_ascii_case("bearer") {
                Some("bearer_token")
            } else if scheme.eq_ignore_ascii_case("basic") {
                Some("basic_auth")
            } else {
                None
            }
        });

    literal
        .and_then(|value| {
            build_candidate(
                block,
                TechnicalFactKind::AuthRule,
                value,
                Vec::new(),
                line,
                "auth_rule",
            )
        })
        .into_iter()
        .collect()
}

pub(super) fn technical_tokens(line: &str) -> Vec<String> {
    line.split_whitespace()
        .map(trim_technical_token)
        .map(str::to_string)
        .filter(|token| !token.is_empty())
        .collect()
}

pub(super) fn endpoint_tokens(line: &str) -> Vec<String> {
    let mut tokens =
        crate::shared::extraction::address_tokens(line).map(str::to_owned).collect::<Vec<_>>();
    for cell in table_cells(crate::shared::extraction::slash_comment_body(line).unwrap_or(line)) {
        if crate::shared::extraction::slash_comment_body(trim_address_literal(&cell)).is_none()
            && !tokens.contains(&cell)
        {
            tokens.push(cell);
        }
    }
    tokens
}

pub(super) fn endpoint_paths(tokens: &[String]) -> impl Iterator<Item = String> {
    tokens.iter().filter_map(|token| {
        extract_path_like_token(token)
            .or_else(|| extract_url_like_token(token).and_then(|url| extract_url_path(&url)))
    })
}

pub(super) fn endpoint_methods(tokens: &[String]) -> BTreeSet<&'static str> {
    let mut fields = tokens.iter().filter(|token| token.as_str() != "|").peekable();
    let mut methods = BTreeSet::new();
    while let Some(token) = fields.next() {
        let Some(method) = normalize_http_method(token) else { continue };
        // "Get the current state" is prose. A mixed-case verb needs a request target.
        if trim_technical_token(token) == method
            || fields.peek().is_some_and(|target| {
                extract_path_like_token(target).is_some()
                    || extract_url_like_token(target).is_some()
            })
        {
            methods.insert(method);
        }
    }
    methods
}

pub(super) fn endpoint_method_qualifier(methods: &BTreeSet<&'static str>) -> Option<&'static str> {
    methods.first().copied().filter(|_| methods.len() == 1)
}

fn table_cells(line: &str) -> Vec<String> {
    if !line.contains('|') {
        return Vec::new();
    }
    line.split('|')
        .map(collapse_literal_whitespace)
        .map(|cell| strip_leading_marker(&cell))
        .filter(|cell| !cell.is_empty())
        .collect()
}

/// Validates a token as a well-formed URL using the `url` crate
/// (RFC 3986). Replaces the old `starts_with("http://")` heuristic
/// that couldn't distinguish a real URL from a comment that happens
/// to contain "http://" and missed edge cases like trailing parens,
/// angle brackets, and percent-encoded paths.
pub(super) fn extract_url_like_token(token: &str) -> Option<String> {
    let trimmed = trim_address_literal(token);
    let parsed = url::Url::parse(trimmed).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| trimmed.to_string())
}

fn extract_url_path(raw: &str) -> Option<String> {
    extract_path_like_token(url_request_target(raw)?)
}

/// Extracts query parameter keys from a URL via the `url` crate's
/// `query_pairs()` iterator. Replaces manual `split('&')` +
/// `split('=')` which silently broke on percent-encoded keys.
fn extract_query_parameter_keys(raw: &str) -> Vec<String> {
    let Ok(parsed) = url::Url::parse(raw) else {
        return Vec::new();
    };
    parsed
        .query_pairs()
        .map(|(key, _)| key.to_string())
        .filter(|key| is_parameter_name_like(key))
        .collect()
}

pub(super) fn extract_path_like_token(token: &str) -> Option<String> {
    let trimmed = trim_address_literal(token);
    if !trimmed.starts_with('/') || trimmed.len() < 2 {
        return None;
    }
    let path = trimmed.split(['?', '#']).next().unwrap_or_default();
    path.split('/').all(valid_route_segment).then(|| path.to_owned())
}

fn valid_route_segment(segment: &str) -> bool {
    let is_name = |name: &str| {
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    };
    if let Some(name) = segment.strip_prefix(':') {
        return is_name(name);
    }
    let mut rest = segment;
    while let Some((prefix, tail)) = rest.split_once('{') {
        let Some((name, suffix)) = tail.split_once('}') else { return false };
        if !is_name(name) || !prefix.chars().all(route_literal_char) {
            return false;
        }
        rest = suffix;
    }
    rest.chars().all(route_literal_char)
}

fn route_literal_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

pub(super) fn extract_port_from_url(url: &str) -> Option<String> {
    url::Url::parse(url).ok()?;
    let (_, remainder) = url.split_once("://")?;
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    let host_and_port = authority.rsplit('@').next().unwrap_or_default();
    let port = if host_and_port.starts_with('[') {
        host_and_port.split_once("]:")?.1
    } else {
        host_and_port.rsplit_once(':')?.1
    };
    extract_port_literal(port)
}

fn extract_port_literal(value: &str) -> Option<String> {
    if value.is_empty() || !value.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    let parsed = value.parse::<u16>().ok()?;
    ((1..=65535).contains(&parsed)).then_some(parsed.to_string())
}

pub(super) fn extract_http_response_status_literals(line: &str) -> BTreeSet<String> {
    technical_tokens(line)
        .windows(2)
        .filter_map(|window| {
            is_http_version_literal(&window[0])
                .then(|| trim_technical_token(&window[1]))
                .filter(|candidate| {
                    candidate.len() == 3
                        && candidate.chars().all(|character| character.is_ascii_digit())
                })
                .and_then(|candidate| {
                    candidate
                        .parse::<u16>()
                        .ok()
                        .filter(|status| (100..=599).contains(status))
                        .map(|_| candidate.to_string())
                })
        })
        .collect()
}

fn is_http_version_literal(value: &str) -> bool {
    let Some(version) = trim_technical_token(value).strip_prefix("HTTP/") else {
        return false;
    };
    let mut segments = version.split('.');
    let Some(major) = segments.next() else {
        return false;
    };
    if major.is_empty() || !major.chars().all(|character| character.is_ascii_digit()) {
        return false;
    }
    match (segments.next(), segments.next()) {
        (None, None) => true,
        (Some(minor), None) => {
            !minor.is_empty() && minor.chars().all(|character| character.is_ascii_digit())
        }
        _ => false,
    }
}

pub(super) fn is_prefixed_semver_literal(value: &str) -> bool {
    value
        .strip_prefix('v')
        .or_else(|| value.strip_prefix('V'))
        .is_some_and(|version| semver::Version::parse(version).is_ok())
}

pub(super) fn normalize_http_method(value: &str) -> Option<&'static str> {
    let upper = trim_technical_token(value).to_ascii_uppercase();
    HTTP_METHODS.into_iter().find(|method| method == &upper)
}

fn parameter_label(value: &str) -> Option<String> {
    // A colon in prose or an embedded URL does not make the first word a parameter.
    let trimmed = strip_leading_marker(value.trim());
    let candidate = trim_technical_token(&trimmed);
    is_parameter_name_like(candidate).then(|| candidate.to_string())
}

fn is_parameter_name_like(candidate: &str) -> bool {
    let compact = trim_technical_token(candidate);
    !compact.is_empty()
        && compact.len() <= 64
        && compact.chars().any(|character| character.is_ascii_alphabetic())
        && compact.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')
        })
        && (compact.contains('_')
            || compact.contains('-')
            || compact
                .chars()
                .zip(compact.chars().skip(1))
                .any(|(a, b)| a.is_ascii_lowercase() && b.is_ascii_uppercase())
            || (compact.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && compact.chars().skip(1).all(|c| c.is_ascii_lowercase())))
}

fn strip_leading_marker(value: &str) -> String {
    let mut label = value.trim();
    while let Some(("-" | "*" | "+" | ">" | "#", rest)) = label.split_once(char::is_whitespace) {
        label = rest.trim_start();
    }
    label.to_owned()
}

pub(super) fn trim_technical_token(token: &str) -> &str {
    token.trim_matches(|character: char| {
        matches!(character, ',' | ';' | ':' | ')' | '(' | ']' | '[' | '"' | '\'' | '`' | '{' | '}')
    })
}
