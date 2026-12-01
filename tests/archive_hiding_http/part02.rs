// Part 2 of tests/archive_hiding_http.rs: relation reads and restore (ac:3n0ybm5p).

// ac:3n0ybm5p
// test:pcw6xnp0
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn relation_reads_hide_archived_endpoints_until_all_versions_or_restore() -> Result<()> {
    let w = relations_world::world(&[]).await?;
    declare(&w, &[("swap", "Swap")]).await?;
    saved(&w, "doc:l", 0, json!({})).await?;
    saved(&w, "doc:z", 0, json!({})).await?;
    let both_to = |targets: &[&str]| {
        let edges: Vec<Value> = targets.iter().map(|t| json!({"to":t})).collect();
        json!({"related":{"edges":edges},"swap":{"edges":edges}})
    };
    saved(&w, "doc:n", 0, json!({"relations":both_to(&["doc:l", "doc:z"])})).await?;
    saved(&w, "doc:w", 0, json!({"relations":both_to(&["doc:n"])})).await?;
    archive(&w, "doc:z").await?;
    archive(&w, "doc:w").await?;

    let mcp_obj = async |args: Value| w.mcp(&w.bot, "joppa_objects", args).await?.map_err(msg);
    let find_item = |p: &Value, addr: &str| -> Result<Value> {
        p["items"]
            .as_array()
            .context("items")?
            .iter()
            .find(|i| i["address"] == addr)
            .cloned()
            .context("missing item")
    };

    // Without all_versions, Z and W stay hidden across relations_of, related_to, in_relation, and address.
    let mcp_rof = mcp_obj(json!({"relations_of":"doc:n","relation":"swap"})).await?;
    let web_rof = http_json(&w, &[("relations_of", "doc:n"), ("relation", "swap")]).await?;
    ensure!(
        item_addrs(&mcp_rof) == ["doc:l"]
            && mcp_rof["total"] == 1
            && item_addrs(&web_rof) == ["doc:l"]
            && web_rof["total"] == 1
    );

    let mcp_rel = mcp_obj(json!({"related_to":"doc:n"})).await?;
    let web_rel = http_json(&w, &[("related_to", "doc:n")]).await?;
    ensure!(
        item_addrs(&mcp_rel) == ["doc:l"]
            && mcp_rel["total"] == 1
            && item_addrs(&web_rel) == ["doc:l"]
            && web_rel["total"] == 1
    );

    let mcp_inr = mcp_obj(json!({"in_relation":"swap","fields":["title","relations.swap"]})).await?;
    let web_inr = http_json(&w, &[("in_relation", "swap"), ("fields", "title,relations")]).await?;
    for p in [&mcp_inr, &web_inr] {
        ensure!(
            item_addrs(p) == ["doc:l", "doc:n"] && p["total"] == 2,
            "in_relation default: {p}"
        );
        ensure!(
            edge_targets(&find_item(p, "doc:n")?, "swap") == ["doc:l"],
            "N edges default: {p}"
        );
    }

    let mcp_n = mcp_obj(json!({"address":"doc:n"})).await?;
    let web_n = http_json(&w, &[("address", "doc:n")]).await?;
    ensure!(
        edge_targets(&mcp_n, "swap") == ["doc:l"]
            && mcp_n.get("relation_groups").is_none()
            && edge_targets(&web_n, "swap") == ["doc:l"]
    );
    ensure!(
        !web_n["relation_groups"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|g| g["direction"] == "incoming")
    );

    // With all_versions true, Z and W return with present false across every relation read.
    let mcp_rof_all =
        mcp_obj(json!({"relations_of":"doc:n","relation":"swap","all_versions":true})).await?;
    let web_rof_all = http_json(
        &w,
        &[("relations_of", "doc:n"), ("relation", "swap"), ("all_versions", "true")],
    )
    .await?;
    let mcp_rel_all = mcp_obj(json!({"related_to":"doc:n","all_versions":true})).await?;
    let web_rel_all = http_json(&w, &[("related_to", "doc:n"), ("all_versions", "true")]).await?;
    for p in [&mcp_rof_all, &web_rof_all, &mcp_rel_all, &web_rel_all] {
        ensure!(item_addrs(p) == ["doc:l", "doc:w", "doc:z"] && p["total"] == 3);
        for arch in ["doc:w", "doc:z"] {
            ensure!(find_item(p, arch)?["present"] == false);
        }
    }

    let mcp_inr_plain = mcp_obj(json!({"in_relation":"swap","all_versions":true})).await?;
    ensure!(
        item_addrs(&mcp_inr_plain) == ["doc:l", "doc:n", "doc:w", "doc:z"]
            && mcp_inr_plain["total"] == 4
            && find_item(&mcp_inr_plain, "doc:z")?["present"] == false
    );

    let mcp_inr_all = mcp_obj(
        json!({"in_relation":"swap","all_versions":true,"fields":["title","present","relations.swap"]}),
    )
    .await?;
    let web_inr_all = http_json(
        &w,
        &[
            ("in_relation", "swap"),
            ("all_versions", "true"),
            ("fields", "title,present,relations"),
        ],
    )
    .await?;
    for p in [&mcp_inr_all, &web_inr_all] {
        ensure!(item_addrs(p) == ["doc:l", "doc:n", "doc:w", "doc:z"] && p["total"] == 4);
        ensure!(edge_targets(&find_item(p, "doc:n")?, "swap") == ["doc:l", "doc:z"]);
        ensure!(find_item(p, "doc:z")?["present"] == false);
    }

    let mcp_n_all = mcp_obj(json!({"address":"doc:n","all_versions":true})).await?;
    let web_n_all = http_json(&w, &[("address", "doc:n"), ("all_versions", "true")]).await?;
    for r in [&mcp_n_all, &web_n_all] {
        ensure!(edge_targets(r, "swap") == ["doc:l", "doc:z"]);
        let z_edge = r["relations"]["swap"]["edges"]
            .as_array()
            .context("edges")?
            .iter()
            .find(|e| e["to"] == "doc:z")
            .context("z edge")?;
        ensure!(z_edge["present"] == false);
    }
    ensure!(
        mcp_n_all["relation_groups"]
            .as_array()
            .context("groups")?
            .contains(&json!({"relation":"swap","kind":"doc","count":1}))
    );
    ensure!(
        web_n_all["relation_groups"]
            .as_array()
            .context("groups")?
            .contains(&json!({"direction":"incoming","relation":"swap","kind":"doc","count":1}))
    );

    // Restoring Z makes the stored edge N -> Z visible again without all_versions.
    let z_rev = stored(&w, "doc:z").await?.0;
    w.command(
        &w.owner,
        json!({"op":"restore_object","target":"doc:z","revision":z_rev,"reason":"Restore Z"}),
    )
    .await?
    .map_err(msg)?;
    let mcp_restored = mcp_obj(json!({"address":"doc:n"})).await?;
    let web_restored = http_json(&w, &[("address", "doc:n")]).await?;
    ensure!(
        edge_targets(&mcp_restored, "swap") == ["doc:l", "doc:z"]
            && edge_targets(&web_restored, "swap") == ["doc:l", "doc:z"]
    );
    let rof_restored = mcp_obj(json!({"relations_of":"doc:n","relation":"swap"})).await?;
    ensure!(item_addrs(&rof_restored) == ["doc:l", "doc:z"] && rof_restored["total"] == 2);
    Ok(())
}
