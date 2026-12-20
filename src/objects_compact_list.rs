//! The lean list of requirement:read-contract: the present objects that the node filters
//! keep, or the roots without a filter, in address order. A `status` with the archived tone
//! also keeps the current archived objects. Each row gives only the address,
//! the title and the status tone, with no item ID, process or priority lookup. `total`
//! counts every matching object. The reply gives the workspace and the journal position of
//! its snapshot. The tone is the one that the last write stored in the row: the rollup
//! tone, else the signal tone. One query reads it, so a status rule shows here too.
use super::*;

pub async fn compact_list(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    filter: &crate::node_filter::NodeFilter,
    limit: usize,
    cursor: Option<&str>,
    all_versions: bool,
) -> Result<Value> {
    ensure!(
        cursor.is_none_or(|c| c
            .split_once(':')
            .is_some_and(|(kind, id)| !kind.is_empty() && !id.is_empty() && !id.contains(':'))),
        "invalid object cursor; start again without cursor"
    );
    let started = std::time::Instant::now();
    let (mut conn, workspace) = authorized(pool, workspace, actor).await?;
    // One snapshot: the journal position belongs to the rows of this page.
    let conn = conn
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    let head = conn
        .query_one(
            "SELECT b.position,COALESCE(b.state->>'workspace_id',b.workspace),b.xmin::text||':'||COALESCE(v.version,0) FROM joppa.board_cache b LEFT JOIN joppa.state_versions v ON v.workspace=b.workspace WHERE b.workspace=$1",
            &[&workspace],
        )
        .await?;
    let snapshot = format!("{}:{}", head.get::<_, i64>(0), head.get::<_, String>(2));
    // A status list with the archived tone or all_versions also keeps the current archived nodes.
    let archived = all_versions || filter.archived();
    let mut mark = std::time::Instant::now();
    let bound = crate::node_filter::memo::scoped_at(
        &workspace,
        snapshot,
        Box::pin(crate::node_filter::bind(
            &*conn, &workspace, filter, true, archived,
        )),
    )
    .await?;
    let bind_ms = mark.elapsed().as_millis();
    let query = format!(
        "SELECT o.address,o.title,{tone} AS tone,p.total,o.document->'data'->>'assignee' AS assignee,o.present
        FROM (SELECT x.address,x.total FROM (SELECT o.address,count(*) OVER() AS total FROM joppa.objects o
            WHERE o.workspace=$1 AND (o.present OR $12) AND {clause}) x
            WHERE x.address>$10 ORDER BY x.address LIMIT $11) p
        JOIN joppa.objects o ON o.workspace=$1 AND o.address=p.address
        ORDER BY o.address",
        tone = crate::node_filter::TONE,
        clause = bound.clause(2),
    );
    let cursor = cursor.unwrap_or("");
    let limit = (limit + 1) as i64;
    let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&workspace];
    params.extend(bound.params());
    params.extend([
        &cursor as &(dyn tokio_postgres::types::ToSql + Sync),
        &limit,
        &archived,
    ]);
    mark = std::time::Instant::now();
    let rows = conn.query(&query, &params).await?;
    let query_ms = mark.elapsed().as_millis();
    let limit = (limit - 1) as usize;
    let total: i64 = rows.first().map_or(0, |r| r.get(3));
    let mut items: Vec<Value> = rows
        .iter()
        .take(limit)
        .map(|r| {
            let mut item =
                json!({"address": r.get::<_, String>(0), "title": r.get::<_, String>(1)});
            if let Some(tone) = r.get::<_, Option<String>>(2).filter(|t| !t.is_empty()) {
                item["status"] = json!(tone);
            }
            // Who holds the work, so a lane needs no detail read.
            if let Some(assignee) = r.get::<_, Option<String>>(4).filter(|a| !a.is_empty()) {
                item["assignee"] = json!(assignee);
            }
            if !r.get::<_, bool>(5) {
                item["present"] = json!(false);
            }
            item
        })
        .collect();
    // A dimension value of the data filter gives each item its tone for that combination.
    mark = std::time::Instant::now();
    if let Some(key) = &bound.combination {
        let set: fn(&mut Value, &str) = |item, tone| item["status"] = json!(tone);
        super::dimensions::read_tones(&*conn, &workspace, key, &mut items, set).await?;
    }
    let tones_ms = mark.elapsed().as_millis();
    let mut reply = json!({"workspace": head.get::<_, String>(1), "position": head.get::<_, i64>(0), "total": total});
    if rows.len() > limit {
        reply["next_cursor"] = items.last().map_or(Value::Null, |i| i["address"].clone());
    }
    reply["items"] = Value::Array(std::mem::take(&mut items));
    // The read-only transaction ends here, so no ROLLBACK runs later on drop.
    conn.commit().await?;
    log_span(
        &workspace,
        bind_ms,
        query_ms,
        tones_ms,
        started.elapsed().as_millis(),
    );
    Ok(reply)
}

fn log_span(workspace: &str, bind_ms: u128, query_ms: u128, tones_ms: u128, total_ms: u128) {
    if total_ms >= 500 {
        eprintln!(
            "joppa: span objects mode=compact workspace={workspace} bind_ms={bind_ms} query_ms={query_ms} tones_ms={tones_ms} total_ms={total_ms}"
        );
    }
}
