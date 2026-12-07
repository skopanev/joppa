//! Black-box HTTP tests for MCP `contract_revision` (`1` and `2`), minimum-object reads,
//! flat thin write receipts, session pinning across server restarts, and error bounds.
#[path = "common/record_world.rs"]
mod record_world;
use anyhow::{Context, Error, Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

async fn rpc(
    w: &record_world::World,
    token: &str,
    headers: &[(&str, &str)],
    body: Value,
) -> Result<(reqwest::header::HeaderMap, Value)> {
    let mut req = w
        .http
        .post(format!("{}/mcp", w.root))
        .bearer_auth(token)
        .json(&body);
    for &(k, v) in headers {
        req = req.header(k, v);
    }
    let res = req.send().await?.error_for_status()?;
    Ok((res.headers().clone(), res.json().await?))
}

async fn call(w: &record_world::World, token: &str, tool: &str, args: Value) -> Result<Value> {
    w.mcp(token, tool, args).await?.map_err(Error::msg)
}

async fn cmd(w: &record_world::World, token: &str, command: Value) -> Result<Value> {
    w.command(token, command).await?.map_err(Error::msg)
}

fn payload_str(reply: &Value) -> Result<&str> {
    ensure!(reply["result"]["isError"] != true, "MCP error: {reply}");
    reply["result"]["content"][0]["text"]
        .as_str()
        .with_context(|| format!("missing text: {reply}"))
}

// ac:contract-revisions
// test:ficvoeew
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn v2_default_serves_minimum_object_and_flat_thin_receipts_with_stable_key_order()
-> Result<()> {
    let w = record_world::world(&[]).await?;
    let init_req = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}});
    let (_, init) = rpc(&w, &w.bot, &[], init_req).await?;
    let instr = init["result"]["instructions"].as_str().unwrap_or_default();
    ensure!(instr.contains("To change an object, read it with fields including revision."));
    ensure!(
        init["result"]["capabilities"]["experimental"]["joppa"]
            == json!({"contract_revision":2,"default_contract_revision":2,"latest_contract_revision":2,"min_contract_revision":1})
    );
    let save_call = json!({
        "workspace": w.ws, "request_id": Uuid::new_v4().to_string(),
        "command": {
            "op":"save_object","kind":"ac","id":"min","revision":0,"parent":"requirement:r",
            "data":{"title":"Min AC","owner":"owner","body":"Lean body","empty":"","nil":null,"arr":[],"obj":{},"zero":0,"flag":false},
            "relations":{"depends_on":{"edges":[{"to":"ac:a"}]}}, "reason":"Create min"
        }
    });
    let call_msg = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"joppa_command","arguments":save_call}});
    let (_, raw_save) = rpc(&w, &w.bot, &[], call_msg.clone()).await?;
    let save_txt = payload_str(&raw_save)?;
    ensure!(!save_txt.contains('\n'), "pretty JSON: {save_txt}");
    let save_val: Value = serde_json::from_str(save_txt)?;
    let keys: Vec<&str> = save_val
        .as_object()
        .context("obj")?
        .keys()
        .map(String::as_str)
        .collect();
    ensure!(
        keys == ["address", "position", "revision"]
            && save_val["address"] == "ac:min"
            && save_val["revision"] == 1
    );
    let (_, retry) = rpc(&w, &w.bot, &[], call_msg).await?;
    let retry_val: Value = serde_json::from_str(payload_str(&retry)?)?;
    ensure!(retry_val["replayed"] == true && retry_val.get("command").is_none());
    let batch = call(
        &w,
        &w.bot,
        "joppa_batch",
        json!({
            "request_id": Uuid::new_v4().to_string(),
            "operations": [
                {"ref":"s1","command":{"op":"save_object","kind":"ac","id":"min","revision":1,"data":{"body":"Updated body"},"reason":"Bump"}},
                {"command":{"op":"note","target":{"$ref":"s1/address"},"id":"n1","text":"A note"}}
            ]
        }),
    )
    .await?;
    ensure!(
        batch["results"][0]["address"] == "ac:min"
            && batch["results"][0]["revision"] == 2
            && batch["results"][0].get("command").is_none()
            && batch["results"][1]["address"] == "ac:min"
            && batch["results"][1].get("revision").is_none()
    );
    let card = call(&w, &w.bot, "joppa_objects", json!({"address":"ac:min"})).await?;
    let ckeys: Vec<&str> = card
        .as_object()
        .context("card")?
        .keys()
        .map(String::as_str)
        .collect();
    ensure!(ckeys == ["data", "parent", "relations"], "keys: {card}");
    ensure!(
        card["data"]
            == json!({"before_launch":false,"body":"Updated body","flag":false,"owner":"owner","title":"Min AC","zero":0})
            && card["relations"] == json!({"depends_on":{"edges":[{"to":"ac:a"}]}}),
        "card: {card}"
    );
    let fields = [
        "revision",
        "current_revision",
        "historical",
        "archived",
        "comments",
        "files",
        "nope",
    ];
    let full = call(
        &w,
        &w.bot,
        "joppa_objects",
        json!({"address":"ac:min","revision":1,"fields":fields}),
    )
    .await?;
    ensure!(
        full["revision"] == 1
            && full["current_revision"] == 2
            && full["historical"] == true
            && full["archived"] == false
            && full["files"].is_null()
            && full["nope"].is_null()
    );
    // A search read builds no row: the rows of the writes come first.
    joppa::store::search::build_now(&w.pool, &w.ws).await?;
    let search = call(&w, &w.bot, "joppa_search", json!({"query":"Updated body"})).await?;
    let hit = &search["items"][0];
    ensure!(
        hit["address"] == "ac:min" && hit.get("revision").is_none() && hit.get("status").is_none()
    );
    let arch = cmd(
        &w,
        &w.bot,
        json!({"op":"archive_object","target":"ac:min","revision":2,"reason":"Done"}),
    )
    .await?;
    ensure!(arch["address"] == "ac:min" && arch["revision"] == 3 && arch.get("object").is_none());
    let rest = cmd(
        &w,
        &w.bot,
        json!({"op":"restore_object","target":"ac:min","revision":3,"reason":"Back"}),
    )
    .await?;
    ensure!(rest["address"] == "ac:min" && rest["revision"] == 4);
    Ok(())
}

