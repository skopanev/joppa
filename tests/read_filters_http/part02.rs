// Part 2 of tests/read_filters_http.rs: empty and filled filter tests (ac:msaue4cc).

// ac:msaue4cc
// test:89eqa1zg
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn empty_and_filled_match_scalars_containers_paths_and_computed_fields() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let tree = w
        .mcp(&w.owner, "joppa_tree", json!({}))
        .await?
        .map_err(anyhow::Error::msg)?;
    let rev = tree["schema"]["revision"].as_u64().context("rev")?;
    let put = json!({
        "source":{"title":"Source","role":"document","status":"none","root":true,"parents":[],"source":true},
        "item":{"title":"Item","role":"document","status":"none","root":true,"parents":[]},
        "requirement":{"title":"Req","role":"requirement","status":"children","root":true,"parents":[],"references":{"sources":{"target":"source","title":"Sources","multiple":true,"from":"children"}}},
        "ac":{"title":"AC","role":"ac","status":"children","parents":["requirement"],"references":{"sources":{"target":"source","title":"Sources","multiple":true,"required":false}}}
    });
    w.command(
        &w.owner,
        json!({"op":"set_tree_schema","revision":rev,"put_types":put,"reason":"Configure sources"}),
    )
    .await?
    .map_err(anyhow::Error::msg)?;
    let save = async |kind: &str, id: &str, parent: Value, extra: Value| -> Result<()> {
        let mut data = json!({"title":id,"owner":"owner","body":"Presenceword"});
        for (k, v) in extra.as_object().into_iter().flatten() {
            data[k] = v.clone();
        }
        w.command(&w.bot, json!({"op":"save_object","kind":kind,"id":id,"revision":0,"parent":parent,"data":data,"reason":"Seed"})).await?.map_err(anyhow::Error::msg)?;
        Ok(())
    };
    save("source", "a", Value::Null, json!({})).await?;
    save("requirement", "re", Value::Null, json!({})).await?;
    save("ac", "ae", json!("requirement:re"), json!({})).await?;
    save("requirement", "rf", Value::Null, json!({})).await?;
    save(
        "ac",
        "af",
        json!("requirement:rf"),
        json!({"sources":["source:a"]}),
    )
    .await?;
    for (id, extra) in [
        ("s_absent", json!({})),
        ("s_null", json!({"sources":null})),
        ("s_str", json!({"sources":""})),
        ("s_arr", json!({"sources":[]})),
        ("s_map", json!({"sources":{},"meta":{}})),
        (
            "s_ref",
            json!({"sources":["source:a"],"count_val":0,"flag":false,"meta":{"b":"ok"}}),
        ),
        (
            "s_zero",
            json!({"sources":0,"count_val":0,"flag":false,"meta":{"b":""}}),
        ),
        ("s_false", json!({"sources":false,"count_val":1})),
    ] {
        save("item", id, Value::Null, extra).await?;
    }
    let r_rev = w.object("requirement:r").await?["revision"].clone();
    w.command(&w.bot, json!({"op":"save_object","kind":"requirement","id":"r","revision":r_rev,"parent":null,"data":{"body":"Presenceword"},"reason":"Word"})).await?.map_err(anyhow::Error::msg)?;
    store::search_pending::pass(&w.pool).await?;

    let check = async |f: Value, want: &[&str]| -> Result<()> {
        ensure!(same_four(&w, f, "Presenceword").await? == want);
        Ok(())
    };
    check(
        json!({"kind":"item","empty":["sources"]}),
        &["item:s_absent", "item:s_arr", "item:s_map", "item:s_null", "item:s_str"],
    )
    .await?;
    check(
        json!({"kind":"item","filled":["sources"]}),
        &["item:s_false", "item:s_ref", "item:s_zero"],
    )
    .await?;
    check(
        json!({"kind":"requirement","empty":["sources"]}),
        &["requirement:r", "requirement:re"],
    )
    .await?;
    check(
        json!({"kind":"requirement","filled":["sources"]}),
        &["requirement:rf"],
    )
    .await?;
    check(json!({"kind":"item","filled":["meta.b"]}), &["item:s_ref"]).await?;
    ensure!(
        same_four(&w, json!({"kind":"item","empty":["meta.b"]}), "Presenceword")
            .await?
            .len()
            == 7
    );
    check(
        json!({"kind":"item","filled":["count_val","flag"]}),
        &["item:s_ref", "item:s_zero"],
    )
    .await?;

    let json_q = [
        ("kind".into(), "item".into()),
        ("filled".into(), "[\"sources\"]".into()),
    ];
    ensure!(
        addrs(&http_ok(&w, "objects", &json_q).await?, false)
            == ["item:s_false", "item:s_ref", "item:s_zero"]
    );
    for extra in [
        json!({"count":true}),
        json!({"group_by":["owner"]}),
        json!({"order":"title desc"}),
        json!({"tiers":[{"filled":["sources"]}]}),
    ] {
        let mut args = if extra.get("tiers").is_some() {
            json!({"kind":"item"})
        } else {
            json!({"kind":"item","filled":["sources"]})
        };
        for (k, v) in extra.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        let mcp = w
            .mcp(&w.bot, "joppa_objects", args.clone())
            .await?
            .map_err(anyhow::Error::msg)?;
        let web = http_ok(&w, "objects", &pairs(&args)).await?;
        ensure!(
            mcp["total"] == 3 && web["total"] == 3,
            "{args}: {mcp} {web}"
        );
    }
    Ok(())
}

// ac:msaue4cc
// test:hhc7chyb
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn empty_and_filled_refuse_empty_list_non_list_and_invalid_key() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let msg = "takes a list of 1 to 100 data field names or dotted paths";
    for (mcp_args, q_key, q_val) in [
        (json!({"empty":[]}), "empty", "[]"),
        (json!({"filled":{"a":1}}), "filled", "{\"a\":1}"),
        (json!({"empty":["bad$key"]}), "empty", "[\"bad$key\"]"),
    ] {
        let mcp = w.mcp(&w.bot, "joppa_objects", mcp_args.clone()).await?;
        ensure!(
            mcp.as_ref().is_err_and(|e| e.contains(msg)),
            "MCP {mcp_args}: {mcp:?}"
        );
        let web = http_err(&w, &[(q_key, q_val)]).await?;
        ensure!(web.contains(msg), "HTTP {q_key}={q_val}: {web}");
    }
    Ok(())
}
