// Part 2 of tests/mcp_8kb_budget_http.rs.
use super::*;

// ac:vtmb9i5r
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn joppa_help_pages_markdown_subsections_and_save_examples_within_8192_wire_bytes()
-> Result<()> {
    let w = record_world::world(&[]).await?;
    install_large_schema(&w).await?;
    for (sec, expected) in [
        ("objects", include_str!("../../docs/objects.md")),
        ("search", include_str!("../../docs/search.md")),
    ] {
        let (mut text, mut cur, mut pages) = (String::new(), Value::Null, 0usize);
        loop {
            let mut args = json!({"section":sec});
            if !cur.is_null() {
                args["cursor"] = cur.clone();
            }
            let page = mcp_8kb(&w, &w.bot, "joppa_help", args).await?;
            pages += 1;
            text.push_str(page[sec].as_str().unwrap_or_default());
            match page.get("next_cursor") {
                Some(next) if next.is_string() => cur = next.clone(),
                _ => break,
            }
        }
        ensure!(pages >= 2 && text == expected, "{sec}: pages={pages}");
    }
    let (mut examples, mut cur, mut epages) = (Map::new(), Value::Null, 0usize);
    loop {
        let mut args = json!({"workspace":w.ws,"section":"examples"});
        if !cur.is_null() {
            args["cursor"] = cur.clone();
        }
        let page = mcp_8kb(&w, &w.bot, "joppa_help", args).await?;
        epages += 1;
        for (k, v) in page["examples"].as_object().into_iter().flatten() {
            examples.insert(k.clone(), v.clone());
        }
        match page.get("next_cursor") {
            Some(next) if next.is_string() => cur = next.clone(),
            _ => break,
        }
    }
    ensure!(
        epages >= 2 && examples.contains_key("custom_17"),
        "epages={epages}"
    );
    let bad = w
        .mcp(
            &w.bot,
            "joppa_help",
            json!({"section":"objects","cursor":"999"}),
        )
        .await?;
    ensure!(
        bad == Err("invalid help cursor, start again without cursor".into()),
        "{bad:?}"
    );
    Ok(())
}

// ac:68vxsv8z
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn joppa_batch_compacts_large_receipts_and_joppa_record_results_pages_unbound_within_8192_bytes()
-> Result<()> {
    let w = record_world::world(&[]).await?;
    let ops: Vec<Value> = (0..100)
        .map(|i| {
            json!({"command":{"op":"save_object","kind":"ac","id":format!("b{i:03}"),"revision":0,
                "parent":"requirement:r","data":{"title":format!("Batch {i:03}"),"owner":"owner"},
                "reason":"Batch 100"}})
        })
        .collect();
    let batch = mcp_8kb(
        &w,
        &w.bot,
        "joppa_batch",
        json!({"workspace":w.ws,"request_id":"batch-100-8kb","operations":ops}),
    )
    .await?;
    let results = batch["results"].as_array().context("results")?;
    ensure!(
        results.len() == 100
            && results[0]["object"]["address"] == "ac:b000"
            && results[99]["object"]["revision"] == 1,
        "{batch}"
    );
    let before = mcp_8kb(&w, &w.bot, "joppa_history", json!({"workspace":w.ws})).await?["total"]
        .as_u64()
        .unwrap_or(0);
    let names: Vec<String> = (0..200)
        .map(|i| format!("tests/unbound_suite.rs > scenario_number_{i:03}_with_descriptive_business_outcome_text"))
        .collect();
    let payload: Vec<Value> = names
        .iter()
        .map(|n| json!({"test": n, "status": "pass"}))
        .collect();
    let (mut got, mut cur, mut pages) = (Vec::new(), Value::Null, 0usize);
    loop {
        let mut args = json!({"workspace":w.ws,"commit":"a".repeat(40),"results":&payload});
        if !cur.is_null() {
            args["cursor"] = cur.clone();
        }
        let page = mcp_8kb(&w, &w.bot, "joppa_record_results", args).await?;
        pages += 1;
        ensure!(page["unbound_total"] == 200, "{page}");
        got.extend(
            page["unbound"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned)),
        );
        match page.get("next_cursor") {
            Some(next) if next.is_string() => cur = next.clone(),
            _ => break,
        }
    }
    let after = mcp_8kb(&w, &w.bot, "joppa_history", json!({"workspace":w.ws})).await?["total"]
        .as_u64()
        .unwrap_or(0);
    ensure!(
        pages >= 2 && got == names && after == before + 1,
        "pages={pages} got={} before={before} after={after}",
        got.len()
    );
    Ok(())
}
