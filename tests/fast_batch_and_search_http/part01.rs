// Part 1 of tests/fast_batch_and_search_http.rs: test:2iqe5dj9, test:095wpw4i and test:k2liom2z.

// ac:td2za46y
// test:2iqe5dj9
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn an_invalid_operation_inside_a_fast_save_batch_aborts_with_operation_number() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let (pool, url) = db().await?;
    let ws = setup_workspace(&pool).await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["ac"]["references"] = json!({});
    types["test"]["fields"] = json!({"repository": {"type": "enum", "values": ["app", "backend"]}});
    store::execute_input(
        &pool,
        &ws,
        "owner",
        "schema-off",
        &json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Enum","types":types}),
    )
    .await?;
    store::execute_input(
        &pool,
        &ws,
        "owner",
        "req-off",
        &json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"R","owner":"owner","body":"B"},"reason":"Seed"}),
    )
    .await?;
    store::execute_input(
        &pool,
        &ws,
        "owner",
        "ac-off",
        &json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A","owner":"owner","body":"B"},"reason":"Seed"}),
    )
    .await?;
    for i in 0..5 {
        store::execute_input(
            &pool,
            &ws,
            "owner",
            &format!("seed-t-{i}"),
            &json!({"op":"save_object","kind":"test","id":format!("t{i}"),"revision":0,"parent":"ac:a1","data":{"title":format!("T{i}"),"owner":"owner","repository":"app"},"reason":"Seed"}),
        )
        .await?;
    }

    let (_fake, endpoint) = world::provider().await?;
    let server = world::serve(&url, &["owner"], &endpoint).await?;
    let mut ops = Vec::new();
    for i in 0..4 {
        ops.push(json!({"command":{"op":"save_object","kind":"test","id":format!("t{i}"),"revision":1,"data":{"repository":"backend"},"reason":"Valid"}}));
    }
    ops.push(json!({"command":{"op":"save_object","kind":"test","id":"t4","revision":1,"data":{"repository":"invalid-repo"},"reason":"Bad"}}));

    let err = mcp_with_token(
        &server.root,
        &world::token("owner"),
        "joppa_batch",
        json!({"workspace":ws,"request_id":"bad-batch-5","operations":ops}),
    )
    .await
    .expect_err("operation 5 must fail");
    let msg = format!("{err:#}");
    ensure!(msg.contains("operation 5"), "error must name operation 5: {msg}");

    for i in 0..5 {
        let read = world::mcp(
            &server.root,
            "owner",
            "joppa_objects",
            json!({"workspace":ws,"address":format!("test:t{i}")}),
        )
        .await?;
        ensure!(
            read["revision"] == 1 && read["data"]["repository"] == "app",
            "test:t{i} mutated on rolled-back batch: {read}"
        );
    }
    Ok(())
}

