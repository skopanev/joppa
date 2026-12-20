//! Postgres integration tests for narrowed `range`, `has_child`, `no_child`, `has_parent`,
//! `no_parent`, and small-scope `data_any`/`data_none` inside `tiers`, plus concurrent snapshot
//! reads sharing one singleflight evaluation.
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

async fn list(pool: &deadpool_postgres::Pool, ws: &str, args: Value) -> Result<Vec<String>> {
    let filter = NodeFilter::parse(&args)?;
    let order = Order::parse(&args["order"])?;
    let reply = store::read_objects(
        pool,
        ws,
        "bot",
        &store::ObjectScope {
            filter,
            order,
            limit: 50,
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
async fn narrowed_tiers_preserve_exact_semantics_for_range_children_parents_aliases_and_sets()
-> Result<()> {
    let pool = db().await?;
    let ws = format!("within-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"Within"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["requirement"]["fields"] = json!({
        "weight": {"type": "number"},
        "tags": {"type": "list"}
    });
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] = json!({
        "stage": {"type": "enum", "values": ["todo", "prep", "done"]},
        "priority": {"type": "enum", "values": ["p0", "p1", "p2"]},
        "returns": {"type": "number"},
        "tags": {"type": "list"}
    });
    types["task"]["parents"] = json!(["ac"]);
    types["task"]["fields"] = json!({
        "attempts": {"type": "number"},
        "note": {"type": "text"}
    });
    let rev = tree["schema"]["revision"].clone();
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":rev,"reason":"Setup","types":types}),
    )
    .await?;

    // Seed two requirements: r_heavy (weight 5) and r_muted (weight 5, muted tag).
    exec(&pool, &ws, json!({"op":"save_object","kind":"requirement","id":"r_heavy","revision":0,"parent":null,"data":{"title":"Heavy","owner":"owner","body":"B","weight":5},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"requirement","id":"r_muted","revision":0,"parent":null,"data":{"title":"Muted","owner":"owner","body":"B","weight":5,"tags":["muted"]},"reason":"Seed"})).await?;

    // Seed ACs under r_heavy and r_muted, plus one AC outside stage=prep that has returns=9.
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a_ret","revision":0,"parent":"requirement:r_heavy","data":{"title":"Ret","owner":"owner","stage":"prep","priority":"p1","returns":2},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a_alias","revision":0,"parent":"requirement:r_heavy","data":{"title":"Alias","owner":"owner","stage":"prep","priority":"p1","tags":["fast"]},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a_plain","revision":0,"parent":"requirement:r_heavy","data":{"title":"Plain","owner":"owner","stage":"prep","priority":"p1"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a_muted_parent","revision":0,"parent":"requirement:r_muted","data":{"title":"MutedP","owner":"owner","stage":"prep","priority":"p0"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a_done_out","revision":0,"parent":"requirement:r_heavy","data":{"title":"Out","owner":"owner","stage":"done","priority":"p0","returns":9},"reason":"Seed"})).await?;

    // Seed direct children: a_alias gets a task linked via an old alias; a_plain gets a test.
    exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":"t_retry","revision":0,"parent":"ac:a_alias","data":{"title":"Retry","owner":"owner","attempts":3,"note":"fix"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"test","id":"ts1","revision":0,"parent":"ac:a_plain","data":{"title":"Check","owner":"owner"},"reason":"Seed"})).await?;

    // Attach object aliases for both parent->child (a_alias) and child->parent (r_heavy).
    let conn = pool.get().await?;
    conn.execute("SELECT joppa.register_item($1,'old_ac','a_alias')", &[&ws])
        .await?;
    conn.execute(
        "INSERT INTO joppa.object_aliases(workspace,address,target) VALUES ($1,'old_ac:a_alias','ac:a_alias')",
        &[&ws],
    )
    .await?;
    conn.execute(
        "UPDATE joppa.objects SET parent='old_ac:a_alias' WHERE workspace=$1 AND address='task:t_retry'",
        &[&ws],
    )
    .await?;
    conn.execute("SELECT joppa.register_item($1,'old_req','r_heavy')", &[&ws])
        .await?;
    conn.execute(
        "INSERT INTO joppa.object_aliases(workspace,address,target) VALUES ($1,'old_req:r_heavy','requirement:r_heavy')",
        &[&ws],
    )
    .await?;
    conn.execute(
        "UPDATE joppa.objects SET parent='old_req:r_heavy' WHERE workspace=$1 AND address='ac:a_plain'",
        &[&ws],
    )
    .await?;

    // Tier 0: narrowed range without kind inside tier -> a_ret.
    // Tier 1: narrowed has_child with nested range + filled through alias -> a_alias.
    // Tier 2: narrowed has_parent with nested range + data_none through alias + has_child -> a_plain.
    // Tier 3: narrowed no_child (reuses local subset cache) + no_parent -> a_muted_parent.
    let query = json!({
        "kind": "ac",
        "data": {"stage": "prep"},
        "order": ["priority", "age asc"],
        "tiers": [
            {"range": {"returns": {"gt": 0}}},
            {
                "all_of": [
                    {"data_any": {"tags": ["fast"]}},
                    {"has_child": {"kind": "task", "range": {"attempts": {"gt": 1}}, "filled": ["note"]}}
                ]
            },
            {
                "has_child": {"kind": "test"},
                "has_parent": {"kind": "requirement", "range": {"weight": {"gte": 5}}, "data_none": {"tags": ["muted"]}}
            },
            {
                "no_child": {"kind": "test"},
                "no_parent": {"kind": "requirement", "data_none": {"tags": ["muted"]}}
            }
        ]
    });
    let ranked = list(&pool, &ws, query.clone()).await?;
    ensure!(
        ranked == ["ac:a_ret", "ac:a_alias", "ac:a_plain", "ac:a_muted_parent"],
        "unexpected narrowed tier ranking: {ranked:?}"
    );

    // Concurrent reads on the same snapshot share singleflight and return identical results.
    let (r1, r2, r3, r4) = tokio::try_join!(
        list(&pool, &ws, query.clone()),
        list(&pool, &ws, query.clone()),
        list(&pool, &ws, query.clone()),
        list(&pool, &ws, query.clone()),
    )?;
    ensure!(
        r1 == ranked && r2 == ranked && r3 == ranked && r4 == ranked,
        "concurrent singleflight mismatch"
    );

    // Nested archived status inside a tier still refuses even when another filter empties scope.
    let bad = json!({
        "kind": "ac",
        "data": {"stage": "prep"},
        "tiers": [
            {"range": {"returns": {"gt": 999}}, "has_child": {"status": "purple"}}
        ]
    });
    let err = list(&pool, &ws, bad).await.unwrap_err().to_string();
    ensure!(
        err.contains("purple"),
        "expected archived refusal, got: {err}"
    );
    Ok(())
}
