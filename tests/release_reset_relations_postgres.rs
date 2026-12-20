//! Postgres integration tests for:
//! 1. `types.<kind>.reset_rules` (`on`, `set`, `force`) resetting multiple fields and `assignee`.
//! 2. `empty` and `filled` with `relations.<key>` (including `tiers`, archived targets, unknown key).
//! 3. Refusal of `parent.` and `ancestor:` keys in `order` and `fields` while keeping `group_by`.
use anyhow::{Result, ensure};
use joppa::{
    dependency_order::Order, node_counts::Aggregate, node_filter::NodeFilter, read_compact, store,
};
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
    let id = uuid::Uuid::new_v4().to_string();
    store::execute_input(pool, ws, "owner", &id, &cmd).await
}

async fn read_one(pool: &deadpool_postgres::Pool, ws: &str, addr: &str) -> Result<Value> {
    let scope = store::ObjectScope {
        address: Some(addr),
        ..Default::default()
    };
    store::read_objects(pool, ws, "bot", &scope).await
}

async fn list(
    pool: &deadpool_postgres::Pool,
    ws: &str,
    args: Value,
    all_versions: bool,
) -> Result<Vec<String>> {
    let scope = store::ObjectScope {
        filter: NodeFilter::parse(&args)?,
        order: Order::parse(&args["order"])?,
        limit: 50,
        all_versions,
        ..Default::default()
    };
    let reply = store::read_objects(pool, ws, "bot", &scope).await?;
    Ok(reply["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["address"].as_str().map(str::to_owned))
        .collect())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn reset_rules_relations_empty_filled_and_group_by_refusals_work_end_to_end() -> Result<()> {
    let pool = db().await?;
    let ws = format!("rel-reset-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"RelReset"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["source"] = json!({"title":"Source","role":"document","status":"none","root":true,"source":true,"parents":[]});
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["requirement"]["fields"] = json!({"priority": {"type": "enum", "values": ["p0", "p1"]}});
    types["ac"]["references"] = json!({
        "sources": {"title": "Sources", "target": "source", "multiple": true, "required": false}
    });
    types["ac"]["fields"] = json!({
        "stage": {"type": "enum", "values": ["to_decide", "to_audit", "done"], "reset_on_change": false},
        "approved_revision": {"type": "number"},
        "return_note": {"type": "text", "reset_on_change": false},
        "tags": {"type": "list", "reset_on_change": false}
    });
    types["ac"]["reset_rules"] = json!([
        {"on": ["title", "body", "sources", "relations.depends_on"], "set": {"stage": "to_decide", "return_note": null, "assignee": null}},
        {"on": ["contract"], "set": {"approved_revision": null}, "force": true}
    ]);
    let rev = tree["schema"]["revision"].clone();
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":rev,"reason":"Configure reset_rules","types":types}),
    )
    .await?;

    for seed in [
        json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Req","owner":"owner","body":"Rule","priority":"p0"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"ac","id":"dep_live","revision":0,"parent":"requirement:r1","data":{"title":"DepLive","owner":"owner","body":"B"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"ac","id":"dep_arch","revision":0,"parent":"requirement:r1","data":{"title":"DepArch","owner":"owner","body":"B"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"V1","stage":"done","approved_revision":1,"return_note":"old","assignee":"worker1"},"reason":"Seed"}),
        json!({"op":"save_object","kind":"ac","id":"a2","revision":0,"parent":"requirement:r1","data":{"title":"A2","owner":"owner","body":"V1","stage":"done"},"relations":{"depends_on":{"edges":[{"to":"ac:dep_arch"}]},"related":{"edges":[{"to":"ac:dep_live"}]}},"reason":"Seed"}),
    ] {
        exec(&pool, &ws, seed).await?;
    }

    // 1. Quiet edit keeps all fields with no reset key in reply.
    let quiet = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":1,"data":{"tags":["urgent"]},"reason":"Tag"})).await?;
    ensure!(quiet["object"].get("reset").is_none());
    let a1 = read_one(&pool, &ws, "ac:a1").await?;
    ensure!(
        a1["document"]["data"]["stage"] == "done"
            && a1["document"]["data"]["assignee"] == "worker1"
    );

    // 2. Body edit resets multiple fields at once (stage, return_note, assignee, approved_revision).
    let body_res = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":2,"data":{"body":"V2","stage":"done","approved_revision":2},"reason":"Body"})).await?;
    ensure!(
        body_res["object"]["reset"]
            == json!(["approved_revision", "assignee", "return_note", "stage"])
    );
    let a1 = read_one(&pool, &ws, "ac:a1").await?;
    let d = &a1["document"]["data"];
    ensure!(
        d["stage"] == "to_decide"
            && d.get("assignee").is_none()
            && d.get("return_note").is_none()
            && d.get("approved_revision").is_none()
    );

    // 3. Explicit stage and assignee changes win under force: false while force: true still clears approved_revision.
    let exp_res = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":3,"data":{"body":"V3","stage":"to_audit","assignee":"worker2","approved_revision":3},"reason":"Explicit"})).await?;
    ensure!(exp_res["object"]["reset"] == json!(["approved_revision"]));
    let d = &read_one(&pool, &ws, "ac:a1").await?["document"]["data"];
    ensure!(
        d["stage"] == "to_audit"
            && d["assignee"] == "worker2"
            && d.get("approved_revision").is_none()
    );

    // 4. Adding depends_on triggers relations.depends_on and resets both stage and assignee.
    let dep_res = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":4,"relations":{"depends_on":{"edges":[{"to":"ac:dep_live"}]}},"reason":"Link dep"})).await?;
    ensure!(dep_res["object"]["reset"] == json!(["assignee", "stage"]));
    let d = &read_one(&pool, &ws, "ac:a1").await?["document"]["data"];
    ensure!(d["stage"] == "to_decide" && d.get("assignee").is_none());

    // 5. empty / filled with relations.<key> across live, archived target, tiers, and unknown key.
    ensure!(
        list(
            &pool,
            &ws,
            json!({"kind":"ac","filled":["relations.depends_on"]}),
            false
        )
        .await?
            == ["ac:a1", "ac:a2"]
    );
    ensure!(list(&pool, &ws, json!({"kind":"ac","empty":["relations.related"],"tiers":[{"filled":["relations.depends_on"]},{"empty":["relations.depends_on"]}]}), false).await? == ["ac:a1", "ac:dep_arch", "ac:dep_live"]);

    exec(
        &pool,
        &ws,
        json!({"op":"archive_object","target":"ac:dep_arch","revision":1,"reason":"Retire"}),
    )
    .await?;
    ensure!(
        list(
            &pool,
            &ws,
            json!({"kind":"ac","filled":["relations.depends_on"]}),
            false
        )
        .await?
            == ["ac:a1"]
    );
    ensure!(
        list(
            &pool,
            &ws,
            json!({"kind":"ac","empty":["relations.depends_on"]}),
            false
        )
        .await?
            == ["ac:a2", "ac:dep_live"]
    );
    ensure!(
        list(
            &pool,
            &ws,
            json!({"kind":"ac","filled":["relations.depends_on"]}),
            true
        )
        .await?
            == ["ac:a1", "ac:a2"]
    );
    let bad_rel = list(
        &pool,
        &ws,
        json!({"kind":"ac","empty":["relations.bogus"]}),
        false,
    )
    .await
    .unwrap_err()
    .to_string();
    ensure!(bad_rel == "unknown link relation", "bad rel: {bad_rel}");

    // 6. parent. and ancestor: keys are refused in order and fields, while group_by keeps working.
    ensure!(
        Order::parse(&json!("parent.data.priority"))
            .unwrap_err()
            .to_string()
            .contains("has_parent")
    );
    ensure!(
        Order::parse(&json!("ancestor:requirement"))
            .unwrap_err()
            .to_string()
            .contains("group_by")
    );
    ensure!(
        read_compact::check_fields(&["parent.data.priority".into()], |_| true)
            .unwrap_err()
            .to_string()
            .contains("has_parent")
    );
    ensure!(read_compact::check_fields(&["ancestor:requirement".into()], |_| true).is_err());
    let agg =
        Aggregate::parse(&json!({"group_by": ["parent.data.priority"]}), ["group_by"])?.unwrap();
    let grouped = store::count_objects(
        &pool,
        &ws,
        "bot",
        &NodeFilter::of(None, Some("ac")),
        &agg,
        false,
    )
    .await?;
    ensure!(
        grouped["groups"][0]["parent.data.priority"] == "p0",
        "group_by: {grouped}"
    );
    Ok(())
}
