//! Postgres integration tests for:
//! 1. Unordered reference-set comparison (`multiple: true`) in `reset_rules`, `contract`, `PASS`,
//!    and child `parent_changed` while keeping `type: "list"` fields ordered.
//! 2. Batched `remote_links` decoration in `store::read_cards`.
//! 3. `pg_trgm` title search index and title matching for plain and `[/:_]` tokens.
//! 4. Incremental `objects_computed` (`from: parent` + `children`) and `objects_dimensions_delta`
//!    matching a full `backfill_board` rebuild.
use anyhow::{Result, ensure};
use joppa::store::{self, CardNeeds};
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

async fn exec(pool: &deadpool_postgres::Pool, ws: &str, cmd: Value) -> Result<Value> {
    store::execute_input(pool, ws, "owner", &uuid::Uuid::new_v4().to_string(), &cmd).await
}

async fn read_one(pool: &deadpool_postgres::Pool, ws: &str, addr: &str) -> Result<Value> {
    let scope = store::ObjectScope {
        address: Some(addr),
        ..Default::default()
    };
    store::read_objects(pool, ws, "bot", &scope).await
}

fn is_green(v: &Value) -> bool {
    v["signal"]["tone"] == "green" || v["rollup"]["signal"]["tone"] == "green"
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn unordered_sources_keep_reset_rules_pass_and_parent_hash_while_lists_stay_ordered()
-> Result<()> {
    let pool = db().await?;
    let ws = format!("refset-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"RefSet"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["source"] = json!({"title":"Sources","role":"document","status":"none","root":true,"source":true,"parents":[]});
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["ac"]["references"] =
        json!({"sources":{"title":"Sources","target":"source","multiple":true,"required":false}});
    types["ac"]["fields"] = json!({
        "stage":{"type":"enum","values":["to_decide","done"],"reset_on_change":false},
        "returns":{"type":"number","reset_on_change":false},
        "tags":{"type":"list","reset_on_change":false}
    });
    types["ac"]["reset_rules"] = json!([
        {"on":["title","body","sources","tags"],"set":{"stage":"to_decide","assignee":null,"returns":0}}
    ]);
    types["task"] = json!({"title":"Tasks","role":"task","status":"none","parents":["ac"]});
    exec(&pool, &ws, json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Schema","types":types})).await?;

    for cmd in [
        json!({"op":"save_object","kind":"source","id":"a","revision":0,"parent":null,"data":{"title":"Src A","owner":"owner","body":"A"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"source","id":"b","revision":0,"parent":null,"data":{"title":"Src B","owner":"owner","body":"B"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"source","id":"c","revision":0,"parent":null,"data":{"title":"Src C","owner":"owner","body":"C"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Invoice api/v2_pay","owner":"owner","body":"Rule"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"V1","sources":["source:a","source:b"],"tags":["x","y"],"stage":"done","assignee":"w1","returns":2},"reason":"Seed"}),
        json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a1","data":{"title":"tests/x.rs > t1","owner":"owner"},"reason":"Bind"}),
        json!({"op":"save_object","kind":"task","id":"k1","revision":0,"parent":"ac:a1","data":{"title":"Task 1","owner":"owner"},"reason":"Task"}),
    ] {
        exec(&pool, &ws, cmd).await?;
    }
    let rec = json!({"workspace":&ws,"commit":"1111111","results":[{"test":"tests/x.rs > t1","status":"pass"}]});
    store::record_results(&pool, &ws, "owner", &rec).await?;
    ensure!(is_green(&read_one(&pool, &ws, "ac:a1").await?));

    // 1. Reordering sources [a, b] -> [b, a] keeps reset_rules, PASS, and child parent_changed.
    let swap = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":1,"parent":"requirement:r1","data":{"sources":["source:b","source:a"]},"reason":"Reorder"})).await?;
    ensure!(swap["object"].get("reset").is_none(), "{swap}");
    let a1 = read_one(&pool, &ws, "ac:a1").await?;
    let d = &a1["document"]["data"];
    ensure!(d["stage"] == "done" && d["assignee"] == "w1" && d["returns"] == 2 && is_green(&a1));
    ensure!(read_one(&pool, &ws, "test:t1").await?["parent_changed"] != true);
    ensure!(read_one(&pool, &ws, "task:k1").await?["parent_changed"] != true);

    // 2. Reordering sources together with a body edit still triggers reset_rules.
    let expected = json!(["assignee", "returns", "stage"]);
    let body = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":2,"parent":"requirement:r1","data":{"sources":["source:a","source:b"],"body":"V2"},"reason":"Body"})).await?;
    ensure!(body["object"]["reset"] == expected, "{body}");

    // 3. Replacing a source address triggers reset_rules.
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":3,"parent":"requirement:r1","data":{"stage":"done","assignee":"w1","returns":3},"reason":"Restore"})).await?;
    let replace = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":4,"parent":"requirement:r1","data":{"sources":["source:a","source:c"]},"reason":"Swap target"})).await?;
    ensure!(replace["object"]["reset"] == expected, "{replace}");

    // 4. Reordering an ordered type="list" field still triggers reset_rules.
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":5,"parent":"requirement:r1","data":{"stage":"done","assignee":"w1","returns":4},"reason":"Restore"})).await?;
    let list_swap = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":6,"parent":"requirement:r1","data":{"tags":["y","x"]},"reason":"Reorder list"})).await?;
    ensure!(list_swap["object"]["reset"] == expected, "{list_swap}");

    // 5. Safe transition for pre-epoch unsorted sources [c, a]: simulate pre-deploy epoch.
    let conn = pool.get().await?;
    let push_epoch = "UPDATE joppa.replay_epochs SET first_position=$2 WHERE workspace=$1 AND rule='unordered_reference_contract'";
    let bump = "UPDATE joppa.board_cache SET first_view=first_view WHERE workspace=$1";
    conn.execute(push_epoch, &[&ws, &100_000i64]).await?;
    conn.execute(bump, &[&ws]).await?;
    for cmd in [
        json!({"op":"save_object","kind":"ac","id":"pre","revision":0,"parent":"requirement:r1","data":{"title":"Pre","owner":"owner","body":"V1","sources":["source:c","source:a"],"stage":"done"},"reason":"Pre"}),
        json!({"op":"save_object","kind":"test","id":"t_stale","revision":0,"parent":"ac:pre","data":{"title":"tests/x.rs > t_stale","owner":"owner"},"reason":"Stale"}),
        json!({"op":"save_object","kind":"ac","id":"pre","revision":1,"parent":"requirement:r1","data":{"body":"V2","sources":["source:c","source:a"]},"reason":"Bump body"}),
        json!({"op":"save_object","kind":"test","id":"t_fresh","revision":0,"parent":"ac:pre","data":{"title":"tests/x.rs > t_fresh","owner":"owner"},"reason":"Fresh"}),
    ] {
        exec(&pool, &ws, cmd).await?;
    }
    let next_pos: i64 = conn
        .query_one(
            "SELECT max(position)+1 FROM joppa.events WHERE workspace=$1",
            &[&ws],
        )
        .await?
        .get(0);
    conn.execute(push_epoch, &[&ws, &next_pos]).await?;
    conn.execute(bump, &[&ws]).await?;
    let rec2 = json!({"workspace":&ws,"commit":"2222222","results":[{"test":"tests/x.rs > t_stale","status":"pass"},{"test":"tests/x.rs > t_fresh","status":"pass"}]});
    store::record_results(&pool, &ws, "owner", &rec2).await?;
    ensure!(read_one(&pool, &ws, "test:t_fresh").await?["parent_changed"] != true);
    ensure!(read_one(&pool, &ws, "test:t_stale").await?["parent_changed"] == true);
    let pre_swap = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"pre","revision":2,"parent":"requirement:r1","data":{"sources":["source:a","source:c"]},"reason":"Post-epoch reorder"})).await?;
    ensure!(pre_swap["object"].get("reset").is_none(), "{pre_swap}");
    ensure!(is_green(&read_one(&pool, &ws, "ac:pre").await?));
    ensure!(read_one(&pool, &ws, "test:t_fresh").await?["parent_changed"] != true);
    ensure!(read_one(&pool, &ws, "test:t_stale").await?["parent_changed"] == true);
    conn.execute(
        "UPDATE joppa.board_cache SET first_view='{}'::jsonb WHERE workspace=$1",
        &[&ws],
    )
    .await?;
    store::backfill_board(&pool).await?;

    // 6. pg_trgm title index exists and matches plain substring and [/:_] token.
    let idx_sql = "SELECT EXISTS(SELECT 1 FROM pg_indexes WHERE schemaname='joppa' AND indexname='search_documents_title_trgm')";
    ensure!(conn.query_one(idx_sql, &[]).await?.get::<_, bool>(0));
    store::search::build_now(&pool, &ws).await?;
    for q in ["invoice", "api/v2_pay"] {
        let hit = store::search_query::find(&pool, "bot", &ws, q, None, 10, None).await?;
        ensure!(
            hit["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == "r1"),
            "{q}: {hit}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn batched_remote_links_and_incremental_computed_dims_match_full_rebuild() -> Result<()> {
    let pool = db().await?;
    let ws1 = format!("main-{}", uuid::Uuid::new_v4().simple());
    let ws2 = format!("remote-{}", uuid::Uuid::new_v4().simple());
    for (ws, title) in [(&ws1, "Main"), (&ws2, "Remote")] {
        exec(&pool, ws, json!({"op":"workspace","title":title})).await?;
    }
    store::enroll_service(&pool, &ws1, "owner", "bot", "agent").await?;

    // Configure parent+children computed fields and a filter dimension on ws1.
    let t1 = store::tree_schema(&pool, &ws1, "owner", None).await?;
    let mut types = t1["schema"]["types"].clone();
    types["domain"] = json!({"title":"Domains","role":"group","status":"children","root":true,"parents":[],"fields":{"product":{"type":"enum","values":["p1","p2"]},"env":{"type":"enum","values":["prod","stage"]}}});
    types["requirement"]["parents"] = json!(["domain"]);
    types["requirement"]["fields"] = json!({"product":{"type":"enum","values":["p1","p2"],"from":"parent"},"stage":{"type":"enum","values":["todo","done"],"from":"children"}});
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] = json!({"product":{"type":"enum","values":["p1","p2"],"from":"parent"},"stage":{"type":"enum","values":["todo","done"],"reset_on_change":false}});
    let tr = json!({"statuses":{"pass":"pass","fail":"fail","skip":"skip","todo":"todo"},"green_if_all":["pass"],"red_if_any":["fail"],"same_commit":"fail_wins","reset_on_change":true,"max_tests":200,"max_results":1000,"failure_field":"note","fields":[{"name":"note","title":"Note","type":"text","max_length":1024},{"name":"env","title":"Env","type":"enum","values":["prod","stage"]}]});
    exec(&pool, &ws1, json!({"op":"set_tree_schema","revision":t1["schema"]["revision"],"reason":"Computed+dim","types":types,"filters":["product","env"],"test_results":tr})).await?;

    let t2 = store::tree_schema(&pool, &ws2, "owner", None).await?;
    let mut rtypes = t2["schema"]["types"].clone();
    rtypes["requirement"]["root"] = json!(true);
    rtypes["requirement"]["parents"] = json!([]);
    exec(&pool, &ws2, json!({"op":"set_tree_schema","revision":t2["schema"]["revision"],"reason":"Remote root","types":rtypes})).await?;

    for cmd in [
        json!({"op":"save_object","kind":"domain","id":"d1","revision":0,"parent":null,"data":{"title":"D1","owner":"owner","product":"p1","env":"prod"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":"domain:d1","data":{"title":"R1","owner":"owner","body":"B"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"B","stage":"done"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"ac","id":"a2","revision":0,"parent":"requirement:r1","data":{"title":"A2","owner":"owner","body":"B","stage":"todo"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a1","data":{"title":"tests/x.rs > t1","owner":"owner"},"reason":"Bind"}),
    ] {
        exec(&pool, &ws1, cmd).await?;
    }
    exec(&pool, &ws2, json!({"op":"save_object","kind":"requirement","id":"rr1","revision":0,"parent":null,"data":{"title":"RR1","owner":"owner","body":"V1"},"reason":"Seed"})).await?;
    exec(&pool, &ws2, json!({"op":"save_object","kind":"requirement","id":"rr2","revision":0,"parent":null,"data":{"title":"RR2","owner":"owner","body":"V1"},"reason":"Seed"})).await?;
    exec(&pool, &ws1, json!({"op":"set_remote_links","target":"ac:a1","revision":0,"links":[{"workspace":&ws2,"target":"requirement:rr1","relation":"related","revision":1}],"reason":"Pin"})).await?;
    exec(&pool, &ws1, json!({"op":"set_remote_links","target":"ac:a2","revision":0,"links":[{"workspace":&ws2,"target":"requirement:rr2","relation":"related","revision":1}],"reason":"Pin"})).await?;
    // Advance rr2 so ac:a2 remote link becomes stale while ac:a1 stays current.
    exec(&pool, &ws2, json!({"op":"save_object","kind":"requirement","id":"rr2","revision":1,"parent":null,"data":{"body":"V2"},"reason":"Update"})).await?;

    let needs = CardNeeds {
        remote: true,
        ..Default::default()
    };
    let (own, _, _) = store::read_cards(&pool, &ws1, "owner", &["ac:a1", "ac:a2"], needs).await?;
    ensure!(
        own[0].1["remote_review_required"] == false && own[1].1["remote_review_required"] == true
    );
    let (bot, _, _) = store::read_cards(&pool, &ws1, "bot", &["ac:a1", "ac:a2"], needs).await?;
    ensure!(bot[0].1["remote_links"][0]["status"]["access"] == false);

    // Edit leaf a2 and parent domain d1, then assert incremental computed+dims equal full rebuild.
    exec(&pool, &ws1, json!({"op":"save_object","kind":"ac","id":"a2","revision":1,"parent":"requirement:r1","data":{"stage":"done"},"reason":"Done"})).await?;
    exec(&pool, &ws1, json!({"op":"save_object","kind":"domain","id":"d1","revision":1,"parent":null,"data":{"product":"p2"},"reason":"Move product"})).await?;
    let sql = "SELECT address, computed::text, dims::text, dim_tones::text FROM joppa.objects WHERE workspace=$1 ORDER BY address";
    let read_proj = || async {
        let rows = pool.get().await?.query(sql, &[&ws1]).await?;
        let out: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!([
                    r.get::<_, String>(0),
                    r.get::<_, Option<String>>(1),
                    r.get::<_, Option<String>>(2),
                    r.get::<_, Option<String>>(3)
                ])
            })
            .collect();
        Ok::<_, anyhow::Error>(out)
    };
    let inc = read_proj().await?;
    let reset_sql = "UPDATE joppa.board_cache SET first_view='{}'::jsonb WHERE workspace=$1";
    pool.get().await?.execute(reset_sql, &[&ws1]).await?;
    store::backfill_board(&pool).await?;
    ensure!(
        read_proj().await? == inc,
        "incremental projection diverged from full rebuild"
    );
    Ok(())
}
