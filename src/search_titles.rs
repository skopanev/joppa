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

/// Precomputed query state for title boost scoring without per-row allocations.
pub(in crate::store::search_query) struct TitleMatcher {
    query: String,
    words: Vec<(String, bool)>,
}

impl TitleMatcher {
    /// Build a matcher for `query`. Queries shorter than 3 characters stay inactive.
    pub(in crate::store::search_query) fn new(query: &str) -> Self {
        let query = query.trim().to_lowercase();
        if query.chars().count() < 3 {
            return Self {
                query: String::new(),
                words: vec![],
            };
        }
        let words = query
            .split_whitespace()
            .filter(|w| w.chars().count() >= 3)
            .map(|w| (w.to_owned(), w.contains(['/', ':', '_'])))
            .collect();
        Self { query, words }
    }

    /// Return true when `query` can produce a non-zero title boost.
    pub(in crate::store::search_query) fn is_active(&self) -> bool {
        !self.query.is_empty()
    }

    /// Score `title` against the query using a reusable lowercase scratch buffer.
    pub(in crate::store::search_query) fn score_with_buf(
        &self,
        title: &str,
        buf: &mut String,
    ) -> f64 {
        if self.query.is_empty() {
            return 0.0;
        }
        let trimmed = title.trim();
        buf.clear();
        if trimmed.is_ascii() {
            buf.reserve(trimmed.len());
            for b in trimmed.bytes() {
                buf.push(b.to_ascii_lowercase() as char);
            }
        } else if !trimmed.contains('Σ') {
            buf.reserve(trimmed.len());
            for ch in trimmed.chars() {
                for lo in ch.to_lowercase() {
                    buf.push(lo);
                }
            }
        } else {
            buf.push_str(&trimmed.to_lowercase());
        }
        if buf.as_str() == self.query {
            return 0.10;
        }
        if buf.contains(&self.query) {
            return 0.035;
        }
        let all =
            !self.words.is_empty() && self.words.iter().all(|(w, _)| buf.contains(w.as_str()));
        let token = self
            .words
            .iter()
            .any(|(w, special)| *special && buf.contains(w.as_str()));
        if all || token { 0.025 } else { 0.0 }
    }
}

/// The score that a title adds for `query`: 0.10 for the same text, 0.035 when it holds the
/// query, 0.025 when it holds each word of 3 characters or more, or a word with `/`, `:` or
/// `_`. Each stays below the 1.0 of an exact address or ID.
#[cfg(test)]
pub(in crate::store::search_query) fn title_boost(title: &str, query: &str) -> f64 {
    TitleMatcher::new(query).score_with_buf(title, &mut String::new())
}

/// Exact item ID, address, alias, and 8-character local ID branches for single-token queries.
pub(super) fn exact_sql(query: &str, d: &str) -> String {
    if query.trim().contains(char::is_whitespace) {
        return String::new();
    }
    let mut sql = format!(
        "UNION ALL
      SELECT d.workspace,d.kind,d.local_id,-1,true,true,0::real,d.title FROM joppa.item_ids i LEFT JOIN joppa.object_aliases a ON a.workspace=i.workspace AND a.address=i.kind||':'||i.local_id JOIN joppa.search_documents d
      ON d.workspace=i.workspace AND d.kind=COALESCE(split_part(a.target,':',1),i.kind) AND d.local_id=COALESCE(split_part(a.target,':',2),i.local_id)
      WHERE i.id=joppa.short_item_id($2) AND d.workspace=ANY($1) AND {d}"
    );
    if !query.contains(char::is_whitespace) && query.contains(':') {
        sql.push_str(&format!(
            " UNION ALL
      SELECT d.workspace,d.kind,d.local_id,-1,true,false,0::real,d.title FROM unnest($1::text[]) ws(workspace)
      LEFT JOIN joppa.object_aliases a ON a.workspace=ws.workspace AND a.address=$2
      JOIN joppa.search_documents d ON d.workspace=ws.workspace AND strpos(COALESCE(a.target,$2),':')>0
        AND d.kind=split_part(COALESCE(a.target,$2),':',1) AND d.local_id=substr(COALESCE(a.target,$2),strpos(COALESCE(a.target,$2),':')+1)
      WHERE {d}"
        ));
    } else if query.len() == 8
        && query
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        sql.push_str(&format!(
            " UNION ALL
      SELECT d.workspace,d.kind,d.local_id,-1,true,false,0::real,d.title FROM joppa.search_documents d
      WHERE d.workspace=ANY($1) AND d.local_id=$2 AND {d}
      UNION ALL
      SELECT d.workspace,d.kind,d.local_id,-1,true,false,0::real,d.title FROM joppa.object_aliases a
      JOIN joppa.search_documents d ON d.workspace=a.workspace
        AND d.kind=split_part(a.target,':',1) AND d.local_id=substr(a.target,strpos(a.target,':')+1)
      WHERE a.workspace=ANY($1) AND split_part(a.address,':',2)=$2 AND {d}"
        ));
    }
    sql
}
