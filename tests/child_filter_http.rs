//! Black-box MCP and HTTP tests for `has_child` and `no_child` node filters (`ac:codvz5n7`).
#[path = "common/record_world.rs"]
mod record_world;

#[path = "child_filter_http/part01.rs"]
mod part01;
#[path = "child_filter_http/part02.rs"]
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

pub(crate) async fn fixture() -> Result<record_world::World> {
    let w = record_world::world(&[]).await?;
    let tree = joppa::store::tree_schema(&w.pool, &w.ws, "owner", None).await?;
    cmd(
        &w,
        &w.owner,
        json!({
            "op": "set_tree_schema",
            "revision": tree["schema"]["revision"],
            "reason": "Add task type with stage",
            "put_relations": {"related": {"title": "Related"}},
            "put_types": {
                "task": {
                    "title": "Tasks",
                    "role": "task",
                    "status": "none",
                    "parents": ["ac"],
                    "fields": {"stage": {"type": "enum", "values": ["todo", "in_progress", "done"]}}
                }
            }
        }),
    )
    .await?;
    cmd(
        &w,
        &w.bot,
        json!({"op":"archive_object","target":"ac:a","revision":1,"reason":"Clean default ac"}),
    )
    .await?;
    cmd(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"requirement","id":"r2","revision":0,"parent":null,"data":{"title":"Second req","owner":"owner","body":"Rule"},"reason":"Fixture"}),
    )
    .await?;
    for (id, parent, title) in [
        ("ac1", "requirement:r", "Alpha criterion unclaimed"),
        ("ac2", "requirement:r", "Alpha criterion archived task"),
        ("ac3", "requirement:r", "Alpha criterion todo task"),
        ("ac4", "requirement:r2", "Alpha criterion active aliased"),
    ] {
        cmd(
            &w,
            &w.bot,
            json!({"op":"save_object","kind":"ac","id":id,"revision":0,"parent":parent,"data":{"title":title,"owner":"owner"},"relations":{"related":{"edges":[{"to":parent}]}},"reason":"Fixture"}),
        )
        .await?;
    }
    for (id, parent, stage) in [
        ("t2", "ac:ac2", "in_progress"),
        ("t3", "ac:ac3", "todo"),
        ("t4", "ac:ac4", "in_progress"),
    ] {
        cmd(
            &w,
            &w.bot,
            json!({"op":"save_object","kind":"task","id":id,"revision":0,"parent":parent,"data":{"title":id,"owner":"owner","stage":stage},"reason":"Fixture"}),
        )
        .await?;
    }
    cmd(
        &w,
        &w.bot,
        json!({"op":"archive_object","target":"task:t2","revision":1,"reason":"Archive old task"}),
    )
    .await?;
    cmd(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"test","id":"chk3","revision":0,"parent":"ac:ac3","data":{"title":"Check ac3","owner":"owner"},"reason":"Fixture"}),
    )
    .await?;
    let conn = w.pool.get().await?;
    conn.execute("SELECT joppa.register_item($1,'legacy_ac','ac4')", &[&w.ws])
        .await?;
    conn.execute(
        "INSERT INTO joppa.object_aliases(workspace,address,target) VALUES ($1,'legacy_ac:ac4','ac:ac4')",
        &[&w.ws],
    )
    .await?;
    conn.execute(
        "UPDATE joppa.objects SET parent='legacy_ac:ac4' WHERE workspace=$1 AND address='task:t4'",
        &[&w.ws],
    )
    .await?;
    Ok(w)
}

pub(crate) fn addrs(reply: &Value) -> Vec<String> {
    reply["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            i["address"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| Some(format!("{}:{}", i["kind"].as_str()?, i["id"].as_str()?)))
        })
        .collect()
}
