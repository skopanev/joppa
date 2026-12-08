//! Black-box MCP and HTTP tests for `has_parent`, `no_parent` and the group_by keys
//! `parent.data.<field>` and `ancestor:<kind>` (`ac:0kxvvtql` and `ac:sdu3g7o7`).
#[path = "common/record_world.rs"]
mod record_world;

#[path = "parent_filter_http/part01.rs"]
mod part01;
#[path = "parent_filter_http/part02.rs"]
mod part02;

use anyhow::Result;
use serde_json::{Value, json};

pub(crate) async fn cmd(w: &record_world::World, token: &str, body: Value) -> Result<()> {
    w.command(token, body).await?.map_err(anyhow::Error::msg)?;
    Ok(())
}

pub(crate) async fn mcp_ok(w: &record_world::World, tool: &str, args: Value) -> Result<Value> {
    w.mcp(&w.bot, tool, args).await?.map_err(anyhow::Error::msg)
}

/// requirement:r holds ac1 (to_implement) and ac2 (done). requirement:r2 holds ac3
/// (to_implement). Tasks: t1 (to_implement) and t3 (done) under ac1, t2 (to_implement) under
/// ac2, and t4 (to_implement) under ac3 through its older alias legacy_ac:ac3.
pub(crate) async fn fixture() -> Result<record_world::World> {
    let w = record_world::world(&[]).await?;
    let tree = joppa::store::tree_schema(&w.pool, &w.ws, "owner", None).await?;
    let task = json!({"title":"Tasks","role":"task","status":"none","parents":["ac"],
        "fields":{"stage":{"type":"enum","values":["to_implement","done"]}}});
    cmd(
        &w,
        &w.owner,
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],
        "reason":"Add task type","put_types":{"task":task}}),
    )
    .await?;
    cmd(
        &w,
        &w.bot,
        json!({"op":"archive_object","target":"ac:a","revision":1,"reason":"Clean default ac"}),
    )
    .await?;
    let save = |kind: &str, id: &str, parent: &str, stage: &str| {
        json!({"op":"save_object","kind":kind,"id":id,"revision":0,"parent":parent,
            "data":{"title":format!("Item {id}"),"owner":"owner","stage":stage},"reason":"Fixture"})
    };
    cmd(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"requirement","id":"r2","revision":0,
        "parent":null,"data":{"title":"Second","owner":"owner","body":"Rule"},"reason":"Fixture"}),
    )
    .await?;
    for (id, parent, stage) in [
        ("ac1", "requirement:r", "to_implement"),
        ("ac2", "requirement:r", "done"),
        ("ac3", "requirement:r2", "to_implement"),
    ] {
        cmd(&w, &w.bot, save("ac", id, parent, stage)).await?;
    }
    for (id, parent, stage) in [
        ("t1", "ac:ac1", "to_implement"),
        ("t2", "ac:ac2", "to_implement"),
        ("t3", "ac:ac1", "done"),
        ("t4", "ac:ac3", "to_implement"),
    ] {
        cmd(&w, &w.bot, save("task", id, parent, stage)).await?;
    }
    let conn = w.pool.get().await?;
    conn.execute("SELECT joppa.register_item($1,'legacy_ac','ac3')", &[&w.ws])
        .await?;
    let alias = "INSERT INTO joppa.object_aliases(workspace,address,target) VALUES ($1,'legacy_ac:ac3','ac:ac3')";
    conn.execute(alias, &[&w.ws]).await?;
    let moved =
        "UPDATE joppa.objects SET parent='legacy_ac:ac3' WHERE workspace=$1 AND address='task:t4'";
    conn.execute(moved, &[&w.ws]).await?;
    Ok(w)
}

pub(crate) fn addrs(reply: &Value) -> Vec<String> {
    let items = reply["items"].as_array().into_iter().flatten();
    let mut out: Vec<String> = items
        .filter_map(|i| {
            i["address"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| Some(format!("{}:{}", i["kind"].as_str()?, i["id"].as_str()?)))
        })
        .collect();
    out.sort();
    out
}
