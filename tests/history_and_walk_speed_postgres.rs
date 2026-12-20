//! Postgres integration tests for speed pass 4:
//! - `ac:7ybbfkt6`: `joppa.event_index` trigger sync, idempotent migration, index plans, broad
//!   `under` (>64 addresses), totals, pages, and `purge_workspace` cleanup.
//! - `ac:kz1ucbbu`: `Index Only Scan` parent walk and shared `bind` cache across `list`,
//!   `count`, and `group_by`.
use anyhow::{Context, Result, ensure};
use joppa::store::{self, BatchOperation};
use serde_json::{Value, json};

#[path = "history_and_walk_speed_postgres/walk_cache.rs"]
mod walk_cache;

pub(crate) async fn db() -> Result<deadpool_postgres::Pool> {
    static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    let pool = store::pool(&std::env::var("JOPPA_TEST_DATABASE_URL")?)?;
    let name: String = pool
        .get()
        .await?
        .query_one("SELECT current_database()", &[])
        .await?
        .get(0);
    ensure!(name.starts_with("joppa_test"), "isolated test DB required");
    MIGRATED
        .get_or_try_init(|| async { store::migrate(&pool).await })
        .await?;
    Ok(pool)
}

pub(crate) async fn exec(pool: &deadpool_postgres::Pool, ws: &str, cmd: Value) -> Result<Value> {
    store::execute_input(pool, ws, "owner", &uuid::Uuid::new_v4().to_string(), &cmd).await
}

pub(crate) fn op(command: Value) -> BatchOperation {
    BatchOperation {
        reference: None,
        command,
    }
}

