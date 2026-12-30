//! Integration tests for Block 2 contract fixes: moving a test node between criteria,
//! strict filter dimensions, HTTP 400 on bad command JSON, and empty relations shape.
#[path = "common/read_key.rs"]
mod read_key;
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use read_key::{Auth, call};
use record_world::World;
use serde_json::{Value, json};

async fn ok(w: &World, token: &str, command: Value) -> Result<Value> {
    w.command(token, command).await?.map_err(anyhow::Error::msg)
}

async fn status_of(w: &World, addr: &str, data: Value) -> Result<String> {
    let args = if data.as_object().is_some_and(|m| m.is_empty()) {
        json!({"address": addr, "fields": ["status"]})
    } else {
        json!({"parent": "requirement:r", "depth": 100, "data": data, "fields": ["status"]})
    };
    let reply = w
        .mcp(&w.bot, "joppa_objects", args)
        .await?
        .map_err(anyhow::Error::msg)?;
    let tone = if let Some(items) = reply["items"].as_array() {
        items
            .iter()
            .find(|i| i["address"] == addr)
            .and_then(|i| i["status"].as_str())
            .unwrap_or("")
    } else {
        reply["status"].as_str().unwrap_or("")
    };
    Ok(tone.to_owned())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn moving_test_resets_only_moved_test_recalculates_old_ac_and_keeps_fail_wins() -> Result<()>
{
    let w = record_world::world(&[]).await?;
    for cmd in [
        json!({"op":"save_object","kind":"ac","id":"b","revision":0,"parent":"requirement:r","data":{"title":"B","owner":"owner"},"reason":"Add B"}),
        json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a","data":{"title":"T1","owner":"owner"},"reason":"Bind t1"}),
        json!({"op":"save_object","kind":"test","id":"t2","revision":0,"parent":"ac:a","data":{"title":"T2","owner":"owner"},"reason":"Bind t2"}),
        json!({"op":"save_object","kind":"test","id":"t3","revision":0,"parent":"ac:b","data":{"title":"T3","owner":"owner"},"reason":"Bind t3"}),
    ] {
        ok(&w, &w.bot, cmd).await?;
    }
    let c1 = "1".repeat(40);
    w.recorded(
        &c1,
        json!([
            {"test":"test:t1","status":"fail"},
            {"test":"test:t2","status":"pass"},
            {"test":"test:t3","status":"pass"}
        ]),
    )
    .await?;
    ensure!(status_of(&w, "ac:a", json!({})).await? == "red");
    ensure!(status_of(&w, "ac:b", json!({})).await? == "green");

    // Move test:t1 from ac:a to ac:b: only test:t1 resets, ac:a turns green, ac:b turns blue.
    ok(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"test","id":"t1","revision":1,"parent":"ac:b","data":{},"reason":"Move t1"}),
    )
    .await?;
    ensure!(status_of(&w, "test:t1", json!({})).await? == "blue");
    ensure!(status_of(&w, "test:t2", json!({})).await? == "green");
    ensure!(status_of(&w, "test:t3", json!({})).await? == "green");
    ensure!(status_of(&w, "ac:a", json!({})).await? == "green");
    ensure!(status_of(&w, "ac:b", json!({})).await? == "blue");

    // fail_wins on same commit after move: fail then pass on C2 stays red, pass on C3 turns green.
    let c2 = "2".repeat(40);
    w.recorded(&c2, json!([{"test":"test:t1","status":"fail"}]))
        .await?;
    ensure!(status_of(&w, "test:t1", json!({})).await? == "red");
    ensure!(status_of(&w, "ac:b", json!({})).await? == "red");
    w.recorded(&c2, json!([{"test":"test:t1","status":"pass"}]))
        .await?;
    ensure!(status_of(&w, "test:t1", json!({})).await? == "red");
    ensure!(status_of(&w, "ac:b", json!({})).await? == "red");
    let c3 = "3".repeat(40);
    w.recorded(&c3, json!([{"test":"test:t1","status":"pass"}]))
        .await?;
    ensure!(status_of(&w, "test:t1", json!({})).await? == "green");
    ensure!(status_of(&w, "ac:b", json!({})).await? == "green");
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn strict_dimension_excludes_untagged_results_and_survives_delta_updates() -> Result<()> {
    let w = record_world::world(&[]).await?;
    ok(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a","data":{"title":"T1","owner":"owner"},"reason":"Bind"}),
    )
    .await?;
    let tree = w
        .mcp(&w.owner, "joppa_tree", json!({}))
        .await?
        .map_err(anyhow::Error::msg)?;
    let mut rules = tree["schema"]["test_results"].clone();
    rules["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"env","type":"enum","values":["dev","prod"]}));
    ok(
        &w,
        &w.owner,
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"filters":["env"],"test_results":rules,"reason":"Add non-strict env"}),
    )
    .await?;
    // Non-strict default: an untagged pass turns dev and prod green.
    w.recorded(&"a".repeat(40), json!([{"test":"test:t1","status":"pass"}]))
        .await?;
    ensure!(status_of(&w, "test:t1", json!({"env":"dev"})).await? == "green");
    ensure!(status_of(&w, "test:t1", json!({"env":"prod"})).await? == "green");

    // Flip strict: true via set_tree_schema: dim_tones rebuilds and untagged pass no longer colours dev/prod.
    let tree2 = w
        .mcp(&w.owner, "joppa_tree", json!({}))
        .await?
        .map_err(anyhow::Error::msg)?;
    let mut rules2 = tree2["schema"]["test_results"].clone();
    rules2["fields"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["name"] == "env")
        .unwrap()["strict"] = json!(true);
    ok(
        &w,
        &w.owner,
        json!({"op":"set_tree_schema","revision":tree2["schema"]["revision"],"filters":["env"],"test_results":rules2,"reason":"Make env strict"}),
    )
    .await?;
    ensure!(status_of(&w, "test:t1", json!({})).await? == "green");
    ensure!(status_of(&w, "test:t1", json!({"env":"dev"})).await? == "blue");
    ensure!(status_of(&w, "test:t1", json!({"env":"prod"})).await? == "blue");

    // Tagged dev pass turns dev green while prod stays blue; later untagged fail keeps dev green.
    w.recorded(
        &"b".repeat(40),
        json!([{"test":"test:t1","status":"pass","env":"dev"}]),
    )
    .await?;
    ensure!(status_of(&w, "test:t1", json!({"env":"dev"})).await? == "green");
    ensure!(status_of(&w, "test:t1", json!({"env":"prod"})).await? == "blue");
    w.recorded(&"c".repeat(40), json!([{"test":"test:t1","status":"fail"}]))
        .await?;
    ensure!(status_of(&w, "test:t1", json!({})).await? == "red");
    ensure!(status_of(&w, "test:t1", json!({"env":"dev"})).await? == "green");
    ensure!(status_of(&w, "test:t1", json!({"env":"prod"})).await? == "blue");
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn bad_command_json_returns_400_and_empty_relations_stays_object_everywhere() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let cmd_path = format!("/api/workspaces/{}/commands", w.ws);
    let batch_path = format!("/api/workspaces/{}/batch", w.ws);
    let bad_cmd = json!({"request_id": "bad-1", "command": {"op": "save_object", "kind": 123}});
    let (c1, _) = call(
        &w.http,
        &w.root,
        "POST",
        &cmd_path,
        &[Auth::Bearer(&w.bot)],
        Some(&bad_cmd),
    )
    .await?;
    ensure!(c1 == 400, "commands bad json expected 400, got {c1}");
    let bad_batch = json!({"request_id": "bad-2", "operations": [{"command": {"op": "save_object", "kind": 123}}]});
    let (c2, _) = call(
        &w.http,
        &w.root,
        "POST",
        &batch_path,
        &[Auth::Bearer(&w.bot)],
        Some(&bad_batch),
    )
    .await?;
    ensure!(c2 == 400, "batch bad json expected 400, got {c2}");

    // Empty relations returns {} across list, single-address, multi-address, and HTTP multi-read.
    let mcp_list = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"parent":"requirement:r","fields":["relations"]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(mcp_list["items"][0]["relations"] == json!({}), "{mcp_list}");
    let mcp_one = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"address":"ac:a","fields":["relations"]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(mcp_one["relations"] == json!({}), "{mcp_one}");
    let mcp_many = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"address":"requirement:r,ac:a","fields":["relations"]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(mcp_many["items"][0]["relations"] == json!({}), "{mcp_many}");
    ensure!(mcp_many["items"][1]["relations"] == json!({}), "{mcp_many}");
    let http_many_path = format!(
        "/api/workspaces/{}/objects?address=requirement:r,ac:a&fields=relations",
        w.ws
    );
    let (hm_code, http_many) = call(
        &w.http,
        &w.root,
        "GET",
        &http_many_path,
        &[Auth::Bearer(&w.bot)],
        None,
    )
    .await?;
    ensure!(
        hm_code == 200 && http_many["items"][0]["relations"] == json!({}),
        "{hm_code} {http_many}"
    );
    Ok(())
}
