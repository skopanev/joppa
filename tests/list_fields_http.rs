//! Regression tests for `fields` on MCP and HTTP object lists combining `relations` with
//! `LIST_DETAIL_FIELDS` (`comments_count`, `files_count`, `comments_latest`).
#[path = "common/read_key.rs"]
mod read_key;
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use joppa::{commands::Command as Operation, store};
use read_key::{Auth, call};
use record_world::World;
use serde_json::{Value, json};

async fn mcp_call(w: &World, arguments: Value) -> Result<Value> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "joppa_objects", "arguments": arguments}
    });
    let (code, reply) = call(
        &w.http,
        &w.root,
        "POST",
        "/mcp",
        &[Auth::Bearer(&w.bot)],
        Some(&body),
    )
    .await?;
    ensure!(code == 200, "MCP status {code}: {reply}");
    ensure!(reply["result"]["isError"] != true, "MCP error: {reply}");
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .expect("MCP text");
    Ok(serde_json::from_str(text)?)
}

async fn http_get(w: &World, query: &str) -> Result<Value> {
    let path = format!("/api/workspaces/{}/objects?{query}", w.ws);
    let (code, body) = call(
        &w.http,
        &w.root,
        "GET",
        &path,
        &[Auth::Bearer(&w.bot)],
        None,
    )
    .await?;
    ensure!(code == 200, "GET {path}: {code} {body}");
    Ok(body)
}

fn find_item<'a>(reply: &'a Value, address: &str) -> &'a Value {
    reply["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|i| i["address"] == address)
        .expect("expected item address")
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn list_fields_with_counts_and_comments_keep_relations_on_mcp_and_http() -> Result<()> {
    let w = record_world::world(&[]).await?;
    for (req_id, cmd) in [
        (
            "req-1",
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Req 1","owner":"owner","body":"Scope"},"reason":"Init"}),
        ),
        (
            "ac-2",
            json!({"op":"save_object","kind":"ac","id":"a2","revision":0,"parent":"requirement:r1","data":{"title":"AC 2","owner":"owner","body":"Second"},"reason":"Init"}),
        ),
        (
            "ac-1",
            json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"AC 1","owner":"owner","body":"First"},"relations":{"depends_on":{"edges":[{"to":"ac:a2"}]},"related":{"edges":[{"to":"ac:a2"}]}},"reason":"Init"}),
        ),
        (
            "note-1",
            json!({"op":"note","target":"ac:a1","id":"c1","text":"Review note"}),
        ),
    ] {
        let op: Operation = serde_json::from_value(cmd)?;
        store::execute(&w.pool, &w.ws, "owner", req_id, &op).await?;
    }

    // 1. MCP list with parent, depth 1, and fields combining relations with counts and comments.
    let mcp = mcp_call(
        &w,
        json!({
            "workspace": w.ws,
            "parent": "requirement:r1",
            "depth": 1,
            "fields": ["relations", "revision", "comments_count", "files_count", "comments_latest"]
        }),
    )
    .await?;
    let a1 = find_item(&mcp, "ac:a1");
    let a2 = find_item(&mcp, "ac:a2");
    ensure!(
        a1["revision"] == 1
            && a1["comments_count"] == 1
            && a1["files_count"] == 0
            && a1["comments_latest"][0]["id"] == "c1"
            && a1["relations"]["depends_on"]["edges"][0]["to"] == "ac:a2"
            && a1["relations"]["related"]["edges"][0]["to"] == "ac:a2",
        "MCP a1 mismatch: {a1}"
    );
    ensure!(
        a2["revision"] == 1
            && a2["comments_count"] == 0
            && a2["files_count"] == 0
            && a2["relations"] == json!({}),
        "MCP a2 mismatch: {a2}"
    );

    // 2. HTTP list with the exact same parent, depth 1, and fields.
    let http = http_get(
        &w,
        "parent=requirement:r1&depth=1&fields=relations,revision,comments_count,files_count,comments_latest",
    )
    .await?;
    let h1 = find_item(&http, "ac:a1");
    let h2 = find_item(&http, "ac:a2");
    ensure!(
        h1["revision"] == 1
            && h1["comments_count"] == 1
            && h1["files_count"] == 0
            && h1["comments_latest"][0]["id"] == "c1"
            && h1["relations"]["depends_on"]["edges"][0]["to"] == "ac:a2"
            && h1["relations"]["related"]["edges"][0]["to"] == "ac:a2",
        "HTTP a1 mismatch: {h1}"
    );
    ensure!(
        h2["revision"] == 1
            && h2["comments_count"] == 0
            && h2["files_count"] == 0
            && h2["relations"] == json!({}),
        "HTTP a2 mismatch: {h2}"
    );

    // 3. Single-address MCP read with fields keeps full detail relations and counts.
    let one = mcp_call(
        &w,
        json!({
            "workspace": w.ws,
            "address": "ac:a1",
            "fields": ["relations", "revision", "comments_count"]
        }),
    )
    .await?;
    ensure!(
        one["revision"] == 1
            && one["comments_count"] == 1
            && one["relations"]["depends_on"]["edges"][0]["to"] == "ac:a2",
        "MCP single read mismatch: {one}"
    );
    Ok(())
}