pub(crate) async fn plan_lines(
    conn: &mut deadpool_postgres::Object,
    sql: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Result<String> {
    let tx = conn.build_transaction().read_only(true).start().await?;
    tx.batch_execute("SET LOCAL enable_seqscan = off").await?;
    let rows = tx.query(&format!("EXPLAIN {sql}"), params).await?;
    tx.commit().await?;
    Ok(rows
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>()
        .join("\n"))
}

// ac:7ybbfkt6
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn event_index_serves_history_pages_totals_and_broad_under_with_index_scans() -> Result<()> {
    let pool = db().await?;
    let ws = format!("evidx-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"EvIdx"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;
    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["domain"] =
        json!({"title":"Domains","role":"group","status":"children","root":true,"parents":[]});
    types["requirement"]["parents"] = json!(["domain"]);
    types["requirement"]["root"] = json!(false);
    types["ac"]["references"] = json!({});
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Tree","types":types}),
    )
    .await?;

    // Seed domain -> requirement -> 70 ACs (> NARROW_UNDER=64) so `under` takes the broad path.
    let mut seed = vec![
        op(
            json!({"op":"save_object","kind":"domain","id":"d_root","revision":0,"parent":null,"data":{"title":"Root","owner":"owner"},"reason":"Seed"}),
        ),
        op(
            json!({"op":"save_object","kind":"requirement","id":"r_sub","revision":0,"parent":"domain:d_root","data":{"title":"Req","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
    ];
    for i in 0..70 {
        seed.push(op(json!({"op":"save_object","kind":"ac","id":format!("a{i}"),"revision":0,"parent":"requirement:r_sub","data":{"title":format!("AC {i}"),"owner":"owner","body":"B"},"reason":"Seed"})));
    }
    store::execute_batch(&pool, &ws, "owner", "seed-70", &seed).await?;
    let alias_cmd = json!({"op":"note","target":"ac:a0","id":"n-alias","text":"Checked"});
    joppa::actor_alias::scope(
        Some("planner1".into()),
        store::execute_remote_input(
            &pool,
            &ws,
            "bot",
            &uuid::Uuid::new_v4().to_string(),
            &alias_cmd,
        ),
    )
    .await?;
    store::mark_history(
        &pool,
        &ws,
        "owner",
        &json!({"position":1,"reason":"Seen","nodes":[]}),
    )
    .await?;

    // Insert 3,000 direct events (including same-kind and cross-kind aliases) to test trigger sync.
    let mut conn = pool.get().await?;
    let base: i64 = conn
        .query_one(
            "SELECT max(position) FROM joppa.events WHERE workspace=$1",
            &[&ws],
        )
        .await?
        .get(0);
    conn.execute(
        "INSERT INTO joppa.events(workspace,position,request_id,actor,alias,command)
         SELECT $1, $2 + g, 'fill-' || g, 'bot', CASE WHEN g % 50 = 0 THEN 'planner1' END,
                CASE
                    WHEN g = 1 THEN '{\"op\":\"save_object\",\"kind\":\"ac\",\"id\":\"a_old\"}'::jsonb
                    WHEN g = 2 THEN '{\"op\":\"save_object\",\"kind\":\"legacy_ac\",\"id\":\"x1\"}'::jsonb
                    ELSE jsonb_build_object('op','note','target','domain:other_' || g,'id','n' || g,'text','f')
                END
         FROM generate_series(1::bigint, 3000::bigint) g",
        &[&ws, &base],
    )
    .await?;
    conn.execute(
        "INSERT INTO joppa.object_aliases(workspace,address,target) VALUES
         ($1,'ac:a_old','ac:a0'),($1,'legacy_ac:x1','ac:a1')",
        &[&ws],
    )
    .await?;
    // Repeat migrate must be idempotent and keep exact event_index count.
    store::migrate(&pool).await?;
    let ev_cnt: i64 = conn
        .query_one(
            "SELECT count(*) FROM joppa.events WHERE workspace=$1",
            &[&ws],
        )
        .await?
        .get(0);
    let idx_cnt: i64 = conn
        .query_one(
            "SELECT count(*) FROM joppa.event_index WHERE workspace=$1",
            &[&ws],
        )
        .await?
        .get(0);
    ensure!(
        ev_cnt == idx_cnt,
        "event_index mismatch: {idx_cnt} vs {ev_cnt}"
    );

    conn.batch_execute("ANALYZE joppa.event_index, joppa.events, joppa.object_aliases")
        .await?;
    for (sql, idx) in [
        (
            "SELECT count(*) FROM joppa.event_index e WHERE e.workspace=$1 AND e.position>0 AND e.op='save_object'",
            "event_index_op",
        ),
        (
            "SELECT count(*) FROM joppa.event_index e WHERE e.workspace=$1 AND e.position>0 AND e.alias='planner1'",
            "event_index_alias",
        ),
        (
            "SELECT count(*) FROM joppa.event_index e WHERE e.workspace=$1 AND e.position>0 AND e.raw_address IS NOT NULL AND e.raw_address=ANY(ARRAY['ac:a0','ac:a_old'])",
            "event_index_address",
        ),
        (
            "SELECT count(*) FROM joppa.event_index e WHERE e.workspace=$1 AND e.position>0 AND e.raw_kind='ac'",
            "event_index_kind",
        ),
    ] {
        let p = plan_lines(&mut conn, sql, &[&ws]).await?;
        ensure!(
            p.contains(idx) && !p.contains("Seq Scan on event_index"),
            "expected {idx}: {p}"
        );
    }
    let page_sql = "WITH page AS (SELECT e.position FROM joppa.event_index e WHERE e.workspace=$1 AND e.position>0 AND e.raw_kind='ac' ORDER BY e.position DESC LIMIT 26) SELECT e.position, e.command::text FROM page p JOIN joppa.events e ON e.workspace=$1 AND e.position=p.position ORDER BY e.position DESC";
    let p_page = plan_lines(&mut conn, page_sql, &[&ws]).await?;
    ensure!(
        p_page.contains("event_index_kind")
            && p_page.contains("events_workspace_position_key")
            && !p_page.contains("Seq Scan on events"),
        "{p_page}"
    );

    // Exact totals and pagination across target, broad under (>64 nodes), kind (with cross-kind alias), alias, op, and open.
    let by_t0 = store::read_history_lean(&pool, &ws, "bot", &json!({"target":"ac:a0"})).await?;
    ensure!(by_t0["total"] == 3, "a0 = save + note + a_old: {by_t0}");
    let by_t1 = store::read_history_lean(&pool, &ws, "bot", &json!({"target":"ac:a1"})).await?;
    ensure!(by_t1["total"] == 2, "a1 = save + legacy_ac:x1: {by_t1}");
    let under1 = store::read_history_lean(
        &pool,
        &ws,
        "bot",
        &json!({"under":"domain:d_root","order":"newest","limit":25}),
    )
    .await?;
    ensure!(
        under1["total"] == 75
            && under1["items"].as_array().map(Vec::len) == Some(25)
            && under1["next_cursor"].is_string(),
        "broad under page 1: {under1}"
    );
    let cur = under1["next_cursor"].as_str().context("cursor")?;
    let under2 = store::read_history_lean(
        &pool,
        &ws,
        "bot",
        &json!({"under":"domain:d_root","order":"newest","limit":25,"cursor":cur}),
    )
    .await?;
    ensure!(
        under2["total"] == 75 && under2["items"].as_array().map(Vec::len) == Some(25),
        "broad under page 2: {under2}"
    );
    let by_kind = store::read_history_lean(&pool, &ws, "bot", &json!({"kind":"ac"})).await?;
    ensure!(
        by_kind["total"] == 73,
        "70 saves + 1 note + 2 aliases: {by_kind}"
    );
    let by_alias =
        store::read_history_lean(&pool, &ws, "bot", &json!({"by_alias":"planner1"})).await?;
    ensure!(by_alias["total"] == 61, "1 + 60 filler: {by_alias}");
    let by_op = store::read_history_lean(&pool, &ws, "bot", &json!({"op":"note"})).await?;
    ensure!(by_op["total"] == 2999, "1 + 2998 filler notes: {by_op}");
    let open = store::read_history_lean(&pool, &ws, "bot", &json!({"open":true})).await?;
    ensure!(open["total"] == ev_cnt - 1, "open count: {open}");

    conn.execute("SELECT joppa.purge_workspace($1)", &[&ws])
        .await?;
    let left: i64 = conn
        .query_one(
            "SELECT count(*) FROM joppa.event_index WHERE workspace=$1",
            &[&ws],
        )
        .await?
        .get(0);
    ensure!(left == 0, "purge_workspace left {left} event_index rows");
    Ok(())
}
