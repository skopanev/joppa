//! Integration tests for `all_of` (AND of independent `any_of` OR-groups) inside `tiers`.
//! Proves a 5-eligibility x 5-return Writer-style queue runs in one `joppa_objects` call with
//! `limit: 1` and preserves `priority asc, dependents desc, age asc` ranking across tiers.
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
async fn all_of_intersects_independent_or_groups_at_one_rank_with_limit_1() -> Result<()> {
    let pool = db().await?;
    let ws = format!("allof-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"AllOf"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] = json!({
        "stage": {"type": "enum", "values": ["todo", "prep", "done"]},
        "priority": {"type": "enum", "values": ["p0", "p1", "p2"]},
        "tags": {"type": "list"},
        "returns": {"type": "number"},
        "fail_count": {"type": "number"},
        "return_note": {"type": "text"},
        "lane": {"type": "enum", "values": ["a", "b", "c", "d", "e", "off"]}
    });
    types["task"]["parents"] = json!(["ac"]);
    types["task"]["fields"] = json!({
        "stage": {"type": "enum", "values": ["todo", "failed", "done"]}
    });
    let rev = tree["schema"]["revision"].clone();
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":rev,"reason":"Setup","types":types}),
    )
    .await?;

    exec(&pool, &ws, json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Req","owner":"owner","body":"Rule"},"reason":"Seed"})).await?;
    // Seed ACs in age order (oldest first):
    // 1. ineligible_ret_p0: has return reason + urgent tag, but lane="off" (not in 5 eligibility branches).
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"ineligible_ret_p0","revision":0,"parent":"requirement:r1","data":{"title":"Ineligible","owner":"owner","stage":"prep","priority":"p0","lane":"off","returns":3,"tags":["urgent"]},"reason":"Seed"})).await?;
    // 2. elig_plain_p0: eligible (lane a), no return reason -> tier 2.
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"elig_plain_p0","revision":0,"parent":"requirement:r1","data":{"title":"Plain","owner":"owner","stage":"prep","priority":"p0","lane":"a"},"reason":"Seed"})).await?;
    // 3. elig_ret_note_p1: eligible (lane b) + return_note -> tier 1 (p1).
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"elig_ret_note_p1","revision":0,"parent":"requirement:r1","data":{"title":"Note p1","owner":"owner","stage":"prep","priority":"p1","lane":"b","return_note":"Fix"},"reason":"Seed"})).await?;
    // 4. elig_ret_cnt_p0: eligible (lane c) + returns>0 -> tier 1 (p0, 1 dependent, older).
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"elig_ret_cnt_p0","revision":0,"parent":"requirement:r1","data":{"title":"Cnt p0","owner":"owner","stage":"prep","priority":"p0","lane":"c","returns":1},"reason":"Seed"})).await?;
    // 5. elig_ret_child_p0: eligible (lane d) + failed task child -> tier 1 (p0, 0 dependents).
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"elig_ret_child_p0","revision":0,"parent":"requirement:r1","data":{"title":"Child p0","owner":"owner","stage":"prep","priority":"p0","lane":"d"},"reason":"Seed"})).await?;
    // 6. elig_ret_tag_p0: eligible (lane e) + tag recheck -> tier 1 (p0, 1 dependent, younger).
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"elig_ret_tag_p0","revision":0,"parent":"requirement:r1","data":{"title":"Tag p0","owner":"owner","stage":"prep","priority":"p0","lane":"e","tags":["recheck"]},"reason":"Seed"})).await?;
    // 7. elig_urgent_p2: eligible (lane e) + urgent -> tier 0.
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"elig_urgent_p2","revision":0,"parent":"requirement:r1","data":{"title":"Urgent p2","owner":"owner","stage":"prep","priority":"p2","lane":"e","tags":["urgent"]},"reason":"Seed"})).await?;
    // Waiters create 1 dependent on elig_ret_cnt_p0 and elig_ret_tag_p0 (age asc breaks the tie).
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"w1","revision":0,"parent":"requirement:r1","data":{"title":"W1","owner":"owner","stage":"todo"},"relations":{"depends_on":{"edges":[{"to":"ac:elig_ret_cnt_p0"}]}},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"w2","revision":0,"parent":"requirement:r1","data":{"title":"W2","owner":"owner","stage":"todo"},"relations":{"depends_on":{"edges":[{"to":"ac:elig_ret_tag_p0"}]}},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":"tf","revision":0,"parent":"ac:elig_ret_child_p0","data":{"title":"Failed","owner":"owner","stage":"failed"},"reason":"Seed"})).await?;

    let eligibility = json!([
        {"data": {"lane": "a"}},
        {"data": {"lane": "b"}},
        {"data": {"lane": "c"}},
        {"data": {"lane": "d"}},
        {"data": {"lane": "e"}}
    ]);
    let returns = json!([
        {"filled": ["return_note"]},
        {"range": {"returns": {"gt": 0}}},
        {"range": {"fail_count": {"gt": 0}}},
        {"has_child": {"kind": "task", "data": {"stage": "failed"}}},
        {"data_any": {"tags": "recheck"}}
    ]);
    let query = json!({
        "kind": "ac",
        "data": {"stage": "prep"},
        "order": ["priority", "dependents desc", "age asc"],
        "tiers": [
            {"data_any": {"tags": "urgent"}, "any_of": eligibility},
            {"all_of": [{"any_of": returns}, {"any_of": eligibility}]},
            {"any_of": eligibility}
        ]
    });
    let ranked = list(&pool, &ws, query.clone(), 50).await?;
    ensure!(
        ranked
            == [
                "ac:elig_urgent_p2",
                "ac:elig_ret_cnt_p0",
                "ac:elig_ret_tag_p0",
                "ac:elig_ret_child_p0",
                "ac:elig_ret_note_p1",
                "ac:elig_plain_p0",
            ],
        "unexpected all_of ranking: {ranked:?}"
    );
    // Excluding urgent yields exact tier-1 limit:1 winner in one call and skips ineligible nodes.
    let mut no_urgent = query.clone();
    no_urgent["data_none"] = json!({"tags": ["urgent"]});
    ensure!(
        list(&pool, &ws, no_urgent, 1).await? == ["ac:elig_ret_cnt_p0"],
        "limit:1 winner mismatch"
    );

    // Base filter combined with all_of + HTTP query-string parsing + empty short-circuit.
    let raw_tiers = serde_json::to_string(&json!([
        {"data": {"priority": "p0"}, "all_of": [{"data": {"stage": "done"}}, {"any_of": returns}]},
        {"data": {"priority": "p0"}, "all_of": [{"any_of": returns}, {"any_of": eligibility}]}
    ]))?;
    let parsed = NodeFilter::parse_query(&[
        ("kind", Some("ac")),
        ("data", Some(r#"{"stage":"prep"}"#)),
        ("tiers", Some(&raw_tiers)),
    ])?;
    let reply = store::read_objects(
        &pool,
        &ws,
        "bot",
        &store::ObjectScope {
            filter: parsed,
            order: Order::parse(&json!(["priority", "dependents desc", "age asc"]))?,
            limit: 1,
            ..Default::default()
        },
    )
    .await?;
    ensure!(
        reply["items"][0]["address"] == "ac:elig_ret_cnt_p0",
        "base + all_of HTTP mismatch: {reply}"
    );
    Ok(())
}
