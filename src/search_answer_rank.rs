//! Candidate fusion, title boost, archived ordering, and top-k selection for search replies.
//! Avoids BTreeMap allocations and per-row string clones on large `all_versions` result sets.
use super::*;
use std::collections::{HashMap, HashSet};
use tokio_postgres::Transaction;

struct VecHit {
    workspace: String,
    kind: String,
    local_id: String,
    rev: i32,
    score: f64,
}

struct Candidate {
    workspace: String,
    kind: String,
    local_id: String,
    rev: i32,
    score: f64,
    gone: bool,
    exact: bool,
    item: bool,
}

pub(super) struct Fused {
    pub selected: Vec<Value>,
    pub total: usize,
    pub next_cursor: Option<String>,
    pub nearest_ms: u128,
}

/// Fuse word hits with optional nearest vectors, apply title boosts and archived order, and
/// return the requested page.
#[allow(clippy::too_many_arguments)]
pub(super) async fn fuse(
    tx: &Transaction<'_>,
    scope: &[String],
    query: &str,
    limit: i64,
    flags: Flags,
    bound: &crate::node_filter::Bound,
    rows: Vec<candidates::WordHit>,
    named: bool,
    vector: Option<&str>,
) -> Result<Fused> {
    let t_nearest = std::time::Instant::now();
    let mut vec_map: HashMap<String, Vec<VecHit>> = HashMap::new();
    let mut vec_count = 0usize;
    if !named && let Some(vector) = vector {
        let nearest_rows = candidates::nearest(tx, scope, vector, bound).await?;
        vec_count = nearest_rows.len();
        vec_map.reserve(vec_count);
        for (rank, row) in nearest_rows.iter().enumerate() {
            let workspace: String = row.get(0);
            let kind: String = row.get(1);
            let local_id: String = row.get(2);
            let rev: i32 = row.get(3);
            let score = 1.0 / (61.0 + rank as f64);
            let bucket = vec_map.entry(local_id.clone()).or_default();
            if let Some(existing) = bucket
                .iter_mut()
                .find(|v| v.workspace == workspace && v.kind == kind && v.rev == rev)
            {
                existing.score += score;
            } else {
                bucket.push(VecHit {
                    workspace,
                    kind,
                    local_id,
                    rev,
                    score,
                });
            }
        }
    }
    let nearest_ms = t_nearest.elapsed().as_millis();

    let matcher = if named {
        None
    } else {
        Some(candidates::TitleMatcher::new(query)).filter(candidates::TitleMatcher::is_active)
    };
    let mut title_buf = String::new();
    let mut ranked = Vec::with_capacity(if named {
        rows.len().min(16)
    } else {
        rows.len() + vec_count
    });

    for (rank, hit) in rows.into_iter().enumerate() {
        if named && !hit.exact {
            continue;
        }
        let mut score = if hit.exact {
            1.0
        } else {
            1.0 / (61.0 + rank as f64)
        };
        if hit.rev < 0
            && !vec_map.is_empty()
            && let Some(bucket) = vec_map.get_mut(hit.local_id.as_str())
            && let Some(pos) = bucket.iter().position(|v| {
                v.workspace == hit.workspace && v.kind == hit.kind && v.rev == hit.rev
            })
        {
            score += bucket.swap_remove(pos).score;
        }
        if let Some(m) = &matcher {
            score += m.score_with_buf(&hit.title, &mut title_buf);
        }
        ranked.push(Candidate {
            workspace: hit.workspace,
            kind: hit.kind,
            local_id: hit.local_id,
            rev: hit.rev,
            score,
            gone: hit.present == Some(false),
            exact: hit.exact,
            item: hit.item,
        });
    }

    if !named && !vec_map.is_empty() {
        let mut vec_only: Vec<VecHit> = vec_map.into_values().flatten().collect();
        if !vec_only.is_empty() {
            if let Some(m) = &matcher {
                let missing: Vec<Value> = vec_only
                    .iter()
                    .map(|v| {
                        json!({"workspace": v.workspace, "kind": v.kind, "id": v.local_id, "rev": v.rev})
                    })
                    .collect();
                let mut boosts: HashMap<(String, String, String, i32), f64> =
                    HashMap::with_capacity(missing.len());
                for row in
                    candidates::titles(tx, &json!(missing).to_string(), flags.all_versions).await?
                {
                    let title: String = row.get(4);
                    let boost = m.score_with_buf(&title, &mut title_buf);
                    if boost > 0.0 {
                        boosts.insert((row.get(0), row.get(1), row.get(2), row.get(3)), boost);
                    }
                }
                if !boosts.is_empty() {
                    for v in &mut vec_only {
                        if let Some(boost) = boosts.get(&(
                            v.workspace.clone(),
                            v.kind.clone(),
                            v.local_id.clone(),
                            v.rev,
                        )) {
                            v.score += *boost;
                        }
                    }
                }
            }
            let mut archived: HashSet<(String, String)> = HashSet::new();
            if flags.all_versions {
                let addrs: Vec<(String, String)> = vec_only
                    .iter()
                    .map(|v| (v.workspace.clone(), format!("{}:{}", v.kind, v.local_id)))
                    .collect();
                let (spaces, keys): (Vec<&str>, Vec<&str>) =
                    addrs.iter().map(|(w, a)| (w.as_str(), a.as_str())).unzip();
                let sql = "SELECT o.workspace,o.address FROM unnest($1::text[],$2::text[]) k(workspace,address) JOIN joppa.objects o ON o.workspace=k.workspace AND o.address=k.address WHERE NOT o.present";
                for row in tx.query(sql, &[&spaces, &keys]).await? {
                    archived.insert((row.get(0), row.get(1)));
                }
            }
            for v in vec_only {
                let gone = !archived.is_empty()
                    && archived
                        .contains(&(v.workspace.clone(), format!("{}:{}", v.kind, v.local_id)));
                ranked.push(Candidate {
                    workspace: v.workspace,
                    kind: v.kind,
                    local_id: v.local_id,
                    rev: v.rev,
                    score: v.score,
                    gone,
                    exact: false,
                    item: false,
                });
            }
        }
    }

    let (selected, total, next_cursor) = select_page(ranked, flags.offset, limit as usize);
    Ok(Fused {
        selected,
        total,
        next_cursor,
        nearest_ms,
    })
}

fn cmp_candidate(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    b.score
        .total_cmp(&a.score)
        .then_with(|| a.gone.cmp(&b.gone))
        .then_with(|| a.workspace.cmp(&b.workspace))
        .then_with(|| a.kind.cmp(&b.kind))
        .then_with(|| a.local_id.cmp(&b.local_id))
        .then_with(|| a.rev.cmp(&b.rev))
}

/// Select the page `[offset .. offset + limit)` in exact full-sort order using partial O(N) selection.
fn select_page(
    mut ranked: Vec<Candidate>,
    offset: usize,
    limit: usize,
) -> (Vec<Value>, usize, Option<String>) {
    let total = ranked.len();
    let next_cursor = (offset + limit < total).then(|| (offset + limit).to_string());
    let need = (offset + limit).min(total);
    let selected = if offset < need {
        if need < total {
            ranked.select_nth_unstable_by(need, cmp_candidate);
        }
        ranked[..need].sort_unstable_by(cmp_candidate);
        ranked[offset..need]
            .iter()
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
    } else {
        vec![]
    };
    (selected, total, next_cursor)
}

#[cfg(test)]
#[path = "search_answer_rank_tests.rs"]
mod tests;
