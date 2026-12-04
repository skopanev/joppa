// Part 1 of tests/archive_gate_http.rs: boundary and off-nominal tests for archive_gate.

// ac:archive-gate-check
// test:agate-bnd
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn manual_passes_and_green_tests_block_unretired_archive_while_failing_or_mixed_commits_allow()
-> Result<()> {
    let _serial = SERIAL.lock().await;
    let (pool, url) = db().await?;
    let ws = setup_base_workspace(&pool).await?;
    enable_gate(&pool, &ws).await?;
    let (_fake, endpoint) = world::provider().await?;
    let server = world::serve(&url, &["owner"], &endpoint).await?;

    world::mcp(
        &server.root,
        "owner",
        "joppa_batch",
        json!({
            "workspace":ws,
            "request_id":"seed-bnd",
            "operations":[
                {"command":{"op":"save_object","kind":"requirement","id":"r2","revision":0,"parent":null,"data":{"title":"R2","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"ac","id":"passac","revision":0,"parent":"requirement:r2","data":{"title":"Pass AC","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"test","id":"tp","revision":0,"parent":"ac:passac","data":{"title":"Passing test","owner":"owner"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"ac","id":"manac","revision":0,"parent":"requirement:r2","data":{"title":"Manual AC","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"ac","id":"failac","revision":0,"parent":"requirement:r2","data":{"title":"Fail AC","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"test","id":"tf","revision":0,"parent":"ac:failac","data":{"title":"Failing test","owner":"owner"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"ac","id":"mixac","revision":0,"parent":"requirement:r2","data":{"title":"Mixed AC","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"test","id":"tm","revision":0,"parent":"ac:mixac","data":{"title":"Mixed test","owner":"owner"},"reason":"Seed"}}
            ]
        }),
    )
    .await?;

    // Attach a passing manual check on ac:manac, and record pass, fail, and same-commit fail_wins.
    world::mcp(
        &server.root,
        "owner",
        "joppa_attach",
        json!({"workspace":ws,"request_id":"mc-pass","target":"ac:manac","filename":"check.txt","content":"ok","check_result":"pass"}),
    )
    .await?;
    let sha = "b".repeat(40);
    world::mcp(
        &server.root,
        "owner",
        "joppa_record_results",
        json!({"workspace":ws,"commit":sha,"results":[{"test":"test:tp","status":"pass"},{"test":"test:tf","status":"fail","message":"boom"},{"test":"test:tm","status":"fail","message":"first fail"}]}),
    )
    .await?;
    world::mcp(
        &server.root,
        "owner",
        "joppa_record_results",
        json!({"workspace":ws,"commit":sha,"results":[{"test":"test:tm","status":"pass"}]}),
    )
    .await?;

    world::mcp(
        &server.root,
        "owner",
        "joppa_batch",
        json!({
            "workspace":ws,
            "request_id":"arch-child-tests",
            "operations":[
                {"command":{"op":"archive_object","target":"test:tp","revision":1,"reason":"Archive test"}},
                {"command":{"op":"archive_object","target":"test:tf","revision":1,"reason":"Archive test"}},
                {"command":{"op":"archive_object","target":"test:tm","revision":1,"reason":"Archive test"}}
            ]
        }),
    )
    .await?;

    for blocked in ["ac:passac", "ac:manac"] {
        let req_id = format!("try-{}", blocked.replace(':', "-"));
        let err = world::mcp(
            &server.root,
            "owner",
            "joppa_command",
            json!({"workspace":ws,"request_id":req_id,"command":{"op":"archive_object","target":blocked,"revision":1,"reason":"Try archive"}}),
        )
        .await
        .expect_err("expected archive_gate refusal");
        ensure!(
            format!("{err:#}").contains(&format!("{blocked} has done work below it: fill retire")),
            "unexpected error for {blocked}: {err:#}"
        );
    }

    for allowed in ["ac:failac", "ac:mixac"] {
        let req_id = format!("ok-{}", allowed.replace(':', "-"));
        world::mcp(
            &server.root,
            "owner",
            "joppa_command",
            json!({"workspace":ws,"request_id":req_id,"command":{"op":"archive_object","target":allowed,"revision":1,"reason":"Unshipped"}}),
        )
        .await?;
    }
    Ok(())
}

// ac:archive-gate-check
// test:agate-ord
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn stale_revision_and_viewer_errors_take_precedence_over_retirement_gate() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let (pool, url) = db().await?;
    let ws = setup_base_workspace(&pool).await?;
    enable_gate(&pool, &ws).await?;
    let roles = std::collections::BTreeMap::from([(ws.clone(), "viewer".to_owned())]);
    store::enroll_roles(&pool, "viewer1", "sub-v1", "v1@example.com", None, &roles).await?;
    let (_fake, endpoint) = world::provider().await?;
    let server = world::serve(&url, &["owner", "viewer1"], &endpoint).await?;

    world::mcp(
        &server.root,
        "owner",
        "joppa_batch",
        json!({
            "workspace":ws,
            "request_id":"seed-ord",
            "operations":[
                {"command":{"op":"save_object","kind":"requirement","id":"r3","revision":0,"parent":null,"data":{"title":"R3","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"ac","id":"a3","revision":0,"parent":"requirement:r3","data":{"title":"A3","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"task","id":"k3","revision":0,"parent":"ac:a3","data":{"title":"K3","owner":"owner","body":"B","stage":"done"},"reason":"Seed"}}
            ]
        }),
    )
    .await?;

    let viewer_err = world::mcp(
        &server.root,
        "viewer1",
        "joppa_command",
        json!({"workspace":ws,"request_id":"v-arch","command":{"op":"archive_object","target":"ac:a3","revision":1,"reason":"Viewer try"}}),
    )
    .await
    .expect_err("viewer must be refused");
    ensure!(
        !format!("{viewer_err:#}").contains("has done work below it"),
        "viewer saw archive_gate before read-only error: {viewer_err:#}"
    );

    let stale_err = world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"s-arch","command":{"op":"archive_object","target":"ac:a3","revision":99,"reason":"Stale try"}}),
    )
    .await
    .expect_err("stale revision must fail");
    ensure!(
        format!("{stale_err:#}").contains("stale object revision on ac:a3"),
        "expected stale revision before archive_gate: {stale_err:#}"
    );
    Ok(())
}

// ac:archive-gate-schema
// test:agate-off
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn schema_updates_reject_blank_unknown_or_computed_retirement_gate_fields() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let (pool, url) = db().await?;
    let ws = setup_base_workspace(&pool).await?;
    let (_fake, endpoint) = world::provider().await?;
    let server = world::serve(&url, &["owner"], &endpoint).await?;

    let tree = world::mcp(&server.root, "owner", "joppa_tree", json!({"workspace":ws})).await?;
    let rev = tree["schema"]["revision"].clone();
    let base_ac = tree["schema"]["types"]["ac"].clone();

    let mut blank = base_ac.clone();
    blank["archive_gate"] = json!("   ");
    let e1 = world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"bad-blank","command":{"op":"set_tree_schema","revision":rev,"put_types":{"ac":blank},"reason":"Blank"}}),
    )
    .await
    .expect_err("blank archive_gate must fail");
    ensure!(
        format!("{e1:#}").contains("archive_gate must name a field"),
        "{e1:#}"
    );

    let mut missing = base_ac.clone();
    missing["archive_gate"] = json!("no_such_field");
    let e2 = world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"bad-missing","command":{"op":"set_tree_schema","revision":rev,"put_types":{"ac":missing},"reason":"Missing"}}),
    )
    .await
    .expect_err("unknown archive_gate field must fail");
    ensure!(
        format!("{e2:#}").contains("must be an own typed field"),
        "{e2:#}"
    );

    let mut computed = base_ac;
    computed["fields"]["computed_retire"] =
        json!({"type":"enum","values":["open","retired"],"from":"children"});
    computed["archive_gate"] = json!("computed_retire");
    let e3 = world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"bad-computed","command":{"op":"set_tree_schema","revision":rev,"put_types":{"ac":computed},"reason":"Computed"}}),
    )
    .await
    .expect_err("computed archive_gate field must fail");
    ensure!(
        format!("{e3:#}").contains("must be an own typed field"),
        "{e3:#}"
    );
    Ok(())
}
