// Part 28 of tests/reports_http.rs, included there, so the test names stay unchanged.

// check-list-frozen-ac3
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn frozen_f6_an_archived_red_sibling_keeps_a_green() -> Result<()> {
    let w = world().await?;
    let p = frozen(&w).await?;
    let before = p.ac_tests("criterion:a").await?;
    // R shows the red tone of B before the archive.
    let r = p.get("/objects?address=spec:r".into()).await?;
    ensure!(r["signal"]["tone"] == "red", "{r}");
    // A criterion with a present test node cannot be archived, so its test node goes first.
    bind_at(&w.http, &p.base(), &w.owner, "criterion:b", &[]).await?;
    let revision = p.revision("criterion:b").await?;
    p.post_command(&w.owner, json!({"op":"archive_object","target":"criterion:b","revision":revision,"reason":"Drop the red criterion"})).await?;
    // An archive resets only the criteria at and below the archived object.
    p.kept(&before).await?;
    let r = p
        .mcp_read("joppa_objects", json!({"address":"spec:r"}))
        .await?;
    // The archived B does not count, so R shows the green tone of A.
    ensure!(r["status"]["tone"] == "green", "MCP joppa_objects R: {r}");
    Ok(())
}

// check-list-frozen-ac3
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn frozen_f6_control_an_archived_inbox_signal_keeps_a_green() -> Result<()> {
    let w = world().await?;
    let p = frozen(&w).await?;
    p.signal().await?;
    let before = p.ac_tests("criterion:a").await?;
    p.post_command(
        &w.owner,
        json!({"op":"archive_object","target":"signal:s","revision":1,"reason":"Drop the signal"}),
    )
    .await?;
    p.kept(&before).await
}

// check-list-frozen-ac3
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn frozen_f8_only_a_record_after_the_change_makes_a_green() -> Result<()> {
    let w = world().await?;
    let p = frozen(&w).await?;
    let before = p.ac_tests("criterion:a").await?;
    let b = p.ac_tests("criterion:b").await?;
    p.change_a().await?;
    // Control: the record from before the change does not count.
    p.reset(&before).await?;
    // Control: a record after the change that misses a listed test stays blue.
    p.record("c2c2c2c", outcomes(&[("opens", "pass")])).await?;
    let s = p.ac_tests("criterion:a").await?;
    ensure!(s["status"] == "blue", "after records: {s}");
    p.record("c4c4c4c", frozen_run()).await?;
    let s = p.ac_tests("criterion:a").await?;
    ensure!(s["status"] == "green", "after the record: {s}");
    let mcp = p
        .mcp_read("joppa_objects", json!({"address":"criterion:a"}))
        .await?;
    ensure!(mcp["status"]["tone"] == "green", "MCP joppa_objects: {mcp}");
    let after = p.ac_tests("criterion:b").await?;
    ensure!(after["status"] == b["status"], "sibling B changed: {after}");
    Ok(())
}

// check-list-frozen-ac3
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn frozen_f10_an_inbox_signal_under_r_keeps_a_green() -> Result<()> {
    let w = world().await?;
    let p = frozen(&w).await?;
    let before = p.ac_tests("criterion:a").await?;
    p.signal().await?;
    p.kept(&before).await
}

// signal-becomes-spec-ac3
// Member alex archives one signal under R over HTTP and one over MCP. A and R keep
// their status and tone. Control: a new title of R makes A blue.
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn a_member_archive_of_a_signal_under_r_keeps_a_green() -> Result<()> {
    let w = world().await?;
    let p = frozen(&w).await?;
    p.write("owner", json!({"op":"member","id":"alex","role":"human"}))
        .await?;
    for id in ["http-n", "mcp-n"] {
        p.post_command(&w.owner, json!({"op":"save_object","kind":"signal","id":id,"revision":0,"parent":null,"data":{"title":"Provider change","owner":"owner","body":"New permission rules"},"relations":{"related":{"edges":[{"to":"spec:r"}]}},"reason":"Record the signal"})).await?;
    }
    let state = async || -> Result<Value> {
        let r = p
            .mcp_read("joppa_objects", json!({"address":"spec:r"}))
            .await?;
        Ok(json!({
            "status": p.ac_tests("criterion:a").await?["status"],
            "tone": r["status"]["tone"],
        }))
    };
    let before = state().await?;
    ensure!(before["status"] == "green", "A must start green: {before}");
    for (mcp, signal) in [(false, "signal:http-n"), (true, "signal:mcp-n")] {
        let archive =
            json!({"op":"archive_object","target":signal,"revision":1,"reason":"Needs no work"});
        let reply = p.send_as(&w.alex, mcp, &archive).await?;
        ensure!(reply.is_ok(), "mcp={mcp}: {reply:?}");
        let after = state().await?;
        ensure!(after == before, "mcp={mcp}: {before} became {after}");
        let n = p
            .mcp_read("joppa_objects", json!({"address":signal,"all_versions":true}))
            .await?;
        ensure!(n["present"] == false, "mcp={mcp}: {n}");
    }
    // Control: the fixture detects a reset.
    let tests = p.ac_tests("criterion:a").await?;
    p.save_r("area:g", "R renamed", json!({})).await?;
    p.reset(&tests).await
}
