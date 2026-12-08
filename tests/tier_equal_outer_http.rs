//! A tier whose conditions equal the conditions of the read matches in memory with no SQL
//! (`ac:sk4ir3x3`).
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

async fn save(w: &record_world::World, id: &str, extra: Value) -> Result<()> {
    let mut data = json!({"title":id,"owner":"owner"});
    for (k, v) in extra.as_object().into_iter().flatten() {
        data[k] = v.clone();
    }
    let body = json!({"op":"save_object","kind":"ac","id":id,"revision":0,
        "parent":"requirement:r","data":data,"reason":"Fixture"});
    w.command(&w.bot, body).await?.map_err(anyhow::Error::msg)?;
    Ok(())
}

async fn calls(c: &tokio_postgres::Client, pattern: &str) -> Result<i64> {
    let sql = "SELECT COALESCE(sum(calls),0)::bigint FROM pg_stat_statements WHERE query LIKE $1";
    Ok(c.query_one(sql, &[&pattern]).await?.get(0))
}

// ac:sk4ir3x3
// test:9dooiyly
#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pg_stat_statements preloaded"]
async fn tiers_that_repeat_the_read_conditions_run_no_sql() -> Result<()> {
    let w = record_world::world(&[]).await?;
    save(&w, "ac1", json!({"stage":"to_decide","tags":["urgent"]})).await?;
    save(&w, "ac2", json!({"stage":"to_decide","tags":["stale"]})).await?;
    save(&w, "ac3", json!({"stage":"to_decide"})).await?;
    save(&w, "ac4", json!({"stage":"done","tags":["urgent"]})).await?;
    let stage = json!({"stage":"to_decide"});
    let tiers = json!([{"kind":"ac","data":stage,"data_any":{"tags":["urgent"]}},
        {"kind":"ac","data":stage,"parent":"requirement:r","depth":4}]);
    let args = json!({"kind":"ac","data":stage,"tiers":tiers,"fields":["address"]});
    let conn = w.pool.get().await?;
    conn.execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements", &[])
        .await?;
    conn.execute("SELECT pg_stat_statements_reset()", &[])
        .await?;
    let reply = w.mcp(&w.bot, "joppa_objects", args).await?;
    let reply = reply.map_err(anyhow::Error::msg)?;
    let items = reply["items"].as_array().into_iter().flatten();
    let got: Vec<&str> = items.filter_map(|i| i["address"].as_str()).collect();
    assert_eq!(got, ["ac:ac1", "ac:ac2", "ac:ac3"]);
    let outer = calls(
        &conn,
        "%o.present AND ($2::text IS NULL AND $3::text[] IS NULL)%",
    )
    .await?;
    ensure!(
        outer == 1,
        "expected 1 read of the outer filters, got {outer}"
    );
    let bound = "%o.present AND (o.workspace=$2 AND o.address=ANY($3::text[])) AND%";
    let tiers = calls(&conn, bound).await?;
    ensure!(tiers == 0, "expected no tier SQL, got {tiers}");
    Ok(())
}
