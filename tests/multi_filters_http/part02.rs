// Part 2 of tests/multi_filters_http.rs: owner/assignee lists, public item IDs, HTTP comma
// query strings, joppa_search filter parity, invalid list refusals, and tools/list budget.

// ac:vqru4rkb
// test:katsux4y
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn multi_filters_boundary_owners_assignees_item_ids_http_and_search() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let stamp = seed_multi(&w).await?;

    let roots_all = json!(["domain:d1", "domain:d2", "domain:d3", "tech:t1"]);
    let by_owners = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"parent": roots_all, "depth": 2, "kind": "ac", "owner": ["owner", "alex"]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        addrs(&by_owners, false) == ["ac:d1", "ac:d2", "ac:t1"],
        "unexpected owner list result: {by_owners}"
    );

    let by_assignees = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"parent": roots_all, "depth": 2, "kind": "ac", "assignee": ["", "lane1"]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        addrs(&by_assignees, false) == ["ac:d1", "ac:d3", "ac:t1"],
        "unexpected assignee list result: {by_assignees}"
    );

    // Resolve public item IDs inside parent arrays, workspace inference, and tiers[*].parent.
    let d1_id = http_ok(&w, "objects", &[("address".into(), "domain:d1".into())]).await?["item_id"]
        .as_str()
        .context("d1 item_id")?
        .to_owned();
    let t1_id = http_ok(&w, "objects", &[("address".into(), "tech:t1".into())]).await?["item_id"]
        .as_str()
        .context("t1 item_id")?
        .to_owned();

    let inferred = mcp_bare(
        &w,
        "tools/call",
        "joppa_objects",
        json!({"parent": [&d1_id, &t1_id], "depth": 2, "kind": "ac"}),
    )
    .await?;
    let inferred_body: Value = serde_json::from_str(
        inferred["result"]["content"][0]["text"]
            .as_str()
            .context("inferred text")?,
    )?;
    ensure!(
        addrs(&inferred_body, false) == ["ac:d1", "ac:t1"],
        "public item ID parent list failed: {inferred_body}"
    );

    let tier_ids = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"kind": "ac", "tiers": [{"parent": [&d1_id, &t1_id], "depth": 2}]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        addrs(&tier_ids, false) == ["ac:d1", "ac:t1"],
        "tiers public item ID parent list failed: {tier_ids}"
    );

    // HTTP comma-separated parent, owner, and assignee on /objects and /search.
    joppa::store::search::build_now(&w.pool, &w.ws).await?;
    let q = vec![
        ("parent".into(), "domain:d1,domain:d2,tech:t1".into()),
        ("depth".into(), "2".into()),
        ("kind".into(), "ac".into()),
        ("owner".into(), "owner,alex".into()),
        ("assignee".into(), ",lane1".into()),
    ];
    let web_obj = http_ok(&w, "objects", &q).await?;
    ensure!(
        addrs(&web_obj, false) == ["ac:d1", "ac:t1"],
        "HTTP /objects comma filters failed: {web_obj}"
    );
    let mut sq = q;
    sq.push(("q".into(), "multirootprobe".into()));
    let web_search = http_ok(&w, "search", &sq).await?;
    ensure!(
        addrs(&web_search, false) == ["ac:d1", "ac:t1"],
        "HTTP /search comma filters failed: {web_search}"
    );

    // MCP joppa_search accepts parent list + changed + empty + filled.
    let mcp_s1 = w
        .mcp(
            &w.bot,
            "joppa_search",
            json!({
                "query": "multirootprobe",
                "parent": [&d1_id, "domain:d2", "tech:t1"],
                "depth": 2,
                "kind": "ac",
                "changed": {"field": "stage", "gte": stamp},
                "empty": ["assignee"]
            }),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        addrs(&mcp_s1, false) == ["ac:d1"],
        "joppa_search empty+changed+parent list failed: {mcp_s1}"
    );

    let mcp_s2 = w
        .mcp(
            &w.bot,
            "joppa_search",
            json!({
                "query": "multirootprobe",
                "parent": ["domain:d1", "domain:d2", "tech:t1"],
                "depth": 2,
                "kind": "ac",
                "filled": ["assignee"]
            }),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        addrs(&mcp_s2, false) == ["ac:d2", "ac:t1"],
        "joppa_search filled+parent list failed: {mcp_s2}"
    );
    Ok(())
}

// ac:vqru4rkb
// test:fhkwkge5
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn multi_filters_off_nominal_invalid_lists_and_tools_budget() -> Result<()> {
    let w = record_world::world(&[]).await?;
    for bad in [
        json!({"parent": []}),
        json!({"parent": [""]}),
        json!({"parent": [7]}),
        json!({"owner": []}),
        json!({"owner": [""]}),
        json!({"owner": [false]}),
        json!({"assignee": []}),
        json!({"assignee": [99]}),
    ] {
        let obj_err = w.mcp(&w.bot, "joppa_objects", bad.clone()).await?;
        ensure!(obj_err.is_err(), "expected joppa_objects error on {bad}");
        let mut s_bad = bad;
        s_bad["query"] = json!("probe");
        let s_err = w.mcp(&w.bot, "joppa_search", s_bad.clone()).await?;
        ensure!(s_err.is_err(), "expected joppa_search error on {s_bad}");
    }

    let raw = w
        .http
        .post(format!("{}/mcp", w.root))
        .bearer_auth(&w.bot)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
        .send()
        .await?
        .text()
        .await?;
    ensure!(
        raw.len() <= 13_950,
        "tools/list exceeded 13950 bytes: {}",
        raw.len()
    );
    let parsed: Value = serde_json::from_str(&raw)?;
    let tools = parsed["result"]["tools"].as_array().context("tools")?;
    for tool_name in ["joppa_objects", "joppa_search"] {
        let t = tools
            .iter()
            .find(|t| t["name"] == tool_name)
            .context(tool_name)?;
        let props = &t["inputSchema"]["properties"];
        for key in ["parent", "owner", "assignee"] {
            ensure!(
                props[key]["type"] == json!(["string", "array"]),
                "{tool_name}.{key} type: {}",
                props[key]
            );
        }
        for key in ["changed", "empty", "filled"] {
            ensure!(
                props.get(key).is_some(),
                "{tool_name} missing {key}: {props}"
            );
        }
    }
    Ok(())
}
