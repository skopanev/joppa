//! A walk below a parent expands only the types that can be an ancestor of the read types,
//! and a list read runs the dependency facts one time.
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

const A: &str = "tests/walk.rs > a";

async fn cmd(w: &record_world::World, token: &str, body: Value) -> Result<()> {
    w.command(token, body).await?.map_err(anyhow::Error::msg)?;
    Ok(())
}

async fn put_type(w: &record_world::World, kind: &str, rule: Value) -> Result<()> {
    let tree = joppa::store::tree_schema(&w.pool, &w.ws, "owner", None).await?;
    let body = json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],
        "reason":"Add a type","put_types":{kind: rule}});
    cmd(w, &w.owner, body).await
}

fn save(kind: &str, id: &str, parent: &str) -> Value {
    json!({"op":"save_object","kind":kind,"id":id,"revision":0,"parent":parent,
        "data":{"title":format!("Item {id}"),"owner":"owner"},"reason":"Fixture"})
}

/// requirement:r holds ac:a with a test and task:t1, and ac:b with task:t2. ac:b depends on
/// ac:a, which has no passing test, so ac:b is blocked. memo:m, of a type with parents `*`,
/// sits under task:t1.
async fn fixture() -> Result<record_world::World> {
    let w = record_world::world(&[A]).await?;
    let task = json!({"title":"Tasks","role":"task","status":"none","parents":["ac"]});
    put_type(&w, "task", task).await?;
    let memo = json!({"title":"Memos","role":"document","status":"none","parents":["*"]});
    put_type(&w, "memo", memo).await?;
    let mut b = save("ac", "b", "requirement:r");
    b["relations"] = json!({"depends_on":{"edges":[{"to":"ac:a"}]}});
    for body in [
        b,
        save("task", "t1", "ac:a"),
        save("task", "t2", "ac:b"),
        save("memo", "m", "task:t1"),
    ] {
        cmd(&w, &w.bot, body).await?;
    }
    Ok(w)
}

async fn addresses(w: &record_world::World, args: Value) -> Result<Vec<String>> {
    let reply = w.mcp(&w.bot, "joppa_objects", args).await?;
    let reply = reply.map_err(anyhow::Error::msg)?;
    let items = reply["items"].as_array().into_iter().flatten();
    Ok(items
        .filter_map(|i| i["address"].as_str().map(str::to_owned))
        .collect())
}

// ac:sdrzwwcx
// test:5mmqfh9y
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn a_walk_with_types_gives_the_same_nodes_as_a_full_walk() -> Result<()> {
    let w = fixture().await?;
    let below = |kind: Value| json!({"kind":kind,"parent":"requirement:r","depth":4});
    for (kind, expected) in [
        (json!("ac"), vec!["ac:a", "ac:b"]),
        (json!("task"), vec!["task:t1", "task:t2"]),
        (
            json!(["ac", "task"]),
            vec!["ac:a", "ac:b", "task:t1", "task:t2"],
        ),
        // The parents rule `*` of memo expands each type, so the walk finds memo:m at depth 3.
        (json!("memo"), vec!["memo:m"]),
    ] {
        let got = addresses(&w, below(kind.clone())).await?;
        ensure!(got == expected, "{kind}: {got:?}");
    }
    let mut top = json!({"kind":"task","depth":3});
    ensure!(addresses(&w, top.clone()).await? == ["task:t1", "task:t2"]);
    top["depth"] = json!(2);
    ensure!(addresses(&w, top).await?.is_empty());
    // A list of parents: depth 1 below requirement:r and ac:b gives only task:t2.
    let list = json!({"kind":"task","parent":["requirement:r","ac:b"],"depth":1});
    ensure!(addresses(&w, list).await? == ["task:t2"]);
    Ok(())
}

// ac:t2pw86jy
// test:0ybjl8hu
#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pg_stat_statements preloaded"]
async fn a_list_with_blocked_and_the_blocked_field_reads_the_facts_one_time() -> Result<()> {
    let w = fixture().await?;
    let conn = w.pool.get().await?;
    conn.execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements", &[])
        .await?;
    conn.execute("SELECT pg_stat_statements_reset()", &[])
        .await?;
    let args = json!({"kind":"ac","parent":"requirement:r","depth":4,"blocked":false,
        "fields":["address","blocked"]});
    let reply = w.mcp(&w.bot, "joppa_objects", args).await?;
    let reply = reply.map_err(anyhow::Error::msg)?;
    ensure!(
        reply["items"] == json!([{"address":"ac:a","blocked":false}]),
        "{reply}"
    );
    let sql = "SELECT COALESCE(sum(calls),0)::bigint FROM pg_stat_statements
        WHERE query LIKE 'WITH types AS%'";
    let calls: i64 = conn.query_one(sql, &[]).await?.get(0);
    ensure!(calls == 1, "the facts SQL ran {calls} times");
    let blocked = json!({"kind":"ac","parent":"requirement:r","depth":4,"blocked":true});
    ensure!(addresses(&w, blocked).await? == ["ac:b"]);
    Ok(())
}
