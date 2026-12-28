//! Regression tests for fast Settings access checks (zero full workspace loads) and
//! HTTP `GET /objects` `fields` projection across multi-address, list, and single reads.
#[path = "common/read_key.rs"]
mod read_key;
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use joppa::{commands::Command as Operation, probe, store};
use read_key::{Auth, call};
use record_world::World;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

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

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn settings_key_and_role_checks_skip_full_state_loads() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let digest = "a".repeat(64);
    // Create a solo workspace to test the last-human guard with zero full workspace loads.
    let solo = format!("solo-{}", uuid::Uuid::new_v4().simple());
    let create: Operation = serde_json::from_value(json!({"op":"workspace","title":"Solo"}))?;
    store::execute(&w.pool, &solo, "owner", "create-solo", &create).await?;
    let before = probe::STATE_LOADS.load(Ordering::SeqCst);

    let r_empty = store::read_key(&w.pool, &w.ws, "owner").await?;
    ensure!(r_empty["active"] == false, "read_key empty: {r_empty}");
    store::set_read_key(&w.pool, &w.ws, "owner", &digest).await?;
    let r_active = store::read_key(&w.pool, &w.ws, "owner").await?;
    ensure!(r_active["active"] == true, "read_key active: {r_active}");

    let w_empty = store::write_key(&w.pool, &w.ws, "owner").await?;
    ensure!(w_empty["active"] == false, "write_key empty: {w_empty}");
    store::set_write_key(&w.pool, &w.ws, "owner", &digest).await?;
    let w_active = store::write_key(&w.pool, &w.ws, "owner").await?;
    ensure!(w_active["active"] == true, "write_key active: {w_active}");

    store::require_human(&w.pool, &w.ws, "owner").await?;
    store::grant_email_role(&w.pool, &w.ws, "owner", "reader@example.com", "viewer").await?;
    store::revoke_email(&w.pool, &w.ws, "owner", "reader@example.com").await?;

    // Non-human member is refused without loading the full workspace.
    ensure!(store::read_key(&w.pool, &w.ws, "bot").await.is_err());
    ensure!(store::require_human(&w.pool, &w.ws, "bot").await.is_err());

    // Removing the last human member is refused without loading the full workspace.
    let err = store::remove_member(&w.pool, &solo, "owner", "owner")
        .await
        .unwrap_err()
        .to_string();
    ensure!(
        err.contains("the last human member cannot be removed"),
        "unexpected error: {err}"
    );

    let after = probe::STATE_LOADS.load(Ordering::SeqCst);
    ensure!(
        after == before,
        "Settings access checks loaded full workspace state {} times",
        after - before
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn http_objects_fields_projects_multi_address_list_and_single_reads() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let tree = store::tree_schema(&w.pool, &w.ws, "owner", None).await?;
    let rev = tree["current_revision"].as_u64().unwrap_or(0);
    let schema: Operation = serde_json::from_value(json!({
        "op": "set_tree_schema",
        "revision": rev,
        "types": {
            "requirement": {"title": "Requirement", "role": "requirement", "root": true, "parents": [], "status": "children", "fields": {}},
            "ac": {"title": "AC", "role": "ac", "parents": ["requirement"], "status": "children", "fields": {}},
            "task": {"title": "Task", "role": "task", "parents": ["ac"], "status": "none", "done": {"stage": "done"}, "fields": {
                "stage": {"type": "enum", "values": ["todo", "done"]},
                "tags": {"type": "list"}
            }}
        },
        "reason": "Typed fields for HTTP fields test"
    }))?;
    store::execute(&w.pool, &w.ws, "owner", "schema-1", &schema).await?;
    for (req_id, cmd) in [
        (
            "req-1",
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Req 1","owner":"owner","body":"Rule"},"reason":"Init"}),
        ),
        (
            "ac-1",
            json!({"op":"save_object","kind":"ac","id":"ac1","revision":0,"parent":"requirement:r1","data":{"title":"AC 1","owner":"owner"},"reason":"Init"}),
        ),
        (
            "task-b",
            json!({"op":"save_object","kind":"task","id":"tb","revision":0,"parent":"ac:ac1","data":{"title":"Task B","owner":"owner","stage":"done","tags":["core"]},"reason":"Init"}),
        ),
        (
            "task-a",
            json!({"op":"save_object","kind":"task","id":"ta","revision":0,"parent":"ac:ac1","data":{"title":"Task A","owner":"owner","stage":"todo","tags":["edge"]},"relations":{"depends_on":{"edges":[{"to":"task:tb"}]}},"reason":"Init"}),
        ),
    ] {
        let op: Operation = serde_json::from_value(cmd)?;
        store::execute(&w.pool, &w.ws, "owner", req_id, &op).await?;
    }

    // 1. Multi-address HTTP read projects data, revision, parent, relations, status, archived, and typed fields.
    let many = http_get(
        &w,
        "address=task:ta,task:tb&fields=data,signal,archived,revision,parent,relations,status,stage,data.stage,tags",
    )
    .await?;
    let ta = &many["items"][0];
    let tb = &many["items"][1];
    ensure!(
        ta["address"] == "task:ta"
            && ta["data"]["stage"] == "todo"
            && ta["stage"] == "todo"
            && ta["data.stage"] == "todo"
            && ta["tags"] == json!(["edge"])
            && ta["revision"] == 1
            && ta["parent"] == "ac:ac1"
            && ta["archived"] == false
            && ta["relations"]["depends_on"]["edges"][0]["to"] == "task:tb"
            && ta["signal"].is_object()
            && ta["status"] == ta["signal"]["tone"],
        "unexpected task:ta in many: {ta}"
    );
    ensure!(
        tb["address"] == "task:tb"
            && tb["data"]["stage"] == "done"
            && tb["stage"] == "done"
            && tb["tags"] == json!(["core"]),
        "unexpected task:tb in many: {tb}"
    );

    // 2. Single-address HTTP read with fields must not insert `"items": null`.
    let one = http_get(&w, "address=task:ta&fields=title").await?;
    ensure!(
        one.get("items").is_none(),
        "single read leaked items: {one}"
    );

    // 3. List HTTP read with fields projects status, bare typed fields, and dotted data paths.
    let list = http_get(
        &w,
        "parent=ac:ac1&fields=title,status,stage,data.stage,tags",
    )
    .await?;
    let items = list["items"].as_array().expect("list items");
    ensure!(items.len() == 2, "expected 2 tasks: {list}");
    let list_ta = items
        .iter()
        .find(|i| i["address"] == "task:ta")
        .expect("ta");
    ensure!(
        list_ta["title"] == "Task A"
            && list_ta["stage"] == "todo"
            && list_ta["data.stage"] == "todo"
            && list_ta["tags"] == json!(["edge"])
            && list_ta.get("status").is_some(),
        "unexpected list item: {list_ta}"
    );
    Ok(())
}
