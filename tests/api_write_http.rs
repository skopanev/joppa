//! Black-box HTTP tests for `POST /api/write` with a workspace write key (`jpt_<64hex>`).
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Context, Result, ensure};
use reqwest::StatusCode;
use serde_json::{Value, json};

async fn mint_write_key(w: &record_world::World, actor: &str) -> Result<String> {
    let secret = format!(
        "{}{}{}",
        joppa::write_key::KEY_PREFIX,
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let digest = joppa::digest_hex::sha256_hex(secret.as_bytes());
    joppa::store::set_write_key(&w.pool, &w.ws, actor, &digest).await?;
    Ok(secret)
}

async fn enable_key_write(w: &record_world::World) -> Result<()> {
    let tree = joppa::store::tree_schema(&w.pool, &w.ws, "owner", None).await?;
    let mut tr = tree["schema"]["test_results"].clone();
    tr["key_write"] = json!(true);
    w.command(
        &w.owner,
        json!({
            "op": "set_tree_schema",
            "revision": tree["schema"]["revision"],
            "reason": "Enable write key HTTP writes",
            "test_results": tr,
            "put_types": {
                "ac": {
                    "title": "Criteria",
                    "role": "ac",
                    "status": "children",
                    "parents": ["requirement"],
                    "fields": {"stage": {"type": "enum", "values": ["todo", "done"], "key_write": true}}
                }
            }
        }),
    )
    .await?
    .map_err(anyhow::Error::msg)?;
    Ok(())
}

async fn post_write(
    w: &record_world::World,
    token: Option<&str>,
    alias: Option<&str>,
    body: &Value,
) -> Result<(StatusCode, Value)> {
    let mut req = w.http.post(format!("{}/api/write", w.root)).json(body);
    if let Some(tok) = token {
        req = req.bearer_auth(tok);
    }
    if let Some(al) = alias {
        req = req.header("x-joppa-alias", al);
    }
    let resp = req.send().await?;
    let code = resp.status();
    let val: Value = resp.json().await.unwrap_or(Value::Null);
    Ok((code, val))
}

// test:apiwr01ok
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn api_write_nominal_records_1500_bulk_results_updates_key_write_field_and_reads()
-> Result<()> {
    let w = record_world::world(&["suite > t1"]).await?;
    let key = mint_write_key(&w, "alex").await?;
    enable_key_write(&w).await?;

    let (cr, read_body) = post_write(
        &w,
        Some(&key),
        None,
        &json!({"read": {"kind": "test", "fields": ["title"]}}),
    )
    .await?;
    ensure!(cr == StatusCode::OK, "read failed: {cr} {read_body}");
    let test_addr = read_body["items"][0]["address"]
        .as_str()
        .context("test address")?
        .to_owned();

    let mut bulk = vec![json!({"test": &test_addr, "status": "pass"})];
    for i in 1..1500 {
        bulk.push(json!({"test": format!("unbound-{i}"), "status": "pass"}));
    }
    let (cb, rec) = post_write(
        &w,
        Some(&key),
        Some("ci/uploader"),
        &json!({"workspace": &w.ws, "commit": "b".repeat(40), "results": bulk}),
    )
    .await?;
    ensure!(cb == StatusCode::OK && rec["tests"] == 1500, "{cb} {rec}");
    ensure!(
        rec["unbound"].as_array().map(Vec::len) == Some(1499),
        "{rec}"
    );
    // The bulk record replies before its statuses: their projection ends here.
    joppa::store::flush_reports(&w.pool, &w.ws).await?;
    ensure!(w.object("ac:a").await?["status"]["tone"] == "green");

    let rev = w.object("ac:a").await?["revision"]
        .as_u64()
        .context("rev")?;
    let save = json!({
        "request_id": "http-write-stage-1",
        "command": {"op": "save_object", "kind": "ac", "id": "a", "revision": rev, "data": {"stage": "done"}, "reason": "Green"}
    });
    let (cs, saved) = post_write(&w, Some(&key), Some("ci/uploader"), &save).await?;
    ensure!(
        cs == StatusCode::OK && saved["replayed"] == false,
        "{cs} {saved}"
    );
    let (cs2, replay) = post_write(&w, Some(&key), Some("ci/uploader"), &save).await?;
    ensure!(
        cs2 == StatusCode::OK && replay["replayed"] == true,
        "{cs2} {replay}"
    );
    Ok(())
}

// test:apiwr02off
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn api_write_off_nominal_refuses_bad_auth_foreign_workspace_unlisted_field_and_revoked_key()
-> Result<()> {
    let w = record_world::world(&["suite > t1"]).await?;
    let key = mint_write_key(&w, "alex").await?;

    let (c0, _) = post_write(&w, None, None, &json!({})).await?;
    let (c1, _) = post_write(&w, Some(&w.owner), None, &json!({})).await?;
    ensure!(c0 == StatusCode::UNAUTHORIZED && c1 == StatusCode::UNAUTHORIZED);

    let one =
        json!({"commit": "a".repeat(40), "results": [{"test": "suite > t1", "status": "pass"}]});
    let (c_pre, _) = post_write(&w, Some(&key), None, &one).await?;
    ensure!(c_pre == StatusCode::BAD_REQUEST, "{c_pre}");

    enable_key_write(&w).await?;
    let (cf, _) = post_write(
        &w,
        Some(&key),
        None,
        &json!({"workspace": "other-ws", "read": {}}),
    )
    .await?;
    ensure!(cf == StatusCode::FORBIDDEN, "{cf}");

    let bad_save = json!({
        "request_id": "http-bad-title",
        "command": {"op": "save_object", "kind": "ac", "id": "a", "revision": 1, "data": {"title": "No"}, "reason": "No"}
    });
    let (cbad, _) = post_write(&w, Some(&key), None, &bad_save).await?;
    ensure!(cbad == StatusCode::BAD_REQUEST, "{cbad}");

    let (cmode, _) = post_write(&w, Some(&key), None, &json!({})).await?;
    ensure!(cmode == StatusCode::BAD_REQUEST, "{cmode}");

    joppa::store::revoke_write_key(&w.pool, &w.ws, "alex").await?;
    let (crev, _) = post_write(&w, Some(&key), None, &one).await?;
    ensure!(crev == StatusCode::UNAUTHORIZED, "{crev}");
    Ok(())
}
