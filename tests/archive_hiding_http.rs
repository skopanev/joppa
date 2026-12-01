//! Black-box MCP and HTTP tests for archive hiding in address and relation reads.
#[path = "common/record_world.rs"]
mod record_world;
#[path = "common/relations_world.rs"]
mod relations_world;
use anyhow::{Context, Result, ensure};
use record_world::World;
use relations_world::{declare, msg, saved, schema, stored};
use serde_json::{Value, json};

async fn http_get(w: &World, query: &[(&str, &str)]) -> Result<(u16, String)> {
    let url = format!("{}/api/workspaces/{}/objects", w.root, w.ws);
    let reply = w
        .http
        .get(url)
        .bearer_auth(&w.bot)
        .query(query)
        .send()
        .await?;
    Ok((reply.status().as_u16(), reply.text().await?))
}

async fn http_json(w: &World, query: &[(&str, &str)]) -> Result<Value> {
    let (code, text) = http_get(w, query).await?;
    ensure!(code == 200, "GET {query:?}: {code} {text}");
    Ok(serde_json::from_str(&text)?)
}

async fn archive(w: &World, address: &str) -> Result<()> {
    let rev = stored(w, address).await?.0;
    let cmd = json!({"op":"archive_object","target":address,"revision":rev,"reason":"Archive"});
    w.command(&w.owner, cmd).await?.map_err(msg)?;
    Ok(())
}

fn item_addrs(page: &Value) -> Vec<String> {
    let mut out: Vec<String> = page["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["address"].as_str().map(str::to_owned))
        .collect();
    out.sort();
    out
}

fn edge_targets(item: &Value, key: &str) -> Vec<String> {
    item["relations"][key]["edges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["to"].as_str().map(str::to_owned))
        .collect()
}

include!("archive_hiding_http/part01.rs");
include!("archive_hiding_http/part02.rs");
