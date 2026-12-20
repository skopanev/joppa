//! Unit tests for partial top-K selection and reused `TitleMatcher` parity (ac:2nz5ujje).
use super::*;
use crate::store::search_query::candidates::{TitleMatcher, title_boost};

fn cand(ws: &str, kind: &str, id: &str, rev: i32, score: f64, gone: bool) -> Candidate {
    Candidate {
        workspace: ws.into(),
        kind: kind.into(),
        local_id: id.into(),
        rev,
        score,
        gone,
        exact: false,
        item: false,
    }
}

fn clone_all(src: &[Candidate]) -> Vec<Candidate> {
    src.iter()
        .map(|c| Candidate {
            workspace: c.workspace.clone(),
            kind: c.kind.clone(),
            local_id: c.local_id.clone(),
            rev: c.rev,
            score: c.score,
            gone: c.gone,
            exact: c.exact,
            item: c.item,
        })
        .collect()
}

fn full_sort_page(mut ranked: Vec<Candidate>, offset: usize, limit: usize) -> Vec<Value> {
    ranked.sort_unstable_by(cmp_candidate);
    ranked
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|c| {
            json!({
                "workspace": c.workspace,
                "kind": c.kind,
                "id": c.local_id,
                "rev": c.rev,
                "score": c.score,
                "exact": c.exact,
                "item": c.item
            })
        })
        .collect()
}

// ac:2nz5ujje
#[test]
fn partial_select_matches_full_sort_with_ties_and_all_versions() {
    let mut base = Vec::new();
    // Mix identical scores, archived flags, workspaces, kinds, local IDs, and historical revs.
    for all_versions in [false, true] {
        base.clear();
        for i in 0..80 {
            let rev = if all_versions { (i % 5) - 1 } else { -1 };
            let score = match i % 7 {
                0 => 0.10,
                1 => 0.035,
                2 => 0.025,
                _ => 1.0 / (61.0 + (i % 10) as f64),
            };
            let ws = if i % 3 == 0 { "ws-b" } else { "ws-a" };
            let kind = if i % 2 == 0 { "ac" } else { "task" };
            let id = format!("id{:03}", (i * 17) % 100);
            let gone = all_versions && i % 4 == 0;
            base.push(cand(ws, kind, &id, rev, score, gone));
        }
        for (offset, limit) in [(0, 10), (5, 12), (75, 10), (80, 5), (0, 80)] {
            let (got, total, cursor) = select_page(clone_all(&base), offset, limit);
            let want = full_sort_page(clone_all(&base), offset, limit);
            assert_eq!(total, base.len(), "all_versions={all_versions}");
            assert_eq!(
                got, want,
                "all_versions={all_versions} page {offset}+{limit}"
            );
            let want_cursor = (offset + limit < base.len()).then(|| (offset + limit).to_string());
            assert_eq!(cursor, want_cursor);
        }
    }
}

// ac:2nz5ujje
#[test]
fn reused_title_matcher_matches_title_boost_across_unicode_and_tokens() {
    let queries = [
        "at",
        "wallet",
        "The Tools/List reply is at most 13500 bytes ",
        "tools/list budget",
        "Оплата Кошелька",
        "ΣΙΓΜΑ",
        "api_key:check",
    ];
    let titles = [
        "The tools/list reply is at most 13500 bytes",
        "wallet balance",
        "  WALLET  ",
        "Оплата кошелька и перевод",
        "σιγμα тест",
        "Use api_key:check on login",
        "",
    ];
    let mut buf = String::new();
    for q in queries {
        let matcher = TitleMatcher::new(q);
        for t in titles {
            assert_eq!(
                matcher.score_with_buf(t, &mut buf),
                title_boost(t, q),
                "query={q:?} title={t:?}"
            );
        }
    }
}
