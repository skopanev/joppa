//! The reply of one search: the counts, the word and exact matches, the nearest vectors, their
//! fusion and the page of results, in one repeatable-read transaction.
use super::*;

#[path = "search_answer_rank.rs"]
mod rank;

/// The public name, search position and read snapshot key of a workspace.
const STATE: &str = "SELECT COALESCE((SELECT canonical_id FROM joppa.search_state WHERE workspace=$1),(SELECT state->>'workspace_id' FROM joppa.board_cache WHERE workspace=$1),$1), COALESCE((SELECT position FROM joppa.search_state WHERE workspace=$1),0), (SELECT b.position::text||':'||b.xmin::text||':'||COALESCE(v.version,0) FROM joppa.board_cache b LEFT JOIN joppa.state_versions v ON v.workspace=b.workspace WHERE b.workspace=$1)";

struct DbPhase {
    canonical: String,
    position: i64,
    bound: crate::node_filter::Bound,
    rows: Vec<candidates::WordHit>,
    named: bool,
    total: i64,
    embedded: i64,
    bind_ms: u128,
    words_ms: u128,
}

/// The reply of one search. With `exact_only`, only an exact match answers: without one the
/// reply is None. Otherwise, query embedding overlaps with DB bind, word search, and counts.
pub(super) async fn answer(
    pool: &Pool,
    actor: Option<&str>,
    scope: &[String],
    (query, within, limit, flags): (&str, super::Within<'_>, i64, Flags),
    embedder: Option<&Embedder>,
    exact_only: bool,
) -> Result<Option<Value>> {
    let started = std::time::Instant::now();
    let home = &scope[0];
    let mut conn = pool.get().await?;
    let tx = conn
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .start()
        .await?;
    for ws in scope.iter().filter(|_| actor.is_some()) {
        access::check(&*tx, ws, actor.unwrap_or_default(), false).await?;
    }

    let db_fut = async {
        let t_bind = std::time::Instant::now();
        let state = tx.query_one(STATE, &[home]).await?;
        let canonical: String = state.get(0);
        let position: i64 = state.get(1);
        let snapshot: Option<String> = state.get(2);
        // The node filters keep the same objects in the counts and in each candidate list.
        let bound = match within {
            super::Within::Filter(filter) => {
                let run = Box::pin(crate::node_filter::bind(
                    &*tx,
                    home,
                    filter,
                    false,
                    flags.all_versions,
                ));
                match snapshot {
                    Some(snap) => crate::node_filter::memo::scoped_at(home, snap, run).await?,
                    None => run.await?,
                }
            }
            super::Within::Addresses(addresses) => {
                crate::node_filter::Bound::within(home, addresses.to_vec())
            }
        };
        let bind_ms = t_bind.elapsed().as_millis();
        let t_words = std::time::Instant::now();
        let rows = candidates::words(&tx, scope, query, flags.all_versions, &bound).await?;
        let words_ms = t_words.elapsed().as_millis();
        let named = rows.iter().any(|hit| hit.exact);
        if exact_only && !named {
            return Ok::<_, anyhow::Error>(None);
        }
        // The MCP reply gives no index counters, so it does not count them (ac:5za7xuyp).
        let (total, embedded) = match flags.lean {
            true => (0, 0),
            false => candidates::counts(&tx, scope, &bound).await?,
        };
        Ok(Some(DbPhase {
            canonical,
            position,
            bound,
            rows,
            named,
            total,
            embedded,
            bind_ms,
            words_ms,
        }))
    };

    let embed_fut = async {
        if exact_only {
            return Ok::<_, anyhow::Error>((None, "exact_match", 0u128));
        }
        let t_embed = std::time::Instant::now();
        let (vector, semantic) = match embedder {
            Some(embedder) => {
                let prompt = format!(
                    "Instruct: Given a product question, retrieve product requirements and acceptance criteria that answer it.\nQuery: {query}"
                );
                match embedder.embed_query(&prompt, QUERY_EMBED_TIMEOUT).await? {
                    Some(v) => (Some(embeddings::literal(&v)?), "ready"),
                    None => (None, "unavailable"),
                }
            }
            None => (None, "not_configured"),
        };
        Ok((vector, semantic, t_embed.elapsed().as_millis()))
    };

    let (db_res, embed_res) = tokio::join!(db_fut, embed_fut);
    let Some(db) = db_res? else {
        return Ok(None);
    };
    let (vector, mut semantic, embed_ms) = embed_res?;
    if semantic == "ready" && db.embedded < db.total {
        semantic = "pending";
    }
    let fused = rank::fuse(
        &tx,
        scope,
        query,
        limit,
        flags,
        &db.bound,
        db.rows,
        db.named,
        vector.as_deref(),
    )
    .await?;

    let rows = if fused.selected.is_empty() {
        vec![]
    } else {
        tx.query("SELECT s.canonical_id,k.kind,k.id,COALESCE(d.title,r.title),(CASE WHEN k.rev>=0 THEN v.document->'data' ELSE o.document->'data' END)::text,d.req,CASE WHEN k.rev>=0 THEN k.rev ELSE o.revision END,i.id,k.score,k.exact,k.item,
        k.rev>=0 AND o.revision IS DISTINCT FROM k.rev,
        k.rev>=0 AND NOT EXISTS(SELECT 1 FROM joppa.search_documents x WHERE x.workspace=k.workspace AND x.kind=k.kind AND x.local_id=k.id),
        CASE WHEN o.present THEN (COALESCE(o.signal,'{}'::jsonb)||COALESCE(o.rollup->'signal','{}'::jsonb))->>'tone' ELSE $2::text END,
        o.present IS NOT FALSE,k.n
      FROM ROWS FROM (jsonb_to_recordset($1::text::jsonb) AS (workspace text,kind text,id text,rev int,score double precision,exact boolean,item boolean)) WITH ORDINALITY AS k(workspace,kind,id,rev,score,exact,item,n)
      JOIN joppa.search_state s ON s.workspace=k.workspace
      LEFT JOIN joppa.search_documents d ON k.rev<0 AND d.workspace=k.workspace AND d.kind=k.kind AND d.local_id=k.id
      LEFT JOIN joppa.search_revisions r ON $3::boolean AND k.rev>=0 AND r.workspace=k.workspace AND r.address=k.kind||':'||k.id AND r.revision=k.rev
      LEFT JOIN joppa.objects o ON o.workspace=k.workspace AND o.address=k.kind||':'||k.id
      LEFT JOIN joppa.object_revisions v ON $3::boolean AND k.rev>=0 AND v.workspace=k.workspace AND v.address=k.kind||':'||k.id AND v.revision=k.rev
      LEFT JOIN joppa.object_aliases a ON a.workspace=k.workspace AND a.target=k.kind||':'||k.id
      JOIN joppa.item_ids i ON i.workspace=k.workspace AND i.kind=COALESCE(split_part(a.address,':',1),k.kind) AND i.local_id=COALESCE(split_part(a.address,':',2),k.id) AND i.namespace=s.reference_prefix
      ORDER BY k.n", &[&serde_json::to_string(&fused.selected)?, &crate::status_colors::ARCHIVED_TONE, &flags.all_versions]).await?
    };
    let length = if flags.lean { LEAN_EXCERPT } else { EXCERPT };
    let items = rows
        .iter()
        .map(|row| {
            let mut item = json!({
                "workspace": row.get::<_, String>(0),
                "kind": row.get::<_, String>(1),
                "id": row.get::<_, String>(2),
                "system_id": if row.get(10) { query.to_owned() } else { row.get::<_, String>(7) },
                "title": row.get::<_, String>(3),
                "excerpt": excerpt(row.get::<_, Option<String>>(4), length),
                "req": row.get::<_, Option<String>>(5),
                "revision": row.get::<_, Option<i32>>(6),
                "score": row.get::<_, f64>(8),
                "exact_id": row.get::<_, bool>(9),
                "historical": row.get::<_, bool>(11),
                "archived": row.get::<_, bool>(12),
            });
            // An archived object is no present node.
            if !row.get::<_, bool>(14) {
                item["present"] = json!(false);
            }
            // Only the MCP hit gives the status tone, for `fields` (ac:h0wbjo1a).
            if flags.lean {
                item["status"] = json!(row.get::<_, Option<String>>(13));
            }
            item
        })
        .collect::<Vec<_>>();
    let mut workspaces = vec![db.canonical.clone()];
    for ws in &scope[1..] {
        workspaces.push(tx.query_one(STATE, &[ws]).await?.get::<_, String>(0));
    }
    tx.commit().await?;
    // Recheck on the same connection in Read Committed mode: access may have been revoked while embedding.
    if !exact_only
        && embedder.is_some()
        && let Some(actor) = actor
    {
        for ws in scope {
            access::check(&**conn, ws, actor, false).await?;
        }
    }
    let total_ms = started.elapsed().as_millis();
    if total_ms >= 200 {
        eprintln!(
            "joppa: span search workspace={home} semantic={semantic} all_versions={} embed_ms={embed_ms} bind_ms={} words_ms={} nearest_ms={} total_ms={total_ms}",
            flags.all_versions, db.bind_ms, db.words_ms, fused.nearest_ms,
        );
    }
    Ok(Some(json!({
        "workspace": db.canonical,
        "position": db.position,
        "mode": if vector.is_some() && db.embedded > 0 { "hybrid" } else { "full_text" },
        "semantic_status": semantic,
        "indexed": db.total,
        "embedded": db.embedded,
        "all_versions": flags.all_versions,
        "all_workspaces": flags.all_workspaces,
        "workspaces": workspaces,
        "total": fused.total,
        "items": items,
        "next_cursor": fused.next_cursor,
    })))
}
