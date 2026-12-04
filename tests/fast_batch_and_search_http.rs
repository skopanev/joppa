//! Integration tests for requirement:qxq1p29t (ac:td2za46y and ac:dtov9c45):
//! 100-operation write-key batches, non-projected field-flag schema edits, GIN word search
//! without Seq Scan, direct word-hit titles, and concurrent query embedding deduplication.
#[path = "common/search_world.rs"]
mod world;

use anyhow::{Context, Result, ensure};
use joppa::{digest_hex, probe, store};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Duration;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn db() -> Result<(deadpool_postgres::Pool, String)> {
    let url = std::env::var("JOPPA_TEST_DATABASE_URL")?;
    let pool = store::pool(&url)?;
    let name: String = pool
        .get()
        .await?
        .query_one("SELECT current_database()", &[])
        .await?
        .get(0);
    ensure!(
        name.starts_with("joppa_test"),
        "isolated test database required"
    );
    store::migrate(&pool).await?;
    Ok((pool, url))
}

async fn setup_workspace(pool: &deadpool_postgres::Pool) -> Result<String> {
    let ws = format!("fast-{}", uuid::Uuid::new_v4().simple());
    store::execute_input(
        pool,
        &ws,
        "owner",
        "ws-create",
        &json!({"op":"workspace","title":"Fast Batch and Search"}),
    )
    .await?;
    store::enroll_service(pool, &ws, "owner", "bot", "agent").await?;
    Ok(ws)
}

async fn mcp_with_token(root: &str, bearer: &str, name: &str, args: Value) -> Result<Value> {
    let body: Value = reqwest::Client::new()
        .post(format!("{root}/mcp"))
        .bearer_auth(bearer)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .with_context(|| format!("MCP reply: {body}"))?;
    if body["result"]["isError"] == true {
        anyhow::bail!("{text}");
    }
    Ok(serde_json::from_str(text)?)
}