// ac:dtov9c45
// test:095wpw4i
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn word_search_uses_gin_index_and_concurrent_identical_queries_send_one_embedding_request()
-> Result<()> {
    let _serial = SERIAL.lock().await;
    let (pool, url) = db().await?;
    let ws = setup_workspace(&pool).await?;
    let (fake, endpoint) = world::provider().await?;
    let server = world::serve(&url, &["owner", "bot"], &endpoint).await?;

    world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"d-body","command":{"op":"save_object","kind":"domain","id":"bodyhit","revision":0,"parent":null,"data":{"title":"General rules","body":"Customer withdrawal limit is 1000 USDT per day.","owner":"owner"},"reason":"Seed"}}),
    )
    .await?;
    world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"d-title","command":{"op":"save_object","kind":"domain","id":"titlehit","revision":0,"parent":null,"data":{"title":"Withdrawal limit policy","body":"Applies to retail accounts.","owner":"owner"},"reason":"Seed"}}),
    )
    .await?;
    for i in 0..3 {
        world::mcp(
            &server.root,
            "owner",
            "joppa_command",
            json!({"workspace":ws,"request_id":format!("d-sem-{i}"),"command":{"op":"save_object","kind":"domain","id":format!("plans{i}"),"revision":0,"parent":null,"data":{"title":format!("Renewal of plan {i}"),"owner":"owner"},"reason":"Seed"}}),
        )
        .await?;
    }
    settled(&pool).await?;

    // Verify GIN Bitmap Index Scan on search_documents_terms with zero Seq Scan on search_documents.
    let mut conn = pool.get().await?;
    let tx = conn.transaction().await?;
    tx.batch_execute("SET LOCAL enable_seqscan = off").await?;
    let terms = "(websearch_to_tsquery('simple','withdrawal limit') || websearch_to_tsquery('english','withdrawal limit') || websearch_to_tsquery('russian','withdrawal limit'))";
    let explain_sql = format!(
        "EXPLAIN (FORMAT TEXT) WITH matches AS (
          SELECT d.workspace,d.kind,d.local_id,-1 AS rev,false AS exact,false AS item,ts_rank_cd(d.terms,{terms}) AS rank,d.title AS title
          FROM joppa.search_documents d WHERE (d.workspace||'')=ANY($1) AND d.terms @@ {terms}
          UNION ALL
          SELECT d.workspace,d.kind,d.local_id,-1,false,false,0::real,d.title
          FROM joppa.search_documents d WHERE d.workspace=ANY($1) AND strpos(lower(d.title),'withdrawal limit')>0
        ) SELECT workspace,kind,local_id,rev,bool_or(exact),bool_or(item),COALESCE(max(title),'') FROM matches GROUP BY workspace,kind,local_id,rev"
    );
    let scope = vec![ws.clone()];
    let plan_rows = tx.query(&explain_sql, &[&scope]).await?;
    let plan: String = plan_rows
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>()
        .join("\n");
    tx.rollback().await?;
    ensure!(
        plan.contains("search_documents_terms") && !plan.contains("Seq Scan on search_documents"),
        "unexpected word search plan:\n{plan}"
    );

    // Title boost ranks titlehit above bodyhit, and exact address lookup still returns only 1 object.
    let word_res = world::mcp(
        &server.root,
        "bot",
        "joppa_search",
        json!({"workspace":ws,"query":"withdrawal limit"}),
    )
    .await?;
    ensure!(
        word_res["items"][0]["address"] == "domain:titlehit",
        "expected title boost first: {word_res}"
    );
    let exact_res = world::mcp(
        &server.root,
        "bot",
        "joppa_search",
        json!({"workspace":ws,"query":"domain:bodyhit"}),
    )
    .await?;
    ensure!(
        exact_res["total"] == 1 && exact_res["items"][0]["address"] == "domain:bodyhit",
        "exact address lookup broken: {exact_res}"
    );

    // 6 concurrent hybrid searches for the same query share 1 in-flight provider request.
    fake.delay_ms.store(150, Ordering::SeqCst);
    fake.requests.lock().unwrap().clear();
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let (root, ws) = (server.root.clone(), ws.clone());
        set.spawn(async move {
            let h = world::http_search(&root, "bot", &ws, &[("q", "extend membership"), ("limit", "2")]).await?;
            ensure!(h["mode"] == "hybrid" && h["semantic_status"] == "ready", "{h}");
            Ok::<_, anyhow::Error>(())
        });
    }
    while let Some(res) = set.join_next().await {
        res??;
    }
    let query_calls = fake
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|batch| batch.iter().any(|s| s.contains("extend membership")))
        .count();
    ensure!(
        query_calls == 1,
        "expected 1 provider request across 6 concurrent searches, got {query_calls}"
    );
    Ok(())
}

// ac:dtov9c45
// test:k2liom2z
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn a_failed_query_embedding_request_is_not_cached_and_retries_on_next_search() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let (pool, url) = db().await?;
    let ws = setup_workspace(&pool).await?;
    let (fake, endpoint) = world::provider().await?;
    let server = world::serve(&url, &["owner", "bot"], &endpoint).await?;

    world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"d-rec","command":{"op":"save_object","kind":"domain","id":"renew","revision":0,"parent":null,"data":{"title":"Renewal of subscription","owner":"owner"},"reason":"Seed"}}),
    )
    .await?;
    settled(&pool).await?;

    // Fail once (only 1 failure so the 2-failure breaker stays closed), verify unavailable, then recover.
    fake.down.store(true, Ordering::SeqCst);
    let failed = world::http_search(&server.root, "bot", &ws, &[("q", "extend membership")]).await?;
    ensure!(failed["semantic_status"] == "unavailable", "{failed}");

    fake.down.store(false, Ordering::SeqCst);
    let recovered = world::http_search(&server.root, "bot", &ws, &[("q", "extend membership")]).await?;
    ensure!(
        recovered["mode"] == "hybrid"
            && recovered["semantic_status"] == "ready"
            && recovered["items"][0]["id"] == "renew",
        "failed query embedding was wrongly cached: {recovered}"
    );
    Ok(())
}
