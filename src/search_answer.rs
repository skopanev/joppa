//! The reply of one search: the counts, the word and exact matches, the nearest vectors, their
//! fusion and the page of results, in one repeatable-read transaction.
use super::*;

/// The public name, search position and read snapshot key of a workspace.
const STATE: &str = "SELECT COALESCE((SELECT canonical_id FROM joppa.search_state WHERE workspace=$1),(SELECT state->>'workspace_id' FROM joppa.board_cache WHERE workspace=$1),$1), COALESCE((SELECT position FROM joppa.search_state WHERE workspace=$1),0), (SELECT b.position::text||':'||b.xmin::text||':'||COALESCE(v.version,0) FROM joppa.board_cache b LEFT JOIN joppa.state_versions v ON v.workspace=b.workspace WHERE b.workspace=$1)";

/// The reply of one search. With semantic_status exact_match, only an exact match answers:
/// without one the reply is None.
pub(super) async fn answer(
    pool: &Pool,
    actor: Option<&str>,
    scope: &[String],
    (query, within, limit, flags): (&str, super::Within<'_>, i64, Flags),
    vector: Option<String>,
    mut semantic: &'static str,
    embed_ms: u128,
) -> Result<Option<Value>> {
    let started = std::time::Instant::now();
    let home = &scope[0];
    let mut conn = pool.get().await?;
    let tx = conn
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .start()
        .await?;
    // Recheck after network I/O: access may have been revoked while embedding.
    for ws in scope.iter().filter(|_| actor.is_some()) {
        access::check(&*tx, ws, actor.unwrap_or_default(), false).await?;
    }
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
    let bind_ms = started.elapsed().as_millis();
    type Key = (String, String, String, i32);
    let mut scores = BTreeMap::<Key, f64>::new();
    let mut titles = BTreeMap::<Key, String>::new();
    // (exact ID or address, matched by item ID): a kept item ID is reported as queried.
    let mut exact = BTreeMap::<Key, (bool, bool)>::new();
    let t_words = std::time::Instant::now();
    let rows = candidates::words(&tx, scope, query, flags.all_versions, &bound).await?;
    let words_ms = t_words.elapsed().as_millis();
    let named = rows.iter().any(|hit| hit.exact);
    if semantic == "exact_match" && !named {
        return Ok(None);
    }
    // The MCP reply gives no index counters, so it does not count them (ac:5za7xuyp).
    let (total, embedded) = match flags.lean {
        true => (0, 0),
        false => candidates::counts(&tx, scope, &bound).await?,
    };
    if semantic == "ready" && embedded < total {
        semantic = "pending";
    }
    let mut archived = std::collections::HashSet::<(String, String)>::new();
    for (rank, hit) in rows.into_iter().enumerate() {
        if hit.present == Some(false) {
            archived.insert((
                hit.workspace.clone(),
                format!("{}:{}", hit.kind, hit.local_id),
            ));
        }
        let key: Key = (hit.workspace, hit.kind, hit.local_id, hit.rev);
        scores.insert(
            key.clone(),
            if hit.exact {
                1.0
            } else {
                1.0 / (61.0 + rank as f64)
            },
        );
        titles.insert(key.clone(), hit.title);
        exact.insert(key, (hit.exact, hit.item));
    }
    let t_nearest = std::time::Instant::now();
    let mut vector_only = std::collections::BTreeSet::<(String, String)>::new();
    if let Some(vector) = &vector {
        let rows = candidates::nearest(&tx, scope, vector, &bound).await?;
        for (rank, row) in rows.iter().enumerate() {
            let key: Key = (row.get(0), row.get(1), row.get(2), row.get(3));
            if flags.all_versions && !scores.contains_key(&key) {
                vector_only.insert((key.0.clone(), format!("{}:{}", key.1, key.2)));
            }
            *scores.entry(key).or_default() += 1.0 / (61.0 + rank as f64);
        }
    }
    let nearest_ms = t_nearest.elapsed().as_millis();
    // Word candidates carry their titles directly. Fetch titles only for vector-only candidates.
    if !named && query.trim().chars().count() >= 3 && !scores.is_empty() {
        let missing: Vec<Value> = scores
            .keys()
            .filter(|k| !titles.contains_key(*k))
            .map(|(w, k, id, rev)| json!({"workspace": w, "kind": k, "id": id, "rev": rev}))
            .collect();
        if !missing.is_empty() {
            for row in
                candidates::titles(&tx, &json!(missing).to_string(), flags.all_versions).await?
            {
                let key: Key = (row.get(0), row.get(1), row.get(2), row.get(3));
                titles.insert(key, row.get(4));
            }
        }
        for (key, score) in &mut scores {
            if let Some(title) = titles.get(key) {
                *score += candidates::title_boost(title, query);
            }
        }
    }
    // An archived object ranks below a live one of the same score. Word hits carry presence
    // already, so check `objects.present` only for vector-only hits.
    if flags.all_versions && !vector_only.is_empty() {
        let (spaces, addresses): (Vec<&str>, Vec<&str>) = vector_only
            .iter()
            .map(|(w, a)| (w.as_str(), a.as_str()))
            .unzip();
        let sql = "SELECT o.workspace,o.address FROM unnest($1::text[],$2::text[]) k(workspace,address) JOIN joppa.objects o ON o.workspace=k.workspace AND o.address=k.address WHERE NOT o.present";
        for row in tx.query(sql, &[&spaces, &addresses]).await? {
            archived.insert((row.get(0), row.get(1)));
        }
    }
    let mut ranked: Vec<(Key, f64, bool)> = scores
        .into_iter()
        .map(|(key, score)| {
            let gone = !archived.is_empty()
                && archived.contains(&(key.0.clone(), format!("{}:{}", key.1, key.2)));
            (key, score, gone)
        })
        .collect();
    // A copied item ID or an address names its object: the reply gives only the exact matches.
    if ranked
        .iter()
        .any(|(key, _, _)| exact.get(key).is_some_and(|e| e.0))
    {
        ranked.retain(|(key, _, _)| exact.get(key).is_some_and(|e| e.0));
    }
    ranked.sort_unstable_by(|a, b| {
        (b.1.total_cmp(&a.1))
            .then(a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    let ranked_total = ranked.len();
    let next_cursor = (flags.offset + (limit as usize) < ranked_total)
        .then(|| (flags.offset + limit as usize).to_string());
    let selected = ranked
        .into_iter()
        .skip(flags.offset)
        .take(limit as usize)
        .map(|(key, score, _)| {
            let (is_exact, item) = exact.get(&key).copied().unwrap_or_default();
            let (workspace, kind, id, rev) = key;
            json!({"workspace":workspace,"kind":kind,"id":id,"rev":rev,"score":score,"exact":is_exact,"item":item})
        })
        .collect::<Vec<_>>();
    let rows = tx.query("SELECT s.canonical_id,k.kind,k.id,COALESCE(d.title,r.title),(CASE WHEN k.rev>=0 THEN v.document->'data' ELSE o.document->'data' END)::text,d.req,CASE WHEN k.rev>=0 THEN k.rev ELSE o.revision END,i.id,k.score,k.exact,k.item,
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
      ORDER BY k.n", &[&serde_json::to_string(&selected)?, &crate::status_colors::ARCHIVED_TONE, &flags.all_versions]).await?;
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
    let mut workspaces = vec![];
    for ws in scope {
        workspaces.push(tx.query_one(STATE, &[ws]).await?.get::<_, String>(0));
    }
    tx.commit().await?;
    let total_ms = embed_ms + started.elapsed().as_millis();
    if total_ms >= 200 {
        eprintln!(
            "joppa: span search workspace={home} semantic={semantic} all_versions={} embed_ms={embed_ms} bind_ms={bind_ms} words_ms={words_ms} nearest_ms={nearest_ms} total_ms={total_ms}",
            flags.all_versions,
        );
    }
    Ok(Some(json!({
        "workspace": canonical,
        "position": position,
        "mode": if vector.is_some() && embedded > 0 { "hybrid" } else { "full_text" },
        "semantic_status": semantic,
        "indexed": total,
        "embedded": embedded,
        "all_versions": flags.all_versions,
        "all_workspaces": flags.all_workspaces,
        "workspaces": workspaces,
        "total": ranked_total,
        "items": items,
        "next_cursor": next_cursor,
    })))
}