async fn settled(pool: &deadpool_postgres::Pool) -> Result<()> {
    let sql = "SELECT (SELECT count(*) FROM joppa.search_documents WHERE embedding IS NULL AND attempts<5)
        + (SELECT count(*) FROM joppa.search_revisions WHERE embedding IS NULL AND attempts<5)
        + (SELECT count(*) FROM joppa.search_pending)";
    for _ in 0..300 {
        let left: i64 = pool.get().await?.query_one(sql, &[]).await?.get(0);
        if left == 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("indexer did not settle across test database")
}

// ac:td2za46y
// test:08m952i0
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn a_100_operation_write_key_batch_updates_test_fields_while_keeping_ac_green() -> Result<()>
{
    let _serial = SERIAL.lock().await;
    let (pool, url) = db().await?;
    let ws = setup_workspace(&pool).await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["ac"]["references"] = json!({});
    types["test"]["fields"] = json!({
        "repository": {"type": "enum", "values": ["app", "backend"], "reset_on_change": false},
        "reporter_name": {"type": "text", "reset_on_change": false}
    });
    store::execute_input(
        &pool,
        &ws,
        "owner",
        "schema-1",
        &json!({
            "op": "set_tree_schema",
            "revision": tree["schema"]["revision"],
            "reason": "Configure test fields",
            "types": types
        }),
    )
    .await?;

    store::execute_input(
        &pool,
        &ws,
        "owner",
        "seed-req",
        &json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Req 1","owner":"owner","body":"Rule"},"reason":"Seed"}),
    )
    .await?;
    store::execute_input(
        &pool,
        &ws,
        "owner",
        "seed-ac",
        &json!({"op":"save_object","kind":"ac","id":"a","revision":0,"parent":"requirement:r1","data":{"title":"AC A","owner":"owner","body":"Given X, when Y, then Z."},"reason":"Seed"}),
    )
    .await?;

    let (_fake, endpoint) = world::provider().await?;
    let server = world::serve(&url, &["owner", "bot"], &endpoint).await?;

    let mut create_ops = Vec::with_capacity(100);
    let mut pass_results = Vec::with_capacity(100);
    for i in 0..100 {
        let id = format!("t{i:03}");
        create_ops.push(json!({"command":{"op":"save_object","kind":"test","id":id,"revision":0,"parent":"ac:a","data":{"title":format!("Test case {i}"),"owner":"owner"},"reason":"Seed test"}}));
        pass_results.push(json!({"test":format!("test:t{i:03}"),"status":"pass"}));
    }
    world::mcp(
        &server.root,
        "owner",
        "joppa_batch",
        json!({"workspace":ws,"request_id":"seed-100-tests","operations":create_ops}),
    )
    .await?;
    store::record_results(
        &pool,
        &ws,
        "bot",
        &json!({"commit":"abcdef1","results":pass_results}),
    )
    .await?;

    let reb0 = probe::read(&probe::REBUILD);
    let st0 = probe::read(&probe::STATUS);
    let tree2 = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types2 = tree2["schema"]["types"].clone();
    types2["test"]["fields"]["repository"]["key_write"] = json!(true);
    types2["test"]["fields"]["repository"]["board"] = json!(true);
    types2["test"]["fields"]["reporter_name"]["key_write"] = json!(true);
    store::execute_input(
        &pool,
        &ws,
        "owner",
        "schema-key-write",
        &json!({
            "op": "set_tree_schema",
            "revision": tree2["schema"]["revision"],
            "reason": "Enable key_write and board on test fields",
            "types": types2
        }),
    )
    .await?;
    ensure!(
        probe::read(&probe::REBUILD) == reb0 && probe::read(&probe::STATUS) == st0,
        "key_write and board edit triggered a status rebuild"
    );

    let raw_key = format!("jpt_{}", "a".repeat(64));
    store::set_write_key(&pool, &ws, "owner", &digest_hex::sha256_hex(&raw_key)).await?;

    let mut update_ops = Vec::with_capacity(100);
    for i in 0..100 {
        update_ops.push(json!({"command":{
            "op":"save_object",
            "kind":"test",
            "id":format!("t{i:03}"),
            "revision":1,
            "data":{"repository":"backend","reporter_name":format!("suite::case_{i:03}")},
            "reason":"Backfill repository and reporter_name"
        }}));
    }
    let reply = mcp_with_token(
        &server.root,
        &raw_key,
        "joppa_batch",
        json!({"request_id":"wk-batch-100","alias":"crew-backfill","operations":update_ops}),
    )
    .await?;
    ensure!(
        reply["results"].as_array().is_some_and(|r| r.len() == 100),
        "expected 100 results: {reply}"
    );

    let t99 = world::mcp(
        &server.root,
        "owner",
        "joppa_objects",
        json!({"workspace":ws,"address":"test:t099,ac:a"}),
    )
    .await?;
    let items = t99["items"].as_array().context("items")?;
    let ac = items
        .iter()
        .find(|x| x["address"] == "ac:a")
        .context("ac:a")?;
    let last_test = items
        .iter()
        .find(|x| x["address"] == "test:t099")
        .context("test:t099")?;
    ensure!(
        ac["status"]["tone"] == "green",
        "ac:a lost green status: {ac}"
    );
    ensure!(
        last_test["revision"] == 2
            && last_test["data"]["repository"] == "backend"
            && last_test["data"]["reporter_name"] == "suite::case_099",
        "unexpected test:t099 state: {last_test}"
    );
    let st_before = probe::read(&probe::STATUS);
    store::execute_input(
        &pool,
        &ws,
        "owner",
        "inproc-no-status-query",
        &json!({"op":"save_object","kind":"test","id":"t099","revision":2,"data":{"repository":"app"},"reason":"Non-reset field update"}),
    )
    .await?;
    ensure!(
        probe::read(&probe::STATUS) == st_before,
        "non-reset test field update re-read joppa.test_results"
    );
    Ok(())
}

include!("fast_batch_and_search_http/part01.rs");
