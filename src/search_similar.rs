//! The search by likeness (similar_to, requirement:11o57fww). The stored vector of a live
//! node, or a vector of its document made on demand, reads its nearest current documents in
//! the HNSW index. The score is the cosine likeness 1 minus the distance, clamped to 0..1
//! and rounded to 4 digits. The reply sorts by score, then by workspace and address, and
//! leaves out the node itself.
use super::*;
use crate::embeddings::{self, Embedder, PROFILE};

/// The rows that the nearest query reads at most, so a cursor goes no further.
const MAX_ROWS: usize = 1000;

/// The live node of `target` in `home`, through an old alias too: its kind, ID, title,
/// content and the stored vector of the current profile. A node whose search row still waits
/// takes its title and its data from the object.
const TARGET: &str = "SELECT o.kind,o.local_id,COALESCE(d.title,o.document->'data'->>'title',o.local_id),COALESCE(d.embed_content,d.content,o.document->'data'->>'body',''),CASE WHEN d.embedding_profile=$3 THEN d.embedding::text END FROM joppa.objects o LEFT JOIN joppa.search_documents d ON d.workspace=o.workspace AND d.kind=o.kind AND d.local_id=o.local_id WHERE o.workspace=$1 AND o.present AND o.address=COALESCE((SELECT a.target FROM joppa.object_aliases a WHERE a.workspace=$1 AND a.address=$2),$2)";

/// The page of a likeness search: limit, offset, min_score and all_workspaces.
pub type Page = (i64, usize, f64, bool);

/// The likeness search of the node `target` in `workspace`. `offset` skips that many results.
/// A hit gives workspace, kind, id, title, score, excerpt, revision and status.
pub async fn similar(
    pool: &Pool,
    actor: &str,
    workspace: &str,
    target: &str,
    filter: &crate::node_filter::NodeFilter,
    (limit, offset, min_score, all): Page,
    embedder: Option<&Embedder>,
) -> Result<Value> {
    ensure!((1..=50).contains(&limit), "limit must be 1–50");
    ensure!(
        (0.0..=1.0).contains(&min_score),
        "min_score must be a number from 0 to 1"
    );
    // Authorization precedes any provider traffic.
    let home = super::readable(pool, workspace, Some(actor)).await?;
    let row = pool
        .get()
        .await?
        .query_opt(TARGET, &[&home, &target, &PROFILE])
        .await?;
    let row = row.with_context(|| format!("similar_to {target} is not a live node"))?;
    let (kind, id): (String, String) = (row.get(0), row.get(1));
    let vector = match row.get::<_, Option<String>>(4) {
        Some(stored) => stored,
        None => {
            let input = [super::search::embedding_input(row.get(2), row.get(3))];
            let made = match embedder {
                Some(e) => {
                    tokio::time::timeout(QUERY_EMBED_TIMEOUT, e.embed_for_query(&input)).await
                }
                None => Ok(Ok(vec![])),
            };
            let made = made.ok().and_then(Result::ok).and_then(|mut v| v.pop());
            let made = made.with_context(|| format!("no vector for {target} yet: retry later"))?;
            embeddings::literal(&made)?
        }
    };
    let scope = super::scope(pool, actor, home.clone(), all).await?;
    let mut conn = pool.get().await?;
    let tx = conn
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    // Recheck after network I/O: access may have been revoked while embedding.
    for ws in &scope {
        access::check(&*tx, ws, actor, false).await?;
    }
    let bound = match crate::store::state_cache::snapshot_key(&*tx, &home).await? {
        Some(snap) => {
            crate::node_filter::memo::scoped_at(
                &home,
                snap,
                Box::pin(crate::node_filter::bind(&*tx, &home, filter, false, false)),
            )
            .await?
        }
        None => Box::pin(crate::node_filter::bind(&*tx, &home, filter, false, false)).await?,
    };
    let keep = super::candidates::keep("d", 7, &bound, 8);
    let rows_wanted = (offset + limit as usize + 1).min(MAX_ROWS) as i64 + 50;
    // A narrow filter keeps the HNSW index, as in candidates::nearest. The settings end with
    // the transaction.
    tx.batch_execute(
        "SET LOCAL hnsw.ef_search = 100; SET LOCAL hnsw.iterative_scan = strict_order; SET LOCAL hnsw.max_scan_tuples = 1000000; SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off",
    )
    .await?;
    let nearest = format!(
        "SELECT s.canonical_id,c.kind,c.local_id,c.title,c.distance,o.revision,(o.document->'data')::text,(COALESCE(o.signal,'{{}}'::jsonb)||COALESCE(o.rollup->'signal','{{}}'::jsonb))->>'tone' FROM (SELECT d.workspace,d.kind,d.local_id,d.title,d.embedding <=> $3::text::vector AS distance FROM joppa.search_documents d WHERE d.workspace=ANY($1) AND d.embedding IS NOT NULL AND d.embedding_profile=$2 AND NOT (d.workspace=$4 AND d.kind=$5 AND d.local_id=$6) AND {keep} AND EXISTS(SELECT 1 FROM joppa.objects p WHERE p.workspace=d.workspace AND p.address=d.kind||':'||d.local_id AND p.present) ORDER BY d.embedding <=> $3::text::vector LIMIT {rows_wanted}) c JOIN joppa.search_state s ON s.workspace=c.workspace JOIN joppa.objects o ON o.workspace=c.workspace AND o.address=c.kind||':'||c.local_id"
    );
    let narrows = bound.narrows();
    let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
        vec![&scope, &PROFILE, &vector, &home, &kind, &id, &narrows];
    params.extend(bound.params());
    let rows = tx.query(&nearest, &params).await?;
    tx.commit().await?;
    let mut hits: Vec<(f64, String, String, String, Value)> = rows
        .iter()
        .map(|r| {
            let score = score(r.get(4));
            let hit = json!({"workspace":r.get::<_, String>(0),"kind":r.get::<_, String>(1),
                "id":r.get::<_, String>(2),"title":r.get::<_, String>(3),"score":score,
                "excerpt":excerpt(r.get(6), LEAN_EXCERPT),"revision":r.get::<_, i32>(5),
                "status":r.get::<_, Option<String>>(7)});
            (score, r.get(0), r.get(1), r.get(2), hit)
        })
        .filter(|(s, ..)| *s >= min_score)
        .collect();
    // Equal scores sort by workspace, kind and ID, so a cursor reads a stable order.
    hits.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| (&a.1, &a.2, &a.3).cmp(&(&b.1, &b.2, &b.3)))
    });
    let more = hits.len() > offset + limit as usize && offset + (limit as usize) < MAX_ROWS;
    let page = hits.into_iter().skip(offset).take(limit as usize);
    let mut reply = json!({"items": page.map(|h| h.4).collect::<Vec<_>>()});
    if more {
        reply["next_cursor"] = json!((offset + limit as usize).to_string());
    }
    Ok(reply)
}

/// The likeness of a cosine distance: 1 minus the distance, clamped to 0..1, 4 digits.
pub fn score(distance: f64) -> f64 {
    ((1.0 - distance).clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
#[path = "search_similar_tests.rs"]
mod tests;