// ac:contract-revisions
// test:06lbne94
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn initialize_contract_revision_1_pins_session_across_restart_and_respects_precedence()
-> Result<()> {
    let mut w = record_world::world(&[]).await?;
    let init_req =
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"contract_revision":1}});
    let (headers, init) = rpc(&w, &w.alex, &[], init_req).await?;
    ensure!(init["result"]["capabilities"]["experimental"]["joppa"]["contract_revision"] == 1);
    let sid = headers
        .get("mcp-session-id")
        .context("sid")?
        .to_str()?
        .to_owned();
    w.stop();
    w.start().await?;
    let v1_read = call(
        &w,
        &w.alex,
        "joppa_objects",
        json!({"address":"requirement:r"}),
    )
    .await?;
    ensure!(v1_read["revision"] == 1 && v1_read.get("status").is_some());
    let v1_write = cmd(
        &w,
        &w.alex,
        json!({"op":"save_object","kind":"ac","id":"v1pin","revision":0,"parent":"requirement:r","data":{"title":"V1","owner":"alex"},"reason":"Pin"}),
    )
    .await?;
    ensure!(
        v1_write["command"] == json!({"op":"save_object"})
            && v1_write["object"] == json!({"address":"ac:v1pin","parent_revision":1,"revision":1}),
        "v1_write: {v1_write}"
    );
    let v2_override = call(
        &w,
        &w.alex,
        "joppa_objects",
        json!({"address":"requirement:r","contract_revision":2}),
    )
    .await?;
    ensure!(v2_override.get("revision").is_none());
    let read_msg = json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"joppa_objects","arguments":{"workspace":w.ws,"address":"requirement:r"}}});
    let (_, hdr_override) = rpc(
        &w,
        &w.alex,
        &[("x-joppa-contract-revision", "2")],
        read_msg.clone(),
    )
    .await?;
    let hdr_val: Value = serde_json::from_str(payload_str(&hdr_override)?)?;
    ensure!(hdr_val.get("revision").is_none());
    let (_, via_sid) = rpc(&w, &w.bot, &[("mcp-session-id", &sid)], read_msg.clone()).await?;
    let sid_val: Value = serde_json::from_str(payload_str(&via_sid)?)?;
    ensure!(sid_val["revision"] == 1);
    let (_, bad_sid) = rpc(&w, &w.bot, &[("mcp-session-id", "jps1-99-abc")], read_msg).await?;
    ensure!(
        bad_sid["result"]["isError"] == true
            && bad_sid["result"]["content"][0]["text"]
                == "unsupported contract_revision 99: supported range is 1 to 2"
    );
    let bad = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"address":"requirement:r","contract_revision":99}),
        )
        .await?
        .expect_err("expected error");
    ensure!(bad == "unsupported contract_revision 99: supported range is 1 to 2");
    let w1 =
        record_world::world_env(&[], &[("JOPPA_DEFAULT_CONTRACT_REVISION", "1".into())]).await?;
    let def1 = call(
        &w1,
        &w1.bot,
        "joppa_objects",
        json!({"address":"requirement:r"}),
    )
    .await?;
    ensure!(def1["revision"] == 1 && def1.get("status").is_some());
    Ok(())
}
