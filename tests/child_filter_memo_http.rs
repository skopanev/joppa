//! One read runs the SQL of each distinct child filter one time (`ac:fgnc3jb1`).
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

async fn save(w: &record_world::World, kind: &str, id: &str, parent: &str) -> Result<()> {
    let body = json!({"op":"save_object","kind":kind,"id":id,"revision":0,"parent":parent,
        "data":{"title":id,"owner":"owner"},"reason":"Fixture"});
    w.command(&w.bot, body).await?.map_err(anyhow::Error::msg)?;
    Ok(())
}

async fn calls(conn: &tokio_postgres::Client, pattern: &str) -> Result<i64> {
    let sql = "SELECT COALESCE(sum(calls),0)::bigint FROM pg_stat_statements WHERE query LIKE $1";
    Ok(conn.query_one(sql, &[&pattern]).await?.get(0))
}

fn addrs(reply: &Value) -> Vec<String> {
    let items = reply["items"].as_array().into_iter().flatten();
    items
        .filter_map(|i| i["address"].as_str().map(str::to_owned))
        .collect()
}

// ac:fgnc3jb1
// test:5tczxxaw
#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pg_stat_statements preloaded"]
async fn eight_tiers_with_one_child_filter_run_its_sql_one_time() -> Result<()> {
    let w = record_world::world(&[]).await?;
    save(&w, "ac", "ac1", "requirement:r").await?;
    save(&w, "ac", "ac2", "requirement:r").await?;
    save(&w, "test", "chk1", "ac:ac1").await?;
    let has = json!({"has_child":{"kind":"test"},"blocked":false});
    let no = json!({"no_child":{"kind":"test"},"blocked":false});
    let tiers = vec![
        has.clone(),
        has.clone(),
        has.clone(),
        has,
        no.clone(),
        no.clone(),
        no.clone(),
        no,
    ];
    let args = json!({"kind":"ac","tiers":tiers,"fields":["address"]});
    let conn = w.pool.get().await?;
    conn.execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements", &[])
        .await?;
    conn.execute("SELECT pg_stat_statements_reset()", &[])
        .await?;
    let reply = w
        .mcp(&w.bot, "joppa_objects", args)
        .await?
        .map_err(anyhow::Error::msg)?;
    assert_eq!(addrs(&reply), vec!["ac:ac1", "ac:a", "ac:ac2"]);
    let parents = calls(&conn, "SELECT DISTINCT %o.parent%FROM joppa.objects o%").await?;
    ensure!(parents == 1, "expected 1 parents query, got {parents}");
    let edges = calls(&conn, "WITH types AS (%depends_on%").await?;
    ensure!(
        edges <= 2,
        "expected the blocked nodes read at most 2 times, got {edges}"
    );
    Ok(())
}
