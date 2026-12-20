//! Postgres integration tests for `node_filter` bind fast paths and `all_versions` FTS speedups.
use anyhow::{Result, ensure};
use joppa::node_filter::NodeFilter;
use joppa::store;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[path = "bind_and_search_speed_postgres/part01.rs"]
mod part01;
#[path = "bind_and_search_speed_postgres/part02.rs"]
mod part02;
#[path = "bind_and_search_speed_postgres/part03.rs"]
mod part03;
#[path = "bind_and_search_speed_postgres/part04.rs"]
mod part04;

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

pub(crate) async fn save(
    pool: &deadpool_postgres::Pool,
    ws: &str,
    (kind, id, rev): (&str, &str, u64),
    parent: Option<&str>,
    data: Value,
) -> Result<()> {
    let op = json!({"op":"save_object","kind":kind,"id":id,"revision":rev,"parent":parent,"data":data,"reason":"Seed"});
    exec(pool, ws, op).await?;
    Ok(())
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

pub(crate) async fn plan_generic(
    conn: &mut deadpool_postgres::Object,
    prepare_sql: &str,
    execute_sql: &str,
) -> Result<String> {
    let tx = conn.build_transaction().read_only(true).start().await?;
    tx.batch_execute(
        "SET LOCAL enable_seqscan = off; SET LOCAL plan_cache_mode = force_generic_plan",
    )
    .await?;
    tx.batch_execute(&format!("PREPARE p_gen AS {prepare_sql}"))
        .await?;
    let rows = tx
        .query(&format!("EXPLAIN EXECUTE p_gen{execute_sql}"), &[])
        .await?;
    tx.batch_execute("DEALLOCATE p_gen").await?;
    tx.commit().await?;
    Ok(rows
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>()
        .join("\n"))
}

pub(crate) async fn list_addrs(
    pool: &deadpool_postgres::Pool,
    ws: &str,
    filter: &Value,
    archived: bool,
) -> Result<BTreeSet<String>> {
    let f = NodeFilter::parse(filter)?;
    let out = store::compact_list(pool, ws, "bot", &f, 100, None, archived).await?;
    Ok(out["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["address"].as_str().map(str::to_owned))
        .collect())
}

pub(crate) async fn seed_bind_workspace(pool: &deadpool_postgres::Pool, ws: &str) -> Result<()> {
    exec(pool, ws, json!({"op":"workspace","title":"BindSpeed"})).await?;
    store::enroll_service(pool, ws, "owner", "bot", "agent").await?;
    let tree = store::tree_schema(pool, ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["domain"] =
        json!({"title":"Domains","role":"group","status":"children","root":true,"parents":[]});
    types["requirement"]["parents"] = json!(["domain"]);
    types["requirement"]["root"] = json!(false);
    types["requirement"]["fields"] =
        json!({"stage":{"type":"enum","values":["todo","done"],"from":"children"}});
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] = json!({
        "stage":{"type":"enum","values":["todo","done"],"from":"own"},
        "tags":{"type":"list","from":"own"}
    });
    let op = json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Bind","types":types});
    exec(pool, ws, op).await?;
    let rows: [(&str, &str, Option<&str>, Value); 7] = [
        ("domain", "d1", None, json!({"title":"D1","owner":"owner"})),
        (
            "requirement",
            "r1",
            Some("domain:d1"),
            json!({"title":"R1","owner":"owner","body":"B"}),
        ),
        (
            "requirement",
            "r2",
            Some("domain:d1"),
            json!({"title":"R2","owner":"owner","body":"B"}),
        ),
        (
            "ac",
            "a1",
            Some("requirement:r1"),
            json!({"title":"A1","owner":"owner","body":"B","assignee":"owner","stage":"done","tags":["x"]}),
        ),
        (
            "ac",
            "a2",
            Some("requirement:r1"),
            json!({"title":"A2","owner":"owner","body":"B","stage":"done"}),
        ),
        (
            "ac",
            "a3",
            Some("requirement:r2"),
            json!({"title":"A3","owner":"owner","body":"B","assignee":"","stage":"todo"}),
        ),
        (
            "test",
            "t1",
            Some("ac:a1"),
            json!({"title":"tests/b.rs > t1","owner":"owner"}),
        ),
    ];
    for (k, id, p, d) in rows {
        save(pool, ws, (k, id, 0), p, d).await?;
    }
    exec(
        pool,
        ws,
        json!({"op":"note","target":"ac:a2","id":"rev-1","text":"Check"}),
    )
    .await?;
    exec(
        pool,
        ws,
        json!({"op":"archive_object","target":"ac:a3","revision":1,"reason":"Done"}),
    )
    .await?;
    Ok(())
}
