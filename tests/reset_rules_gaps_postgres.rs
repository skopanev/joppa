//! Postgres integration tests closing ac:dyr3wgw4 and ac:7tqrjce3 coverage gaps:
//! 1. Schema refusals (>10 rules, repeated on, >20 set, unknown set field, non-boolean force,
//!    unknown rule key, legacy reset_rule inside fields) and zero stored object mutations.
//! 2. Runtime paths: write key + objects_fast_save non-ledger save, resend of old target value,
//!    no reset on create, archive, restore, note, and record_results, plus full journal replay.
use anyhow::{Result, ensure};
use joppa::{store, write_key};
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

async fn set_schema(
    pool: &deadpool_postgres::Pool,
    ws: &str,
    rev: &Value,
    types: Value,
) -> Result<Value> {
    exec(
        pool,
        ws,
        json!({"op":"set_tree_schema","revision":rev,"reason":"Schema","types":types}),
    )
    .await
}

async fn data_of(pool: &deadpool_postgres::Pool, ws: &str, addr: &str) -> Result<Value> {
    let scope = store::ObjectScope {
        address: Some(addr),
        ..Default::default()
    };
    Ok(store::read_objects(pool, ws, "bot", &scope).await?["document"]["data"].clone())
}

async fn snapshot(pool: &deadpool_postgres::Pool, ws: &str) -> Result<Vec<(String, i32, Value)>> {
    let sql = "SELECT address, revision, document::text FROM joppa.objects WHERE workspace=$1 ORDER BY address";
    let rows = pool.get().await?.query(sql, &[&ws]).await?;
    rows.iter()
        .map(|r| Ok((r.get(0), r.get(1), serde_json::from_str(r.get(2))?)))
        .collect()
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn reset_rules_schema_refusals_keep_stored_objects_untouched() -> Result<()> {
    let pool = db().await?;
    let ws = format!("reset-schema-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"ResetSchema"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut base = tree["schema"]["types"].clone();
    base["requirement"]["root"] = json!(true);
    base["requirement"]["parents"] = json!([]);
    base["ac"]["references"] = json!({});
    let mut fields = serde_json::Map::new();
    fields.insert(
        "stage".into(),
        json!({"type":"enum","values":["triage","done"],"reset_on_change":false}),
    );
    for i in 0..21 {
        fields.insert(
            format!("f{i}"),
            json!({"type":"text","reset_on_change":false}),
        );
    }
    base["ac"]["fields"] = Value::Object(fields);
    set_schema(&pool, &ws, &tree["schema"]["revision"], base.clone()).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"R1","owner":"owner","body":"B"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"B","stage":"done","assignee":"worker1"},"reason":"Seed"})).await?;
    let rev = store::tree_schema(&pool, &ws, "owner", None).await?["schema"]["revision"].clone();

    let eleven: Vec<Value> = (0..11)
        .map(|i| json!({"on":["body"],"set":{format!("f{i}"):null}}))
        .collect();
    let twenty_one: serde_json::Map<String, Value> =
        (0..21).map(|i| (format!("f{i}"), Value::Null)).collect();
    for (needle, rules) in [
        ("at most 10", json!(eleven)),
        (
            "duplicate reset_rules.on",
            json!([{"on":["body","body"],"set":{"stage":"triage"}}]),
        ),
        ("1 to 20", json!([{"on":["body"],"set":twenty_one}])),
        (
            "unknown reset_rules.set",
            json!([{"on":["body"],"set":{"missing":null}}]),
        ),
        (
            "invalid type",
            json!([{"on":["body"],"set":{"stage":"triage"},"force":"yes"}]),
        ),
        (
            "unknown field",
            json!([{"on":["body"],"set":{"stage":"triage"},"extra":1}]),
        ),
    ] {
        let mut types = base.clone();
        types["ac"]["reset_rules"] = rules;
        let err = set_schema(&pool, &ws, &rev, types)
            .await
            .unwrap_err()
            .to_string();
        ensure!(err.contains(needle), "expected '{needle}' in '{err}'");
    }

    // Legacy reset_rule inside a field definition is refused.
    let mut legacy = base.clone();
    legacy["ac"]["fields"]["stage"]["reset_rule"] = json!({"on":["body"],"to":"triage"});
    let err = set_schema(&pool, &ws, &rev, legacy)
        .await
        .unwrap_err()
        .to_string();
    ensure!(
        err.contains("unknown field"),
        "unexpected legacy error: {err}"
    );

    // Adding valid reset_rules does not modify any stored object.
    let before = snapshot(&pool, &ws).await?;
    let mut valid = base.clone();
    valid["ac"]["reset_rules"] = json!([{"on":["body"],"set":{"stage":"triage","assignee":null}}]);
    set_schema(&pool, &ws, &rev, valid).await?;
    ensure!(snapshot(&pool, &ws).await? == before);
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn reset_rules_handle_write_key_fast_save_resend_non_triggers_and_replay() -> Result<()> {
    let pool = db().await?;
    let ws = format!("reset-runtime-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"ResetRuntime"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] =
        json!({"stage":{"type":"enum","values":["triage","done"],"reset_on_change":false}});
    types["ac"]["reset_rules"] = json!([{"on":["body"],"set":{"stage":"triage","assignee":null}}]);
    types["card"] = json!({
        "title":"Cards","role":"document","status":"none","root":true,"parents":[],
        "fields":{"metrics":{"type":"text","key_write":true},"stage":{"type":"enum","values":["triage","done"]},"review_note":{"type":"text"}},
        "reset_rules":[{"on":["metrics"],"set":{"stage":"triage","review_note":null,"assignee":null}}]
    });
    set_schema(&pool, &ws, &tree["schema"]["revision"], types).await?;

    // 1. Create does not fire reset_rules.
    exec(&pool, &ws, json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"R1","owner":"owner","body":"B"},"reason":"Seed"})).await?;
    let created = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"V1","stage":"done","assignee":"worker1"},"reason":"Seed"})).await?;
    ensure!(created["object"].get("reset").is_none());
    let d = data_of(&pool, &ws, "ac:a1").await?;
    ensure!(d["stage"] == "done" && d["assignee"] == "worker1");

    // 2. Non-trigger operations (note, record_results, archive, restore) never reset fields.
    exec(&pool, &ws, json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a1","data":{"title":"tests/x.rs > t1","owner":"owner"},"reason":"Bind"})).await?;
    exec(
        &pool,
        &ws,
        json!({"op":"note","target":"ac:a1","id":"n1","text":"Comment"}),
    )
    .await?;
    let args = json!({"workspace":&ws,"commit":"aaaaaaa","results":[{"test":"tests/x.rs > t1","status":"pass"}]});
    store::record_results(&pool, &ws, "owner", &args).await?;
    let d = data_of(&pool, &ws, "ac:a1").await?;
    ensure!(d["stage"] == "done" && d["assignee"] == "worker1");

    exec(&pool, &ws, json!({"op":"save_object","kind":"card","id":"c1","revision":0,"parent":null,"data":{"title":"C1","owner":"owner","metrics":"v1","stage":"done","review_note":"ok","assignee":"worker2"},"reason":"Seed"})).await?;
    exec(
        &pool,
        &ws,
        json!({"op":"archive_object","target":"card:c1","revision":1,"reason":"Hide"}),
    )
    .await?;
    exec(
        &pool,
        &ws,
        json!({"op":"restore_object","target":"card:c1","revision":2,"reason":"Back"}),
    )
    .await?;
    let d = data_of(&pool, &ws, "card:c1").await?;
    ensure!(d["stage"] == "done" && d["assignee"] == "worker2");

    // 3. Resending the old target value alongside a changed trigger still resets the target.
    let resend = exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":1,"parent":"requirement:r1","data":{"body":"V2","stage":"done"},"reason":"Resend old stage"})).await?;
    ensure!(
        resend["object"]["reset"] == json!(["assignee", "stage"]),
        "{resend}"
    );
    let d = data_of(&pool, &ws, "ac:a1").await?;
    ensure!(d["stage"] == "triage" && d.get("assignee").is_none());

    // 4. Write-key save on a non-ledger document exercises both write_key and objects_fast_save.
    let unchanged = write_key::scope(Some(ws.clone()), async {
        exec(&pool, &ws, json!({"op":"save_object","kind":"card","id":"c1","revision":3,"data":{"metrics":"v1"},"reason":"No-op"})).await
    }).await?;
    ensure!(
        unchanged["object"]["revision"] == 3 && unchanged["object"].get("reset").is_none(),
        "{unchanged}"
    );

    let wk = write_key::scope(Some(ws.clone()), async {
        exec(&pool, &ws, json!({"op":"save_object","kind":"card","id":"c1","revision":3,"data":{"metrics":"v2"},"reason":"Update"})).await
    }).await?;
    ensure!(
        wk["object"]["revision"] == 4
            && wk["object"]["reset"] == json!(["assignee", "review_note", "stage"]),
        "{wk}"
    );
    let d = data_of(&pool, &ws, "card:c1").await?;
    ensure!(
        d["metrics"] == "v2"
            && d["stage"] == "triage"
            && d.get("review_note").is_none()
            && d.get("assignee").is_none()
    );

    // 5. Full journal replay rebuilds the exact same state.
    let before = snapshot(&pool, &ws).await?;
    pool.get()
        .await?
        .execute(
            "UPDATE joppa.board_cache SET first_view='{}'::jsonb WHERE workspace=$1",
            &[&ws],
        )
        .await?;
    store::backfill_board(&pool).await?;
    ensure!(snapshot(&pool, &ws).await? == before);
    Ok(())
}
