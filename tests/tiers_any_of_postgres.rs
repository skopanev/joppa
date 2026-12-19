//! Integration tests for equal-rank `any_of` OR-groups inside `tiers`.
//! Proves one `joppa_objects` call with `limit: 1` ranks all OR branches at the same tier
//! by `priority asc, dependents desc, age asc` across AC and Task shapes and HTTP parity.
use anyhow::{Result, ensure};
use joppa::{dependency_order::Order, node_filter::NodeFilter, store};
use serde_json::{Value, json};

async fn db() -> Result<deadpool_postgres::Pool> {
    let pool = store::pool(&std::env::var("JOPPA_TEST_DATABASE_URL")?)?;
    let name: String = pool
        .get()
        .await?
        .query_one("SELECT current_database()", &[])
        .await?
        .get(0);
    ensure!(name.starts_with("joppa_test"), "isolated test DB required");
    store::migrate(&pool).await?;
    Ok(pool)
}

async fn exec(pool: &deadpool_postgres::Pool, ws: &str, cmd: Value) -> Result<()> {
    let id = uuid::Uuid::new_v4().to_string();
    store::execute_input(pool, ws, "owner", &id, &cmd).await?;
    Ok(())
}

async fn list(
    pool: &deadpool_postgres::Pool,
    ws: &str,
    args: Value,
    limit: usize,
) -> Result<Vec<String>> {
    let filter = NodeFilter::parse(&args)?;
    let order = Order::parse(&args["order"])?;
    let reply = store::read_objects(
        pool,
        ws,
        "bot",
        &store::ObjectScope {
            filter,
            order,
            limit,
            ..Default::default()
        },
    )
    .await?;
    Ok(reply["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["address"].as_str().map(str::to_owned))
        .collect())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn any_of_inside_tier_merges_or_branches_at_one_rank_for_ac_and_task() -> Result<()> {
    let pool = db().await?;
    let ws = format!("anyof-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"AnyOf"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] = json!({
        "stage": {"type": "enum", "values": ["todo", "doing", "done"]},
        "priority": {"type": "enum", "values": ["p0", "p1", "p2"]},
        "tags": {"type": "list"},
        "returns": {"type": "number"},
        "fail_count": {"type": "number"},
        "return_note": {"type": "text"}
    });
    types["task"]["parents"] = json!(["ac"]);
    types["task"]["fields"] = json!({
        "stage": {"type": "enum", "values": ["todo", "failed", "done"]},
        "priority": {"type": "enum", "values": ["p0", "p1", "p2"]},
        "tags": {"type": "list"}
    });
    let rev = tree["schema"]["revision"].clone();
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":rev,"reason":"Setup","types":types}),
    )
    .await?;

    exec(&pool, &ws, json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Req","owner":"owner","body":"Rule"},"reason":"Seed"})).await?;
    // Create ACs in exact age order (oldest first): plain_p0 -> ret_note_p1 -> ret_cnt_p0 -> ret_child_p0 -> ret_stale_p0 -> urgent_p2.
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"plain_p0","revision":0,"parent":"requirement:r1","data":{"title":"Plain p0","owner":"owner","stage":"doing","priority":"p0"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"ret_note_p1","revision":0,"parent":"requirement:r1","data":{"title":"Note p1","owner":"owner","stage":"doing","priority":"p1","return_note":"Fix"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"ret_cnt_p0","revision":0,"parent":"requirement:r1","data":{"title":"Returns p0","owner":"owner","stage":"doing","priority":"p0","returns":1},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"ret_child_p0","revision":0,"parent":"requirement:r1","data":{"title":"Child p0","owner":"owner","stage":"doing","priority":"p0"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"ret_stale_p0","revision":0,"parent":"requirement:r1","data":{"title":"Stale p0","owner":"owner","stage":"doing","priority":"p0","tags":["recheck"]},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"urgent_p2","revision":0,"parent":"requirement:r1","data":{"title":"Urgent p2","owner":"owner","stage":"doing","priority":"p2","tags":["urgent"]},"reason":"Seed"})).await?;
    // Waiters create 1 dependent on ret_cnt_p0 and 1 dependent on ret_stale_p0 (tie broken by age asc).
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"w1","revision":0,"parent":"requirement:r1","data":{"title":"W1","owner":"owner","stage":"todo"},"relations":{"depends_on":{"edges":[{"to":"ac:ret_cnt_p0"}]}},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"w2","revision":0,"parent":"requirement:r1","data":{"title":"W2","owner":"owner","stage":"todo"},"relations":{"depends_on":{"edges":[{"to":"ac:ret_stale_p0"}]}},"reason":"Seed"})).await?;
    // Failed task under ret_child_p0 triggers the has_child branch of any_of.
    exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":"tf","revision":0,"parent":"ac:ret_child_p0","data":{"title":"Failed child","owner":"owner","stage":"failed"},"reason":"Seed"})).await?;

    let ac_query = json!({
        "kind": "ac",
        "data": {"stage": "doing"},
        "order": ["priority", "dependents desc", "age asc"],
        "tiers": [
            {"data_any": {"tags": "urgent"}},
            {"any_of": [
                {"filled": ["return_note"]},
                {"range": {"returns": {"gt": 0}}},
                {"range": {"fail_count": {"gt": 0}}},
                {"has_child": {"kind": "task", "data": {"stage": "failed"}}},
                {"data_any": {"tags": "recheck"}}
            ]},
            {}
        ]
    });
    let ranked = list(&pool, &ws, ac_query.clone(), 50).await?;
    ensure!(
        ranked
            == [
                "ac:urgent_p2",
                "ac:ret_cnt_p0",
                "ac:ret_stale_p0",
                "ac:ret_child_p0",
                "ac:ret_note_p1",
                "ac:plain_p0",
            ],
        "unexpected AC ranking: {ranked:?}"
    );
    // Excluding urgent leaves ret_cnt_p0 as the exact limit:1 winner in one call.
    let mut no_urgent = ac_query.clone();
    no_urgent["data_none"] = json!({"tags": ["urgent"]});
    ensure!(
        list(&pool, &ws, no_urgent, 1).await? == ["ac:ret_cnt_p0"],
        "limit:1 winner mismatch"
    );

    // Task 2-branch any_of: branch 1 (retry_info.count > 0, p0) must beat branch 0 (hold, p1).
    exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":"t_hold_p1","revision":0,"parent":"ac:plain_p0","data":{"title":"Hold p1","owner":"owner","stage":"todo","priority":"p1","hold":"DEFERRED"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":"t_retry_p0","revision":0,"parent":"ac:plain_p0","data":{"title":"Retry p0","owner":"owner","stage":"todo","priority":"p0","retry_info":{"count":1}},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":"t_plain_p0","revision":0,"parent":"ac:plain_p0","data":{"title":"Plain p0","owner":"owner","stage":"todo","priority":"p0"},"reason":"Seed"})).await?;
    let task_query = json!({
        "kind": "task",
        "data": {"stage": "todo"},
        "order": ["priority", "dependents desc", "age asc"],
        "tiers": [
            {"data_any": {"tags": "urgent"}},
            {"any_of": [
                {"data": {"hold": "DEFERRED"}},
                {"range": {"retry_info.count": {"gt": 0}}}
            ]},
            {}
        ]
    });
    ensure!(
        list(&pool, &ws, task_query.clone(), 50).await?
            == ["task:t_retry_p0", "task:t_hold_p1", "task:t_plain_p0"],
        "task any_of ranking mismatch"
    );
    ensure!(
        list(&pool, &ws, task_query, 1).await? == ["task:t_retry_p0"],
        "task limit:1 mismatch"
    );

    // HTTP query-string parsing parity + base-filter combined with any_of inside one tier.
    let raw_tiers = serde_json::to_string(&json!([
        {"data": {"priority": "p0"}, "any_of": [{"filled": ["return_note"]}, {"range": {"returns": {"gt": 0}}}]},
        {}
    ]))?;
    let parsed = NodeFilter::parse_query(&[
        ("kind", Some("ac")),
        ("data", Some(r#"{"stage":"doing"}"#)),
        ("tiers", Some(&raw_tiers)),
    ])?;
    let base_reply = store::read_objects(
        &pool,
        &ws,
        "bot",
        &store::ObjectScope {
            filter: parsed,
            order: Order::parse(&json!(["priority", "age asc"]))?,
            limit: 1,
            ..Default::default()
        },
    )
    .await?;
    ensure!(
        base_reply["items"][0]["address"] == "ac:ret_cnt_p0",
        "base + any_of mismatch: {base_reply}"
    );
    Ok(())
}
