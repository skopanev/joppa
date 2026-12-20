//! Title substring matching patterns and boost scoring for `search_candidates`.

/// LIKE patterns matching the trimmed query or any `[/:_]` token of 3+ chars against `lower(title)`.
pub(super) fn title_patterns(query: &str) -> Vec<String> {
    let trimmed = query.trim().to_lowercase();
    if trimmed.chars().count() < 3 {
        return vec![];
    }
    let like = |s: &str| {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('%');
        for ch in s.chars() {
            if matches!(ch, '\\' | '%' | '_') {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('%');
        out
    };
    let mut out = vec![like(&trimmed)];
    for token in trimmed.split_whitespace() {
        if token.chars().count() >= 3 && token.contains(['/', ':', '_']) {
            let pat = like(token);
            if !out.contains(&pat) && out.len() < 16 {
                out.push(pat);
            }
        }
    }
    out
}

/// The score that a title adds for `query`: 0.10 for the same text, 0.035 when it holds the
/// query, 0.025 when it holds each word of 3 characters or more, or a word with `/`, `:` or
/// `_`. Each stays below the 1.0 of an exact address or ID.
pub(in crate::store::search_query) fn title_boost(title: &str, query: &str) -> f64 {
    let (title, query) = (title.trim().to_lowercase(), query.trim().to_lowercase());
    if query.chars().count() < 3 {
        return 0.0;
    }
    if title == query {
        return 0.10;
    }
    if title.contains(&query) {
        return 0.035;
    }
    let words: Vec<&str> = query
        .split_whitespace()
        .filter(|w| w.chars().count() >= 3)
        .collect();
    let all = !words.is_empty() && words.iter().all(|w| title.contains(w));
    let token = words
        .iter()
        .any(|w| w.contains(['/', ':', '_']) && title.contains(w));
    if all || token { 0.025 } else { 0.0 }
}
