//! One read finds the assigned nodes and walks each parent list one time, and the shared
//! address query reads only the types of the read (`ac:38kxlehl`).
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

async fn save(w: &record_world::World, kind: &str, id: &str, parent: &str) -> Result<()> {
    let mut data = json!({"title":id,"owner":"owner"});
    if id == "ac2" {
        data["assignee"] = json!("alex");
    }
    let body = json!({"op":"save_object","kind":kind,"id":id,"revision":0,"parent":parent,
        "data":data,"reason":"Fixture"});
    w.command(&w.bot, body).await?.map_err(anyhow::Error::msg)?;
    Ok(())
}

/// The calls and the rows of the statements that match `pattern`.
async fn stats(c: &tokio_postgres::Client, pattern: &str) -> Result<(i64, i64)> {
    let sql = "SELECT COALESCE(sum(calls),0)::bigint, COALESCE(sum(rows),0)::bigint
        FROM pg_stat_statements WHERE query LIKE $1";
    let row = c.query_one(sql, &[&pattern]).await?;
    Ok((row.get(0), row.get(1)))
}

async fn read(
    w: &record_world::World,
    c: &tokio_postgres::Client,
    args: Value,
) -> Result<Vec<String>> {
    c.execute("SELECT pg_stat_statements_reset()", &[]).await?;
    let reply = w.mcp(&w.bot, "joppa_objects", args).await?;
    let reply = reply.map_err(anyhow::Error::msg)?;
    let items = reply["items"].as_array().into_iter().flatten();
    Ok(items
        .filter_map(|i| i["address"].as_str().map(str::to_owned))
        .collect())
}

// ac:38kxlehl
// test:xizs5f4m
#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pg_stat_statements preloaded"]
async fn assignee_walk_and_shared_query_run_once_and_stay_in_the_read_types() -> Result<()> {
    let w = record_world::world(&[]).await?;
    save(&w, "ac", "ac1", "requirement:r").await?;
    save(&w, "ac", "ac2", "requirement:r").await?;
    save(&w, "test", "chk1", "ac:ac1").await?;
    let conn = w.pool.get().await?;
    conn.execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements", &[])
        .await?;
    // 4 tiers walk the same 2 parents. ac:ac2 has an assignee, so assignee "" drops it.
    let scope = json!({"parent":["requirement:r","ac:ac1"],"depth":4});
    let mut has = scope.clone();
    has["has_child"] = json!({"kind":"test"});
    let tiers = vec![has.clone(), has, scope.clone(), scope];
    let args = json!({"kind":"ac","assignee":"","tiers":tiers,"fields":["address"]});
    assert_eq!(read(&w, &conn, args).await?, vec!["ac:ac1", "ac:a"]);
    let (walks, _) = stats(&conn, "WITH RECURSIVE node(address) AS (%unnest%").await?;
    ensure!(
        walks == 1,
        "expected 1 walk of the parent list, got {walks}"
    );
    let (assigned, rows) = stats(&conn, "%o.present AND (o.document->$2->>$3)>$4").await?;
    ensure!(
        assigned == 1 && rows == 1,
        "expected 1 assigned query of 1 row, got {assigned} {rows}"
    );
    // A list of assignees runs the shared query, which reads only the 3 criteria.
    let args = json!({"kind":"ac","assignee":["","alex"],"fields":["address"]});
    assert_eq!(
        read(&w, &conn, args).await?,
        vec!["ac:a", "ac:ac1", "ac:ac2"]
    );
    let (keeps, rows) = stats(&conn, "%IS NULL OR o.kind=ANY($2::text[]))%").await?;
    ensure!(
        keeps == 1 && rows == 3,
        "expected 1 shared query of 3 rows, got {keeps} {rows}"
    );
    Ok(())
}
