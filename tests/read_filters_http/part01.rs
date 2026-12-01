// Part 1 of tests/read_filters_http.rs: changed filter tests (ac:nj6lu2qg).

// ac:nj6lu2qg
// test:u7e41r8h
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn changed_keeps_nodes_by_last_field_change_time_across_modes() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let rev = w
        .mcp(&w.owner, "joppa_tree", json!({}))
        .await?
        .map_err(anyhow::Error::msg)?["schema"]["revision"]
        .clone();
    let doc = json!({"title":"Work","role":"document","status":"none","root":true,"parents":[]});
    w.command(
        &w.owner,
        json!({"op":"set_tree_schema","revision":rev,"put_types":{"work":doc},"reason":"Add work"}),
    )
    .await?
    .map_err(anyhow::Error::msg)?;
    let save = async |id: &str, rev: u64, clean: bool, data: Value| -> Result<()> {
        let mut cmd = json!({"op":"save_object","kind":"work","id":id,"revision":rev,"parent":null,"data":data,"reason":"Seed"});
        if clean {
            cmd["clean"] = json!(true);
        }
        w.command(&w.bot, cmd).await?.map_err(anyhow::Error::msg)?;
        Ok(())
    };
    save(
        "n2",
        0,
        false,
        json!({"title":"B two","owner":"owner","body":"Changedword","stage":"done"}),
    )
    .await?;
    save(
        "n1",
        0,
        false,
        json!({"title":"A one","owner":"owner","body":"Changedword","stage":"open"}),
    )
    .await?;
    save(
        "n4",
        0,
        false,
        json!({"title":"D four","owner":"owner","body":"Changedword","stage":"open"}),
    )
    .await?;
    let t1 = mark_time(&w).await?;
    save("n1", 1, false, json!({"stage":"done"})).await?;
    save(
        "n3",
        0,
        false,
        json!({"title":"C three","owner":"owner","body":"Changedword","stage":"done"}),
    )
    .await?;
    save(
        "n4",
        1,
        true,
        json!({"title":"D four","owner":"owner","body":"Changedword"}),
    )
    .await?;
    let t2 = mark_time(&w).await?;
    save("n2", 1, false, json!({"title":"Z two","stage":"done"})).await?;
    store::search_pending::pass(&w.pool).await?;

    let gte_t1 = json!({"field":"stage","gte":t1});
    ensure!(
        same_four(&w, json!({"kind":"work","changed":gte_t1}), "Changedword").await?
            == ["work:n1", "work:n3", "work:n4"]
    );
    ensure!(
        same_four(
            &w,
            json!({"kind":"work","data":{"stage":"done"},"changed":gte_t1}),
            "Changedword"
        )
        .await?
            == ["work:n1", "work:n3"]
    );
    ensure!(
        same_four(
            &w,
            json!({"kind":"work","changed":{"field":"stage","lt":t1}}),
            "Changedword"
        )
        .await?
            == ["work:n2"]
    );
    ensure!(
        same_four(
            &w,
            json!({"kind":"work","changed":{"field":"stage","gt":t1,"lte":t2}}),
            "Changedword"
        )
        .await?
            == ["work:n1", "work:n3", "work:n4"]
    );
    ensure!(
        same_four(
            &w,
            json!({"kind":"work","changed":{"field":"title","gte":t2}}),
            "Changedword"
        )
        .await?
            == ["work:n2"]
    );

    for args in [
        json!({"kind":"work","changed":gte_t1,"count":true}),
        json!({"kind":"work","changed":gte_t1,"group_by":["stage"]}),
    ] {
        let mcp = w
            .mcp(&w.bot, "joppa_objects", args.clone())
            .await?
            .map_err(anyhow::Error::msg)?;
        let web = http_ok(&w, "objects", &pairs(&args)).await?;
        ensure!(
            mcp["total"] == 3 && web["total"] == 3 && mcp == web,
            "{args}: {mcp} {web}"
        );
    }
    let ord = json!({"kind":"work","changed":gte_t1,"order":"title desc"});
    let mcp_ord = w
        .mcp(&w.bot, "joppa_objects", ord.clone())
        .await?
        .map_err(anyhow::Error::msg)?;
    let web_ord = http_ok(&w, "objects", &pairs(&ord)).await?;
    ensure!(
        addrs(&mcp_ord, true) == ["work:n4", "work:n3", "work:n1"]
            && addrs(&web_ord, true) == ["work:n4", "work:n3", "work:n1"]
    );

    let tiered = json!({"kind":"work","tiers":[{"changed":gte_t1}]});
    let mcp_t = w
        .mcp(&w.bot, "joppa_objects", tiered.clone())
        .await?
        .map_err(anyhow::Error::msg)?;
    let web_t = http_ok(&w, "objects", &pairs(&tiered)).await?;
    ensure!(
        addrs(&mcp_t, false) == ["work:n1", "work:n3", "work:n4"]
            && addrs(&web_t, false) == ["work:n1", "work:n3", "work:n4"]
    );
    Ok(())
}

// ac:nj6lu2qg
// test:l6njmm0y
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn changed_refuses_missing_bound_unknown_key_bad_time_and_bad_field() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let bound_msg = "changed takes field and at least one of gt, gte, lt and lte";
    for (bad, needle) in [
        (json!({"field":"stage"}), bound_msg),
        (
            json!({"field":"stage","foo":"2026-12-01T00:00:00Z"}),
            bound_msg,
        ),
        (json!({"field":"stage","gte":"not-a-time"}), bound_msg),
        (
            json!({"field":"bad.name","gte":"2026-12-01T00:00:00Z"}),
            "changed field must be a data field name",
        ),
    ] {
        let mcp = w
            .mcp(&w.bot, "joppa_objects", json!({"changed":bad}))
            .await?;
        ensure!(
            mcp.as_ref().is_err_and(|e| e.contains(needle)),
            "MCP {bad}: {mcp:?}"
        );
        let raw = bad.to_string();
        let web = http_err(&w, &[("changed", raw.as_str())]).await?;
        ensure!(web.contains(needle), "HTTP {bad}: {web}");
    }
    Ok(())
}
