//! Integration tests for `POST /api/workspaces/{workspace}/batch` and `X-Joppa-Alias` on HTTP
//! write routes (`/commands` and `/batch`).
#[path = "common/read_key.rs"]
mod read_key;
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use joppa::{commands::Command as Operation, store};
use read_key::{Auth, call, session};
use serde_json::{Value, json};

async fn post_batch(
    w: &record_world::World,
    token: &str,
    alias: Option<&str>,
    body: Value,
) -> Result<(u16, Value)> {
    let url = format!("{}/api/workspaces/{}/batch", w.root, w.ws);
    let mut req = w.http.post(url).bearer_auth(token).json(&body);
    if let Some(a) = alias {
        req = req.header("X-Joppa-Alias", a);
    }
    let res = req.send().await?;
    let code = res.status().as_u16();
    let payload: Value = res.json().await?;
    Ok((code, payload))
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn http_batch_runs_atomically_with_refs_defaults_alias_replay_and_rollback() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let tree = store::tree_schema(&w.pool, &w.ws, "owner", None).await?;
    let rev = tree["current_revision"].as_u64().unwrap_or(0);
    let schema: Operation = serde_json::from_value(json!({
        "op": "set_tree_schema",
        "revision": rev,
        "types": {
            "source": {"title": "Source", "role": "document", "root": true, "source": true, "parents": ["source"], "status": "none", "fields": {}},
            "requirement": {"title": "Requirement", "role": "requirement", "root": true, "parents": [], "status": "children", "fields": {}},
            "ac": {"title": "AC", "role": "ac", "parents": ["requirement"], "status": "children", "fields": {}, "references": {"sources": {"title": "Sources", "target": "source", "multiple": true, "required": false}}}
        },
        "reason": "Schema for HTTP batch test"
    }))?;
    store::execute(&w.pool, &w.ws, "owner", "schema-batch", &schema).await?;
    for (req_id, cmd) in [
        (
            "req-1",
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Req 1","owner":"owner","body":"Rule"},"reason":"Init"}),
        ),
        (
            "ac-1",
            json!({"op":"save_object","kind":"ac","id":"ac1","revision":0,"parent":"requirement:r1","data":{"title":"AC 1","owner":"owner","body":"Check"},"reason":"Init"}),
        ),
    ] {
        let op: Operation = serde_json::from_value(cmd)?;
        store::execute(&w.pool, &w.ws, "owner", req_id, &op).await?;
    }

    // 1. Atomic batch: create source (auto-ID) + link to AC via $ref + note, with X-Joppa-Alias.
    let body = json!({
        "request_id": "batch-ok-1",
        "defaults": {"reason": "Link API source", "data": {"owner": "owner"}},
        "operations": [
            {"ref": "s1", "command": {"op": "save_object", "kind": "source", "revision": 0, "parent": null, "data": {"title": "API doc", "body": "GET /v1/check"}}},
            {"command": {"op": "save_object", "kind": "ac", "id": "ac:ac1", "revision": 1, "data": {"sources": [{"$ref": "s1/address"}]}}},
            {"command": {"op": "note", "target": "ac:ac1", "id": "n-batch-1", "text": "Linked source"}}
        ]
    });
    let (code, reply) = post_batch(&w, &w.bot, Some("pub-node"), body.clone()).await?;
    ensure!(
        code == 200 && reply["replayed"] == false,
        "batch ok: {code} {reply}"
    );
    let results = reply["results"].as_array().expect("results");
    ensure!(results.len() == 3, "expected 3 results: {reply}");
    let src_addr = results[0]["object"]["address"]
        .as_str()
        .expect("source address");
    ensure!(src_addr.starts_with("source:"), "addr: {src_addr}");

    // Verify replay returns identical IDs with replayed: true and creates no duplicate.
    let (r_code, replayed) = post_batch(&w, &w.bot, Some("pub-node"), body).await?;
    ensure!(
        r_code == 200
            && replayed["replayed"] == true
            && replayed["results"][0]["object"]["address"] == src_addr,
        "replay: {r_code} {replayed}"
    );

    // Verify alias was persisted in history and source linked on AC.
    let hist = store::read_history(
        &w.pool,
        &w.ws,
        "owner",
        &json!({"target": "ac:ac1", "order": "newest", "limit": 5}),
    )
    .await?;
    ensure!(
        hist["items"][0]["alias"] == "pub-node",
        "history alias: {hist}"
    );
    let ac = store::read_objects(
        &w.pool,
        &w.ws,
        "owner",
        &store::ObjectScope {
            address: Some("ac:ac1"),
            ..Default::default()
        },
    )
    .await?;
    ensure!(
        ac["document"]["data"]["sources"] == json!([src_addr]),
        "ac sources: {ac}"
    );

    // 2. Stale revision on op 2 rolls back op 1 completely and leaves no receipt.
    let stale_body = json!({
        "request_id": "batch-rollback-1",
        "operations": [
            {"command": {"op": "save_object", "kind": "source", "id": "rolled-back", "revision": 0, "parent": null, "data": {"title": "Never saved", "body": "X", "owner": "owner"}, "reason": "Try"}},
            {"command": {"op": "save_object", "kind": "ac", "id": "ac:ac1", "revision": 1, "data": {"title": "Stale"}, "reason": "Stale"}}
        ]
    });
    let (s_code, s_err) = post_batch(&w, &w.bot, None, stale_body).await?;
    ensure!(
        s_code == 409
            && s_err["error"]
                .as_str()
                .is_some_and(|m| m.contains("stale object revision")),
        "expected stale 409: {s_code} {s_err}"
    );
    let gone = store::read_objects(
        &w.pool,
        &w.ws,
        "owner",
        &store::ObjectScope {
            address: Some("source:rolled-back"),
            ..Default::default()
        },
    )
    .await;
    ensure!(gone.is_err(), "op 1 must be rolled back");

    // 3. X-Joppa-Alias also persists on single POST /commands.
    let cmd_url = format!("{}/api/workspaces/{}/commands", w.root, w.ws);
    let cmd_res = w
        .http
        .post(cmd_url)
        .bearer_auth(&w.bot)
        .header("X-Joppa-Alias", "cmd-node")
        .json(&json!({"request_id": "cmd-alias-1", "command": {"op": "note", "target": "ac:ac1", "id": "n-cmd-1", "text": "Single cmd"}}))
        .send()
        .await?;
    ensure!(cmd_res.status() == 200, "cmd: {}", cmd_res.text().await?);
    let hist2 = store::read_history(
        &w.pool,
        &w.ws,
        "owner",
        &json!({"target": "ac:ac1", "order": "newest", "limit": 2}),
    )
    .await?;
    ensure!(
        hist2["items"][0]["alias"] == "cmd-node",
        "cmd alias: {hist2}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn http_batch_enforces_viewer_browser_and_input_guards() -> Result<()> {
    let w = record_world::world(&[]).await?;
    store::set_role(&w.pool, &w.ws, "owner", Some("alex"), None, "viewer").await?;
    let path = format!("/api/workspaces/{}/batch", w.ws);
    let sample = json!({"request_id": "g1", "operations": [{"command": {"op": "note", "target": "ac:a", "id": "n1", "text": "x"}}]});

    // Viewer gets 403 Read-only.
    let (v_code, v_body) = post_batch(&w, &w.alex, None, sample.clone()).await?;
    ensure!(
        v_code == 403 && v_body["error"] == "a Read-only member cannot write",
        "viewer: {v_code} {v_body}"
    );

    // Browser session gets 403.
    let cookie = session(&w, "owner").await?;
    let (b_code, _) = call(
        &w.http,
        &w.root,
        "POST",
        &path,
        &[Auth::Cookie(&cookie)],
        Some(&sample),
    )
    .await?;
    ensure!(b_code == 403, "browser: {b_code}");

    // Empty operations and >100 operations get 422.
    let (e_code, _) = post_batch(
        &w,
        &w.bot,
        None,
        json!({"request_id": "e1", "operations": []}),
    )
    .await?;
    ensure!(e_code == 422, "empty: {e_code}");
    let too_many: Vec<Value> = (0..101)
        .map(|i| json!({"command": {"op": "note", "target": "ac:a", "id": format!("n{i}"), "text": "x"}}))
        .collect();
    let (m_code, _) = post_batch(
        &w,
        &w.bot,
        None,
        json!({"request_id": "m1", "operations": too_many}),
    )
    .await?;
    ensure!(m_code == 422, "101 ops: {m_code}");

    // Unknown top-level field gets 422.
    let (u_code, _) = post_batch(&w, &w.bot, None, json!({"request_id": "u1", "extra": 1, "operations": [{"command": {"op": "note", "target": "ac:a", "id": "n1", "text": "x"}}]})).await?;
    ensure!(u_code == 422, "unknown: {u_code}");

    // Forged actor field is refused.
    let (a_code, _) = post_batch(&w, &w.bot, None, json!({"request_id": "a1", "operations": [{"command": {"op": "note", "actor": "owner", "target": "ac:a", "id": "n1", "text": "x"}}]})).await?;
    ensure!(a_code == 409 || a_code == 422, "forged actor: {a_code}");
    Ok(())
}
