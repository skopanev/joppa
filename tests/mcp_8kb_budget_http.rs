//! requirement:pzmhl4nq over a real server: every POST /mcp tools/call HTTP body stays within
//! 8192 bytes, and collection, single-object, tree, help, search and record reads page cleanly.
#[path = "common/http_command.rs"]
mod http_command;
#[path = "common/record_world.rs"]
mod record_world;
use anyhow::{Context, Result, ensure};
use record_world::World;
use serde_json::{Map, Value, json};

/// Call `tool` over POST /mcp, assert HTTP 200, no MCP error and raw wire length <= 8192 bytes.
async fn mcp_8kb(w: &World, token: &str, tool: &str, args: Value) -> Result<Value> {
    let (code, rpc) = w.mcp_raw(Some(token), tool, args).await?;
    let wire = serde_json::to_string(&rpc)?;
    ensure!(
        code == 200 && rpc["result"]["isError"] != true && wire.len() <= 8192,
        "{tool} wire={} bytes: {rpc}",
        wire.len()
    );
    let text = rpc["result"]["content"][0]["text"]
        .as_str()
        .context("missing text")?;
    ensure!(text.len() <= 8192, "{tool} text={} bytes", text.len());
    Ok(serde_json::from_str(text)?)
}

/// Add 18 verbose schema types so both joppa_tree and save examples exceed 8192 wire bytes.
async fn install_large_schema(w: &World) -> Result<()> {
    let tree = mcp_8kb(w, &w.owner, "joppa_tree", json!({"workspace":w.ws})).await?;
    let mut put = Map::new();
    for i in 0..18 {
        let q = format!(
            "Which concrete business rule and measurable boundary condition number {i:02} must hold across every live transaction in the billing ledger?"
        );
        put.insert(
            format!("custom_{i:02}"),
            json!({
                "title": format!("Custom Stage {i:02}"),
                "role": "document",
                "status": "none",
                "root": true,
                "parents": ["requirement"],
                "question": q,
                "fields": {
                    "stage": {"type": "enum", "values": ["draft", "review", "active", "retired"]},
                    "summary_note": {"type": "text"}
                }
            }),
        );
    }
    let op = json!({
        "op": "set_tree_schema",
        "revision": tree["schema"]["revision"],
        "put_types": put,
        "reason": "Install 18 verbose types"
    });
    w.command(&w.owner, op).await?.map_err(anyhow::Error::msg)?;
    Ok(())
}

// ac:l0hwdb3h
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn multi_address_and_list_reads_pack_pages_within_8192_wire_bytes() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let file = w
        .mcp(
            &w.bot,
            "joppa_attach",
            json!({"target":"ac:a","filename":"seed.txt","content":"Seed"}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    let (hash, size) = (&file["file"]["hash"], &file["file"]["size"]);
    let mut names = Vec::new();
    for i in 0..9 {
        let id = format!("m{i}");
        let addr = format!("ac:{id}");
        let body = format!("Criterion {i}: {}", "detailed contract clause ".repeat(35));
        let save = json!({
            "op":"save_object","kind":"ac","id":id,"revision":0,"parent":"requirement:r",
            "data":{"title":format!("M{i}"),"owner":"owner","body":body},
            "relations":{"related":{"edges":[{"to":"requirement:r"}]}},
            "reason":"Create heavy criterion"
        });
        w.command(&w.bot, save).await?.map_err(anyhow::Error::msg)?;
        for c in 0..10 {
            let note = json!({"op":"note","target":&addr,"id":format!("c{i}-{c}"),
                "text":format!("Review note {c}: {}", "verified evidence ".repeat(12))});
            w.command(&w.bot, note).await?.map_err(anyhow::Error::msg)?;
        }
        let att = json!({"op":"attach","target":&addr,"id":format!("f{i}"),
            "name":format!("proof-{i}.txt"),"content_type":"text/plain","size":size,"hash":hash});
        http_command::ok(&w, &w.bot, att).await?;
        if i < 5 {
            names.push(addr);
        }
    }
    let ask = format!(
        "{},{},ac:missing,{},{},{}",
        names[0], names[1], names[2], names[3], names[4]
    );
    let fields = json!(["body", "relations", "files", "comments"]);
    let (mut found, mut missing, mut cursor, mut pages) =
        (Vec::new(), Vec::new(), Value::Null, 0usize);
    loop {
        let mut args = json!({"workspace":w.ws,"address":&ask,"fields":&fields});
        if !cursor.is_null() {
            args["cursor"] = cursor.clone();
        }
        let page = mcp_8kb(&w, &w.bot, "joppa_objects", args).await?;
        pages += 1;
        found.extend(page["items"].as_array().cloned().unwrap_or_default());
        missing.extend(page["missing"].as_array().cloned().unwrap_or_default());
        match page.get("next_cursor") {
            Some(next) if next.is_string() => cursor = next.clone(),
            _ => break,
        }
    }
    let got: Vec<&str> = found.iter().filter_map(|i| i["address"].as_str()).collect();
    ensure!(
        pages >= 2
            && got == names.iter().map(String::as_str).collect::<Vec<_>>()
            && missing == [json!("ac:missing")],
        "pages={pages} got={got:?} missing={missing:?}"
    );
    let bad = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"address":&ask,"cursor":"999"}),
        )
        .await?;
    ensure!(
        bad == Err("invalid address cursor, start again without cursor".into()),
        "{bad:?}"
    );
    let (mut listed, mut lcur, mut lpages) = (Vec::new(), Value::Null, 0usize);
    loop {
        let mut args = json!({"workspace":w.ws,"parent":"requirement:r","fields":["body"]});
        if !lcur.is_null() {
            args["cursor"] = lcur.clone();
        }
        let page = mcp_8kb(&w, &w.bot, "joppa_objects", args).await?;
        lpages += 1;
        listed.extend(page["items"].as_array().cloned().unwrap_or_default());
        match page.get("next_cursor") {
            Some(next) if next.is_string() => lcur = next.clone(),
            _ => break,
        }
    }
    ensure!(
        listed.len() == 10 && lpages >= 2,
        "listed={} lpages={lpages}",
        listed.len()
    );
    Ok(())
}

