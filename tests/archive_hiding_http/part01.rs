// Part 1 of tests/archive_hiding_http.rs: single and multi-address reads.

// ac:removal-is-archiving-ac4
// test:e7kskztg
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn archived_single_address_requires_all_versions_except_explicit_revision() -> Result<()> {
    let w = relations_world::world(&[]).await?;
    let cap =
        json!({"title":"Capability","role":"group","status":"children","root":true,"parents":[]});
    schema(&w, json!({"put_types":{"capability":cap}}))
        .await?
        .map_err(msg)?;
    saved(&w, "capability:c", 0, json!({"title":"Cap C"})).await?;
    archive(&w, "capability:c").await?;

    let want = "archived object capability:c: send all_versions true to read it";
    let mcp_err = w
        .mcp(&w.bot, "joppa_objects", json!({"address":"capability:c"}))
        .await?;
    ensure!(mcp_err == Err(want.into()), "MCP default read: {mcp_err:?}");
    let (code, web_err) = http_get(&w, &[("address", "capability:c")]).await?;
    ensure!(
        (400..500).contains(&code) && web_err.contains(want),
        "HTTP default read: {code} {web_err}"
    );

    let mcp_all = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"address":"capability:c","all_versions":true}),
        )
        .await?
        .map_err(msg)?;
    ensure!(
        mcp_all["present"] == false && mcp_all["revision"] == 2,
        "MCP all_versions: {mcp_all}"
    );
    let web_all = http_json(&w, &[("address", "capability:c"), ("all_versions", "true")]).await?;
    ensure!(
        web_all["document"]["present"] == false && web_all["current_revision"] == 2,
        "HTTP all_versions: {web_all}"
    );

    let mcp_rev = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"address":"capability:c","revision":1}),
        )
        .await?
        .map_err(msg)?;
    ensure!(
        mcp_rev["revision"] == 1 && mcp_rev["current_revision"] == 2,
        "MCP rev 1: {mcp_rev}"
    );
    let web_rev = http_json(&w, &[("address", "capability:c"), ("revision", "1")]).await?;
    ensure!(
        web_rev["document"]["revision"] == 1 && web_rev["document"]["present"] == true,
        "HTTP rev 1: {web_rev}"
    );
    Ok(())
}

// ac:p5tjmtku
// test:p34zzz56
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn address_batch_lists_archived_separately_and_returns_it_with_all_versions() -> Result<()> {
    let w = relations_world::world(&[]).await?;
    saved(
        &w,
        "doc:a",
        0,
        json!({"title":"Live A","body":"Visible text"}),
    )
    .await?;
    saved(
        &w,
        "doc:b",
        0,
        json!({"title":"SecretTitleB","body":"SecretBodyB"}),
    )
    .await?;
    archive(&w, "doc:b").await?;
    let asked = "doc:a,doc:b,doc:missing";

    let mcp_def = w
        .mcp(&w.bot, "joppa_objects", json!({"address":asked}))
        .await?
        .map_err(msg)?;
    let web_def = http_json(&w, &[("address", asked)]).await?;
    for (label, reply) in [("MCP", &mcp_def), ("HTTP", &web_def)] {
        let items = reply["items"].as_array().context("items")?;
        ensure!(
            items.len() == 1 && items[0]["address"] == "doc:a",
            "{label} items: {reply}"
        );
        ensure!(
            reply["archived"] == json!(["doc:b"]) && reply["missing"] == json!(["doc:missing"]),
            "{label} archived/missing: {reply}"
        );
        ensure!(
            !reply.to_string().contains("Secret"),
            "{label} leaked archived fields: {reply}"
        );
    }

    let mcp_all = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"address":asked,"all_versions":true}),
        )
        .await?
        .map_err(msg)?;
    let web_all = http_json(&w, &[("address", asked), ("all_versions", "true")]).await?;
    for (label, reply) in [("MCP", &mcp_all), ("HTTP", &web_all)] {
        let items = reply["items"].as_array().context("items")?;
        ensure!(
            items.len() == 2 && items[0]["address"] == "doc:a" && items[1]["address"] == "doc:b",
            "{label} items: {reply}"
        );
        ensure!(
            items[1]["present"] == false
                && reply["missing"] == json!(["doc:missing"])
                && reply.get("archived").is_none(),
            "{label} keys: {reply}"
        );
    }
    Ok(())
}
