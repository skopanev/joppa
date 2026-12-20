//! History: the journal entries of a workspace, one entry for each recorded change. Each
//! entry is open until a member marks it processed. A planner reads the oldest open entry,
//! does the work and marks it with a reason and the nodes that the work created or changed.
//! A mark adds no journal entry, so History never grows from its own marks.
use super::*;

#[path = "store_history_filters.rs"]
mod filters;
#[path = "store_history_mark.rs"]
mod mark;
use filters::{bind_targets, scope};
pub use mark::mark_history;

/// The largest default History page.
pub const HISTORY_LIMIT: i64 = 25;
/// The largest page of History.
pub const HISTORY_MAX_LIMIT: i64 = 100;

/// Read one page of History. One read transaction gives the page, its items and the current
/// status of each object.
pub async fn read_history(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    args: &Value,
) -> Result<Value> {
    read(pool, workspace, actor, args, true).await
}

/// The MCP History read: the same page without the current status of each object, so it reads
/// no object signal (ac:pfewsd6m).
pub async fn read_history_lean(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    args: &Value,
) -> Result<Value> {
    read(pool, workspace, actor, args, false).await
}

async fn read(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    args: &Value,
    with_signals: bool,
) -> Result<Value> {
    let s = scope(args)?;
    let mut conn = pool.get().await?;
    let id = resolve_workspace(&**conn, workspace).await?;
    access::check(&**conn, &id, actor, false).await?;
    let conn = conn
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    let (public, position) = super::head(&*conn, &id).await?;
    let bound = bind_targets(&*conn, &id, &s).await?;
    // Oldest first continues after the cursor. Newest first continues before it.
    let (low, high) = match (s.cursor, s.newest) {
        (Some(p), false) => (s.after.max(p), i64::MAX),
        (Some(p), true) => (s.after, p - 1),
        (None, _) => (s.after, i64::MAX),
    };
    let order = if s.newest { "DESC" } else { "ASC" };
    let page = s.limit + 1;
    let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&id, &low, &high, &page];
    params.extend(bound.params());
    let open_join = if s.open {
        " LEFT JOIN joppa.history_marks m ON m.workspace=e.workspace AND m.position=e.position"
    } else {
        ""
    };
    let open_filter = if s.open {
        " AND m.position IS NULL"
    } else {
        ""
    };
    // Prevent PostgreSQL from walking the whole position index backward for narrow target or small under sets.
    let order_by = if bound.is_narrow() {
        format!("(e.position+0) {order}")
    } else {
        format!("e.position {order}")
    };
    let rows = conn
        .query(
            &format!(
                "WITH page AS (SELECT e.position FROM joppa.event_index e{open_join} WHERE e.workspace=$1 AND e.position>$2 AND e.position<=$3{open_filter} AND {} ORDER BY {order_by} LIMIT $4) SELECT e.position, e.recorded_at::text, e.actor, e.command::text, m.actor, m.marked_at::text, m.reason, m.nodes::text, e.alias, m.alias AS mark_alias FROM page p JOIN joppa.events e ON e.workspace=$1 AND e.position=p.position LEFT JOIN joppa.history_marks m ON m.workspace=e.workspace AND m.position=e.position ORDER BY e.position {order}",
                bound.clause(5)
            ),
            &params,
        )
        .await?;
    let next_item: Option<i64> = conn
        .query_opt(
            "SELECT e.position FROM joppa.event_index e WHERE e.workspace=$1 AND NOT EXISTS (SELECT 1 FROM joppa.history_marks m WHERE m.workspace=e.workspace AND m.position=e.position) ORDER BY e.position ASC LIMIT 1",
            &[&id],
        )
        .await?
        .map(|row| row.get(0));
    // `total` counts every entry of the read after `after`, also the entries before the cursor.
    let unfiltered = s.alias.is_none()
        && s.op.is_none()
        && s.kind.is_none()
        && s.target.is_none()
        && s.under.is_none();
    let total: i64 = if s.open && unfiltered {
        conn.query_one(
            "SELECT (SELECT count(*) FROM joppa.event_index WHERE workspace=$1 AND position>$2) - (SELECT count(*) FROM joppa.history_marks m WHERE m.workspace=$1 AND m.position>$2 AND EXISTS(SELECT 1 FROM joppa.event_index e WHERE e.workspace=m.workspace AND e.position=m.position))",
            &[&id, &s.after],
        )
        .await?
        .get(0)
    } else {
        let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&id, &s.after];
        params.extend(bound.params());
        let total_sql = if s.open {
            format!(
                "SELECT count(*) FROM joppa.event_index e LEFT JOIN joppa.history_marks m ON m.workspace=e.workspace AND m.position=e.position WHERE e.workspace=$1 AND e.position>$2 AND m.position IS NULL AND {}",
                bound.clause(3)
            )
        } else {
            format!(
                "SELECT count(*) FROM joppa.event_index e WHERE e.workspace=$1 AND e.position>$2 AND {}",
                bound.clause(3)
            )
        };
        conn.query_one(&total_sql, &params).await?.get(0)
    };
    let more = rows.len() as i64 > s.limit;
    let rows = &rows[..rows.len().min(s.limit as usize)];
    let mut items = super::history_items::items(&*conn, &id, rows).await?;
    // The current status of each object, with the stored rollup as on the board.
    let addresses: Vec<String> = items
        .iter()
        .filter_map(|item| item["address"].as_str().map(str::to_owned))
        .collect();
    let mut signals = std::collections::BTreeMap::<String, Value>::new();
    if with_signals {
        signals = conn
            .query(
                "SELECT address, (COALESCE(signal,'{}'::jsonb)||COALESCE(rollup->'signal','{}'::jsonb))::text FROM joppa.objects WHERE workspace=$1 AND address=ANY($2)",
                &[&id, &addresses],
            )
            .await?
            .iter()
            .map(|row| {
                let signal = serde_json::from_str(row.get(1))?;
                Ok((row.get(0), signal))
            })
            .collect::<Result<_>>()?;
    }
    conn.commit().await?;
    for (item, row) in items.iter_mut().zip(rows) {
        if with_signals {
            let signal = item["address"].as_str().and_then(|a| signals.get(a));
            item["signal"] = signal.cloned().unwrap_or(Value::Null);
        }
        match row.get::<_, Option<String>>(4) {
            Some(by) => {
                item["status"] = json!("processed");
                item["processed"] = json!({
                    "actor": by,
                    "at": row.get::<_, Option<String>>(5),
                    "reason": row.get::<_, Option<String>>(6),
                    "nodes": serde_json::from_str::<Value>(&row.get::<_, Option<String>>(7).unwrap_or_else(|| "[]".into()))?,
                });
                crate::actor_alias::put(&mut item["processed"], row.get(9));
            }
            None => item["status"] = json!("open"),
        }
    }
    let next_cursor = (more && !rows.is_empty())
        .then(|| format!("h{}", rows.last().map(|r| r.get::<_, i64>(0)).unwrap_or(0)));
    Ok(json!({
        "workspace": public,
        "position": position,
        "items": items,
        "total": total,
        "next_item": next_item,
        "next_cursor": next_cursor,
        "open": s.open,
        "order": if s.newest { "newest" } else { "oldest" },
        "after": s.after,
        "limit": s.limit,
    }))
}

#[cfg(test)]
use filters::page_limit;
#[cfg(test)]
use mark::parse_mark;

#[cfg(test)]
#[path = "store_history_tests.rs"]
mod tests;
