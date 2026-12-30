//! Integration tests for Block 3 write guards: `request_id` idempotency on `record_results`,
//! `expected_revision` and `expected_revisions` on `record_results`, and `expect_children` on
//! `save_object` (single command and atomic batch).
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use record_world::World;
use serde_json::{Value, json};

async fn ok(w: &World, token: &str, command: Value) -> Result<Value> {
    w.command(token, command).await?.map_err(anyhow::Error::msg)
}

async fn rec(w: &World, args: Value) -> Result<std::result::Result<Value, String>> {
    w.mcp(&w.bot, "joppa_record_results", args).await
}

async fn status_of(w: &World, addr: &str) -> Result<String> {
    let reply = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"address": addr, "fields": ["status"]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    Ok(reply["status"].as_str().unwrap_or("").to_owned())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn record_results_request_id_replays_without_advancing_receipt_us() -> Result<()> {
    let w = record_world::world(&[]).await?;
    ok(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a","data":{"title":"T1","owner":"owner"},"reason":"Bind"}),
    )
    .await?;
    let c1 = "a".repeat(40);
    let first = w
        .mcp(
            &w.bot,
            "joppa_record_results",
            json!({"commit": c1, "request_id": "run-1", "results": [{"test":"test:t1","status":"pass"}]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(first["replayed"] != true, "{first}");
    let report_id = first["record"].as_i64().unwrap();
    ensure!(status_of(&w, "ac:a").await? == "green");

    // Edit ac:a so it resets to blue past the first report receipt time.
    ok(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"ac","id":"a","revision":1,"data":{"body":"Updated rule"},"reason":"Edit AC"}),
    )
    .await?;
    ensure!(status_of(&w, "ac:a").await? == "blue");

    // Retrying exact same request_id replays stored reply without inserting into test_report_receipts.
    let retry = w
        .mcp(
            &w.bot,
            "joppa_record_results",
            json!({"commit": c1, "request_id": "run-1", "results": [{"test":"test:t1","status":"pass"}]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        retry["replayed"] == true && retry["record"] == report_id,
        "{retry}"
    );
    ensure!(status_of(&w, "ac:a").await? == "blue");
    let conn = w.pool.get().await?;
    let receipts: i64 = conn
        .query_one(
            "SELECT count(*) FROM joppa.test_report_receipts WHERE report_id=$1",
            &[&report_id],
        )
        .await?
        .get(0);
    ensure!(
        receipts == 0,
        "retry must not add test_report_receipts row: {receipts}"
    );

    // Reusing request_id with different content is refused.
    let conflict = w
        .mcp(
            &w.bot,
            "joppa_record_results",
            json!({"commit": c1, "request_id": "run-1", "results": [{"test":"test:t1","status":"fail"}]}),
        )
        .await?
        .unwrap_err();
    ensure!(conflict.contains("request_id reused"), "{conflict}");

    // A fresh re-run on the same commit with a new request_id advances receipt_us and turns green.
    let fresh = w
        .mcp(
            &w.bot,
            "joppa_record_results",
            json!({"commit": c1, "request_id": "run-2", "results": [{"test":"test:t1","status":"pass"}]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(fresh["record"] == report_id, "{fresh}");
    ensure!(status_of(&w, "ac:a").await? == "green");
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn record_results_expected_revision_and_expected_revisions_guard_stale_runs() -> Result<()> {
    let w = record_world::world(&[]).await?;
    ok(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a","data":{"title":"T1","owner":"owner"},"reason":"Bind"}),
    )
    .await?;
    let c1 = "b".repeat(40);
    // Dry run and live write refuse stale per-result expected_revision.
    let dry_err = rec(&w, json!({"commit": c1, "dry_run": true, "results": [{"test":"test:t1","status":"pass","expected_revision":2}]}))
        .await?
        .unwrap_err();
    ensure!(
        dry_err.contains("stale object revision on test:t1"),
        "{dry_err}"
    );

    // Bump ac:a to revision 2, then send expected_revisions pinning ac:a at stale revision 1.
    ok(&w, &w.bot, json!({"op":"save_object","kind":"ac","id":"a","revision":1,"data":{"body":"v2"},"reason":"Edit AC"})).await?;
    let ac_err = rec(&w, json!({"commit": c1, "expected_revisions": {"ac:a": 1}, "results": [{"test":"test:t1","status":"pass","expected_revision":1}]}))
        .await?
        .unwrap_err();
    ensure!(ac_err.contains("stale object revision on ac:a"), "{ac_err}");

    // Matching revisions succeed and replay cleanly with request_id even after a later edit.
    let guarded = json!({"commit": c1, "request_id": "guarded-1", "expected_revisions": {"ac:a": 2}, "results": [{"test":"test:t1","status":"pass","expected_revision":1}]});
    let ok_rec = rec(&w, guarded.clone())
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(ok_rec["replayed"] != true, "{ok_rec}");
    ok(&w, &w.bot, json!({"op":"save_object","kind":"test","id":"t1","revision":1,"data":{"body":"v2"},"reason":"Edit test"})).await?;
    let replay = rec(&w, guarded).await?.map_err(anyhow::Error::msg)?;
    ensure!(replay["replayed"] == true, "{replay}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn save_object_expect_children_guards_single_writes_and_batches() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let tree = w
        .mcp(&w.owner, "joppa_tree", json!({}))
        .await?
        .map_err(anyhow::Error::msg)?;
    let mut types = tree["schema"]["types"].clone();
    types["task"] =
        json!({"title":"Tasks","role":"task","status":"none","root":false,"parents":["ac"]});
    ok(
        &w,
        &w.owner,
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"types":types,"reason":"Add task type"}),
    )
    .await?;
    // 0 tasks: expect_children {"task": {}} succeeds and is stripped from joppa.events.
    ok(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"ac","id":"a","revision":1,"data":{"body":"v2"},"expect_children":{"task":{}},"reason":"Save empty"}),
    )
    .await?;
    let conn = w.pool.get().await?;
    let leaked: i64 = conn
        .query_one(
            "SELECT count(*) FROM joppa.events WHERE workspace=$1 AND command ? 'expect_children'",
            &[&w.ws],
        )
        .await?
        .get(0);
    ensure!(leaked == 0, "expect_children leaked into journal");

    // Add task:t1 under ac:a: empty expect_children fails, exact {"task:t1": 1} succeeds.
    ok(
        &w,
        &w.bot,
        json!({"op":"save_object","kind":"task","id":"t1","revision":0,"parent":"ac:a","data":{"title":"T1","owner":"owner"},"reason":"Add task"}),
    )
    .await?;
    let err = w
        .command(
            &w.bot,
            json!({"op":"save_object","kind":"ac","id":"a","revision":2,"data":{"body":"v3"},"expect_children":{"task":{}},"reason":"Stale"}),
        )
        .await?
        .unwrap_err();
    ensure!(
        err.contains("stale children on ac:a for task") && err.contains("unexpected [task:t1]"),
        "{err}"
    );

    // Batch: op 1 bumps task:t1 to rev 2 and creates task:t2, op 2 expects both exact revisions.
    let batch = w
        .mcp(
            &w.bot,
            "joppa_batch",
            json!({
                "request_id": "ec-batch-1",
                "operations": [
                    {"command":{"op":"save_object","kind":"task","id":"t1","revision":1,"data":{"title":"T1 v2"},"reason":"Bump"}},
                    {"command":{"op":"save_object","kind":"task","id":"t2","revision":0,"parent":"ac:a","data":{"title":"T2","owner":"owner"},"reason":"Add t2"}},
                    {"command":{"op":"save_object","kind":"ac","id":"a","revision":2,"data":{"body":"v3"},"expect_children":{"task":{"task:t1":2,"task:t2":1}},"reason":"Save with both"}}
                ]
            }),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(batch["results"].as_array().unwrap().len() == 3, "{batch}");
    Ok(())
}
