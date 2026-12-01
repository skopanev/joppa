//! Postgres tests for joppa.field_changes backfill, rebuild, and index plan (ac:atl6jufo).
#[path = "common/pg_plan.rs"]
mod pg_plan;
use anyhow::{Context, Result, ensure};
use joppa::node_counts::Aggregate;
use joppa::node_filter::{NodeFilter, bind};
use joppa::store;
use serde_json::{Value, json};
use std::time::Duration;

const BACKFILL_WS: &str = "INSERT INTO joppa.field_changes(workspace,address,field,at)
    SELECT r.workspace,r.address,k.key,max(r.at)
    FROM (
        SELECT workspace,address,revision,at,data,
            lag(data) OVER (PARTITION BY workspace,address ORDER BY revision) AS previous
        FROM (
            SELECT workspace,address,revision,(document->>'at')::timestamptz AS at,
                CASE WHEN jsonb_typeof(document->'data')='object' THEN document->'data' ELSE '{}'::jsonb END AS data
            FROM joppa.object_revisions
            WHERE workspace=$1 AND document->>'at' ~ '^\\d{4}-\\d{2}-\\d{2}[T ]'
        ) d
    ) r
    CROSS JOIN LATERAL (
        SELECT jsonb_object_keys(r.data) UNION SELECT jsonb_object_keys(COALESCE(r.previous,'{}'::jsonb))
    ) k(key)
    WHERE (r.previous IS NOT NULL OR r.revision=1)
        AND r.data->k.key IS DISTINCT FROM r.previous->k.key
    GROUP BY r.workspace,r.address,k.key";

async fn exec(pool: &pg_plan::Pool, ws: &str, cmd: Value) -> Result<()> {
    let req = uuid::Uuid::new_v4().to_string();
    store::execute_remote_input(pool, ws, "owner", &req, &cmd).await?;
    Ok(())
}

async fn rows_of(pool: &pg_plan::Pool, ws: &str) -> Result<Vec<(String, String, String)>> {
    let sql =
        "SELECT address, field, to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
        FROM joppa.field_changes WHERE workspace=$1 ORDER BY address, field";
    let rows = pool.get().await?.query(sql, &[&ws]).await?;
    Ok(rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

async fn setup_ws(pool: &pg_plan::Pool) -> Result<String> {
    let ws = pg_plan::workspace(pool, "fchg").await?;
    let tree = store::tree_schema(pool, &ws, "owner", None).await?;
    let types = json!({
        "doc":{"title":"Doc","role":"document","status":"none","root":true,"parents":[]},
        "note":{"title":"Note","role":"document","status":"none","root":true,"parents":[],"inbox":true},
        "task":{"title":"Task","role":"task","status":"none","root":true,"parents":[]}
    });
    exec(pool, &ws, json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"types":types,"reason":"Schema"})).await?;
    Ok(ws)
}

include!("field_changes_postgres/part01.rs");
include!("field_changes_postgres/part02.rs");
