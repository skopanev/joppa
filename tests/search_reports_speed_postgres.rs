//! Postgres integration tests for migration 093 and query/report speedups:
//! - `ac:hnn1gsxa`: split exact search branches, `search_revisions_title_trgm`,
//!   `search_documents_local_id`, and `group_by ancestor:<kind>` CTE.
//! - `ac:4xxb6886`: dimension-aware two-pass `test_results` pruning, exact details `unnest` join,
//!   and `objects_dimensions_delta` reuse matching a full `backfill_board` rebuild.
use anyhow::{Result, ensure};
use joppa::store;
use serde_json::{Value, json};

#[path = "search_reports_speed_postgres/part01.rs"]
mod part01;
#[path = "search_reports_speed_postgres/part02.rs"]
mod part02;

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

pub(crate) async fn read_proj(pool: &deadpool_postgres::Pool, ws: &str) -> Result<Vec<Value>> {
    let sql = "SELECT address, test_status::text, rollup::text, dims::text, dim_tones::text FROM joppa.objects WHERE workspace=$1 ORDER BY address";
    let rows = pool.get().await?.query(sql, &[&ws]).await?;
    Ok(rows
        .iter()
        .map(|r| {
            let s = |i| r.get::<_, Option<String>>(i);
            json!([r.get::<_, String>(0), s(1), s(2), s(3), s(4)])
        })
        .collect())
}
