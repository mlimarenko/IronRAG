use std::collections::BTreeSet;

use unicode_normalization::UnicodeNormalization;

pub(crate) fn normalized_alnum_tokens(value: &str, min_chars: usize) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    visit_normalized_alnum_tokens(value, |token| {
        if token.chars().count() >= min_chars && !tokens.contains(token) {
            tokens.insert(token.to_owned());
        }
        true
    });
    tokens
}

/// Returns the text found between each matching pair of backticks in
/// `text`, in order. An unterminated trailing backtick is ignored (no
/// closing tick to pair it with). Shared by the answer-provenance literal
/// detector (MCP `grounded_answer`) and the agent loop's own literal
/// detection, which both need to recognize inline-code spans the same way.
pub(crate) fn backtick_literal_spans(text: &str) -> Vec<String> {
    let mut spans = Vec::new();
    let mut span_start: Option<usize> = None;
    for (index, ch) in text.char_indices() {
        if ch != '`' {
            continue;
        }
        if let Some(start) = span_start.take() {
            if start < index {
                spans.push(text[start..index].to_string());
            }
        } else {
            span_start = Some(index + ch.len_utf8());
        }
    }
    spans
}

pub(crate) fn normalized_alnum_token_sequence(value: &str, min_chars: usize) -> Vec<String> {
    normalized_alnum_token_sequence_by(value, |token| token.chars().count() >= min_chars, None)
}

pub(crate) fn normalized_alnum_token_sequence_by(
    value: &str,
    mut accept_token: impl FnMut(&str) -> bool,
    max_tokens: Option<usize>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut tokens = Vec::new();
    if max_tokens == Some(0) {
        return tokens;
    }

    visit_normalized_alnum_tokens(value, |token| {
        if accept_token(token) && !seen.contains(token) {
            let token = token.to_owned();
            seen.insert(token.clone());
            tokens.push(token);
        }
        max_tokens.is_none_or(|limit| tokens.len() < limit)
    });
    tokens
}

fn visit_normalized_alnum_tokens(value: &str, mut visit: impl FnMut(&str) -> bool) {
    let mut current = String::new();

    for ch in value.nfkc().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else {
            if !visit(current.trim()) {
                return;
            }
            current.clear();
        }
    }
    visit(current.trim());
}

pub(crate) fn literal_wildcard_prefixes(value: &str, min_alnum_chars: usize) -> Vec<String> {
    let normalized = value.nfkc().flat_map(char::to_lowercase).collect::<String>();
    let mut seen = BTreeSet::new();
    let mut prefixes = Vec::new();

    for fragment in normalized.split_whitespace() {
        let Some(wildcard_index) = fragment.find('*') else {
            continue;
        };
        let candidate = &fragment[..wildcard_index];
        let prefix = candidate.trim_matches(|ch: char| {
            !ch.is_alphanumeric() && !is_literal_wildcard_prefix_separator(ch)
        });
        if prefix.is_empty() {
            continue;
        }
        let alnum_chars = prefix.chars().filter(|ch| ch.is_alphanumeric()).count();
        if alnum_chars < min_alnum_chars {
            continue;
        }
        if seen.insert(prefix.to_string()) {
            prefixes.push(prefix.to_string());
        }
    }

    prefixes
}

const fn is_literal_wildcard_prefix_separator(ch: char) -> bool {
    matches!(ch, '-' | '_' | '.' | '/' | ':' | '@')
}

#[cfg(test)]
mod tests {
    use super::{
        literal_wildcard_prefixes, normalized_alnum_token_sequence_by, normalized_alnum_tokens,
    };

    #[test]
    fn token_set_normalizes_unicode_and_deduplicates_before_returning() {
        let tokens = normalized_alnum_tokens("Ｆｏｏ, CAFÉ cafe\u{301}; ИМЯ имя ①", 2);
        assert_eq!(tokens.into_iter().collect::<Vec<_>>(), ["café", "foo", "имя"]);
    }

    #[test]
    fn limited_token_sequence_keeps_first_occurrence_order_after_filtering() {
        let tokens = normalized_alnum_token_sequence_by(
            "№ ① ИМЯ имя café CAFÉ later",
            |token| token.chars().count() > 2,
            Some(2),
        );
        assert_eq!(tokens, ["имя", "café"]);
    }

    #[test]
    fn wildcard_prefixes_keep_structural_prefixes_without_language_lists() {
        assert_eq!(
            literal_wildcard_prefixes("show `alpha-*` and beta_module* entries", 2),
            vec!["alpha-".to_string(), "beta_module".to_string()]
        );
    }

    #[test]
    fn wildcard_prefixes_reject_unanchored_suffix_patterns() {
        assert!(literal_wildcard_prefixes("show *.pdf and *", 2).is_empty());
    }
}