// ac:c16byaob
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn joppa_search_defaults_limit_to_5_and_packs_pages_within_8192_wire_bytes() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let ops: Vec<Value> = (0..15)
        .map(|i| {
            json!({"command":{"op":"save_object","kind":"requirement","id":format!("s{i:02}"),
                "revision":0,"parent":null,
                "data":{"title":format!("Alpha rule {i:02}"),"owner":"owner",
                    "body":format!("alpha {}", "matching clause ".repeat(20))},
                "reason":"Search fixture"}})
        })
        .collect();
    mcp_8kb(
        &w,
        &w.bot,
        "joppa_batch",
        json!({"workspace":w.ws,"request_id":"search-15","operations":ops}),
    )
    .await?;
    for _ in 0..80 {
        let probe = mcp_8kb(
            &w,
            &w.bot,
            "joppa_search",
            json!({"workspace":w.ws,"query":"alpha"}),
        )
        .await?;
        if probe["total"] == 15 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let first = mcp_8kb(
        &w,
        &w.bot,
        "joppa_search",
        json!({"workspace":w.ws,"query":"alpha"}),
    )
    .await?;
    let items = first["items"].as_array().context("items")?;
    ensure!(
        items.len() == 5 && first["next_cursor"] == "5" && items[0]["excerpt"].is_string(),
        "{first}"
    );
    let (mut all, mut cursor) = (Vec::new(), Value::Null);
    loop {
        let mut args = json!({"workspace":w.ws,"query":"alpha","limit":25});
        if !cursor.is_null() {
            args["cursor"] = cursor.clone();
        }
        let page = mcp_8kb(&w, &w.bot, "joppa_search", args).await?;
        all.extend(page["items"].as_array().cloned().unwrap_or_default());
        match page.get("next_cursor") {
            Some(next) if next.is_string() => cursor = next.clone(),
            _ => break,
        }
    }
    ensure!(all.len() == 15, "all={}", all.len());
    let no_excerpt = mcp_8kb(
        &w,
        &w.bot,
        "joppa_search",
        json!({"workspace":w.ws,"query":"alpha","fields":["title","status"]}),
    )
    .await?;
    ensure!(
        no_excerpt["items"]
            .as_array()
            .is_some_and(|a| !a.is_empty() && a.iter().all(|h| h.get("excerpt").is_none())),
        "{no_excerpt}"
    );
    Ok(())
}

#[path = "mcp_8kb_budget_http/part01.rs"]
mod part01;
#[path = "mcp_8kb_budget_http/part02.rs"]
mod part02;
