// Part 1 of tests/mcp_8kb_budget_http.rs.
use super::*;

// ac:7r4blcpv
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn single_address_reads_above_8192_wire_bytes_return_small_defaults_and_page_full_data()
-> Result<()> {
    let w = record_world::world(&[]).await?;
    let tree = mcp_8kb(&w, &w.owner, "joppa_tree", json!({"workspace":w.ws})).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["field_max_length"] = json!(25_000);
    w.command(
        &w.owner,
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"types":types,"reason":"25k"}),
    )
    .await?
    .map_err(anyhow::Error::msg)?;
    let unit = "Проверка границы UTF-8 → alpha ";
    let mut body = unit.repeat(20_000 / unit.chars().count());
    while body.chars().count() < 20_000 {
        body.push('я');
    }
    ensure!(body.chars().count() == 20_000, "body chars");
    w.command(
        &w.bot,
        json!({"op":"save_object","kind":"requirement","id":"huge","revision":0,"parent":null,
            "data":{"title":"Huge","owner":"owner","body":&body,"extra_note":"kept intact"},
            "reason":"Create 20k object"}),
    )
    .await?
    .map_err(anyhow::Error::msg)?;
    let seed = w
        .mcp(
            &w.bot,
            "joppa_attach",
            json!({"target":"ac:a","filename":"s.txt","content":"S"}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    let prefix = "attachment-".repeat(22);
    for i in 0..300 {
        let op = json!({"op":"attach","target":"requirement:huge","id":format!("hf{i:03}"),
            "name":format!("{prefix}{i:03}.txt"),"content_type":"text/plain",
            "size":seed["file"]["size"],"hash":seed["file"]["hash"]});
        http_command::ok(&w, &w.bot, op).await?;
    }
    for (chunk, range) in [(0, 0..60), (1, 60..120)] {
        let targets: Vec<Value> = range
            .map(|i| {
                json!({"command":{"op":"save_object","kind":"ac","id":format!("t{i:03}"),"revision":0,
                    "parent":"requirement:r",
                    "data":{"title":format!("Target criterion with descriptive title number {i:03}"),"owner":"owner"},
                    "reason":"Edge target"}})
            })
            .collect();
        mcp_8kb(
            &w,
            &w.bot,
            "joppa_batch",
            json!({"workspace":w.ws,"request_id":format!("hub-targets-{chunk}"),"operations":targets}),
        )
        .await?;
    }
    let edges: Vec<Value> = (0..120)
        .map(|i| json!({"to":format!("ac:t{i:03}")}))
        .collect();
    w.command(
        &w.bot,
        json!({"op":"save_object","kind":"requirement","id":"hub","revision":0,"parent":null,
            "data":{"title":"Hub","owner":"owner","body":"Short hub rule"},
            "relations":{"related":{"edges":edges}},"reason":"Create hub"}),
    )
    .await?
    .map_err(anyhow::Error::msg)?;
    let hub = mcp_8kb(
        &w,
        &w.bot,
        "joppa_objects",
        json!({"workspace":w.ws,"address":"requirement:hub"}),
    )
    .await?;
    ensure!(
        hub["data"]["body"] == "Short hub rule"
            && hub["relations_paged"] == true
            && hub.get("relations").is_none(),
        "{hub}"
    );
    let card = mcp_8kb(
        &w,
        &w.bot,
        "joppa_objects",
        json!({"workspace":w.ws,"address":"requirement:huge"}),
    )
    .await?;
    ensure!(
        card["data"] == json!({"title":"Huge","owner":"owner"})
            && card["data_keys"] == json!(["body", "extra_note", "owner", "title"])
            && card["next_cursor"] == "data:0",
        "{card}"
    );
    let (mut rebuilt, mut extra, mut cur) =
        (String::new(), Value::Null, card["next_cursor"].clone());
    while let Some(c) = cur.as_str() {
        let page = mcp_8kb(
            &w,
            &w.bot,
            "joppa_objects",
            json!({"workspace":w.ws,"address":"requirement:huge","cursor":c}),
        )
        .await?;
        if page["field"] == "body" {
            rebuilt.push_str(page["value"].as_str().unwrap_or_default());
        }
        if !page["data"]["extra_note"].is_null() {
            extra = page["data"]["extra_note"].clone();
        }
        cur = page.get("next_cursor").cloned().unwrap_or(Value::Null);
    }
    ensure!(rebuilt == body && extra == "kept intact", "extra={extra}");
    let (mut by_field, mut fcur) = (String::new(), Value::Null);
    loop {
        let mut args = json!({"workspace":w.ws,"address":"requirement:huge","fields":["body"]});
        if !fcur.is_null() {
            args["cursor"] = fcur.clone();
        }
        let page = mcp_8kb(&w, &w.bot, "joppa_objects", args).await?;
        by_field.push_str(page["body"].as_str().unwrap_or_default());
        match page.get("next_cursor") {
            Some(next) if next.is_string() => fcur = next.clone(),
            _ => break,
        }
    }
    ensure!(by_field == body, "fields body mismatch");
    let (mut short_files, mut file_cur) = (Vec::new(), Value::Null);
    loop {
        let mut args = json!({"workspace":w.ws,"address":"requirement:huge","fields":["files"]});
        if !file_cur.is_null() {
            args["cursor"] = file_cur.clone();
        }
        let page = mcp_8kb(&w, &w.bot, "joppa_objects", args).await?;
        short_files.extend(page["files"].as_array().cloned().unwrap_or_default());
        match page.get("next_cursor") {
            Some(next) if next.is_string() => file_cur = next.clone(),
            _ => break,
        }
    }
    ensure!(
        short_files.len() == 300,
        "short_files={}",
        short_files.len()
    );
    Ok(())
}

// ac:1r4m7u74
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn joppa_tree_filters_by_kind_and_section_and_pages_large_schemas_within_8192_wire_bytes()
-> Result<()> {
    let w = record_world::world(&[]).await?;
    install_large_schema(&w).await?;
    let (mut all_types, mut cur, mut pages) = (Vec::<String>::new(), Value::Null, 0usize);
    loop {
        let mut args = json!({"workspace":w.ws});
        if !cur.is_null() {
            args["cursor"] = cur.clone();
        }
        let page = mcp_8kb(&w, &w.bot, "joppa_tree", args).await?;
        if pages == 0 {
            ensure!(
                page["schema"]["priorities"].is_array()
                    && page["schema"]["relations"].is_object()
                    && page["schema"]["test_results"].is_object()
                    && page["next_cursor"].is_string(),
                "{page}"
            );
        }
        pages += 1;
        for (k, _) in page["schema"]["types"].as_object().into_iter().flatten() {
            all_types.push(k.clone());
        }
        match page.get("next_cursor") {
            Some(next) if next.is_string() => cur = next.clone(),
            _ => break,
        }
    }
    let mut sorted = all_types.clone();
    sorted.sort();
    ensure!(
        pages >= 2 && all_types == sorted && all_types.len() >= 21,
        "{all_types:?}"
    );
    let only_ac = mcp_8kb(
        &w,
        &w.bot,
        "joppa_tree",
        json!({"workspace":w.ws,"kind":"ac"}),
    )
    .await?;
    ensure!(
        only_ac["schema"]["types"].as_object().map(Map::len) == Some(1)
            && only_ac["schema"]["types"]["ac"].is_object(),
        "{only_ac}"
    );
    let rels = mcp_8kb(
        &w,
        &w.bot,
        "joppa_tree",
        json!({"workspace":w.ws,"section":"relations"}),
    )
    .await?;
    ensure!(
        rels["schema"]["relations"].is_object() && rels["schema"].get("types").is_none(),
        "{rels}"
    );
    let nope = w.mcp(&w.bot, "joppa_tree", json!({"kind":"nope"})).await?;
    ensure!(nope == Err("unknown type nope".into()), "{nope:?}");
    Ok(())
}
