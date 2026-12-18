use std::collections::BTreeSet;

#[must_use]
pub fn dotted_version_terms(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    dotted_versions(text).map(|(term, _)| term).filter(|term| seen.insert(term.clone())).collect()
}

#[must_use]
pub fn dotted_version_key(text: &str) -> Option<[u32; 4]> {
    dotted_versions(text).next().map(|(_, key)| key)
}

fn dotted_versions(text: &str) -> impl Iterator<Item = (String, [u32; 4])> {
    dotted_numeric_candidates(text).into_iter().filter_map(|candidate| {
        let mut key = [0; 4];
        for (index, part) in candidate.split('.').enumerate() {
            *key.get_mut(index)? = part.parse().ok()?;
        }
        (!looks_like_calendar_date(key)).then_some((candidate, key))
    })
}

fn dotted_numeric_candidates(text: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut current = String::new();
    let mut dot_count = 0usize;
    for character in text.chars() {
        if character.is_ascii_digit() {
            current.push(character);
            continue;
        }
        if character == '.' && !current.is_empty() && !current.ends_with('.') {
            current.push(character);
            dot_count += 1;
            continue;
        }
        push_candidate(&mut candidates, &mut current, &mut dot_count);
    }
    push_candidate(&mut candidates, &mut current, &mut dot_count);
    candidates
}

fn push_candidate(candidates: &mut Vec<String>, current: &mut String, dot_count: &mut usize) {
    if *dot_count > 0 {
        let candidate = current.trim_end_matches('.');
        if candidate.contains('.') {
            candidates.push(candidate.to_string());
        }
    }
    current.clear();
    *dot_count = 0;
}

fn looks_like_calendar_date([day, month, year, _]: [u32; 4]) -> bool {
    (1..=31).contains(&day) && (1..=12).contains(&month) && year >= 1900
}

#[cfg(test)]
mod tests {
    use super::{dotted_version_key, dotted_version_terms};

    #[test]
    fn dotted_version_terms_extract_prefix_with_trailing_dot() {
        assert_eq!(dotted_version_terms("Alpha Suite 7.8."), vec!["7.8"]);
    }

    #[test]
    fn dotted_version_key_extracts_dotted_versions() {
        assert_eq!(dotted_version_key("Alpha Suite Version 2.10.3 Notes"), Some([2, 10, 3, 0]));
    }

    #[test]
    fn out_of_range_components_invalidate_the_whole_version() {
        let text = "4294967296.2.3 1.4294967296.3 1.2.4294967296 1.2.3.4294967296 \
                    23.1.2.3.4 4294967295.1.2.3.4294967296 4.4294967295";
        assert_eq!(dotted_version_terms(text), ["4.4294967295"]);
        assert_eq!(dotted_version_key(text), Some([4, u32::MAX, 0, 0]));
    }

    #[test]
    fn dotted_version_key_ignores_calendar_dates() {
        assert_eq!(dotted_version_key("Compliance notice 29.08.2019"), None);
    }
}
