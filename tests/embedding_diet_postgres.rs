//! Embedding diet integration test against isolated PostgreSQL with pgvector.
//! Verifies operational and quiet fields stay out of provider requests, revisions hold no
//! vectors, and comments stay searchable via full-text search.
#[path = "common/search_world.rs"]
mod world;
use anyhow::{Result, ensure};
use joppa::{embeddings::Embedder, store, store::search_indexer};
use serde_json::{Value, json};

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

async fn exec(pool: &deadpool_postgres::Pool, ws: &str, actor: &str, cmd: Value) -> Result<()> {
    let id = uuid::Uuid::new_v4().to_string();
    store::execute_input(pool, ws, actor, &id, &cmd).await?;
    Ok(())
}

async fn counts(pool: &deadpool_postgres::Pool, ws: &str) -> Result<(i64, i64)> {
    let sql = "SELECT (SELECT count(*) FROM joppa.search_documents WHERE workspace=$1 AND (embedding IS NULL OR embedding_profile IS DISTINCT FROM $2)), (SELECT count(*) FROM joppa.search_revisions WHERE workspace=$1 AND embedding IS NOT NULL)";
    let row = pool
        .get()
        .await?
        .query_one(sql, &[&ws, &joppa::embeddings::PROFILE])
        .await?;
    Ok((row.get(0), row.get(1)))
}

fn sent_texts(fake: &world::Fake) -> Vec<String> {
    fake.requests
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .cloned()
        .collect()
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn operational_quiet_and_comment_edits_send_zero_embedding_requests() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let pool = db().await?;
    let ws = format!("diet-{}", uuid::Uuid::new_v4().simple());
    let (owner_hex, commit_hex, contract_hex) = (
        format!("user-{}", "a".repeat(64)),
        "b".repeat(40),
        "c".repeat(64),
    );
    exec(
        &pool,
        &ws,
        &owner_hex,
        json!({"op":"workspace","title":"Diet"}),
    )
    .await?;
    store::enroll_service(&pool, &ws, &owner_hex, "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, &owner_hex, None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] = json!({
        "stage": {"type": "enum", "values": ["todo", "doing", "done"], "key_write": true, "reset_on_change": false},
        "tags": {"type": "list", "key_write": true, "reset_on_change": false},
        "priority": {"type": "enum", "values": ["p0", "p1", "p2"], "key_write": true, "reset_on_change": false},
        "returns": {"type": "number", "key_write": true, "reset_on_change": false},
        "return_note": {"type": "text", "key_write": true, "reset_on_change": false},
        "summary": {"type": "text"}
    });
    types["task"]["parents"] = json!(["ac"]);
    types["task"]["fields"] = json!({"stage": {"type": "enum", "values": ["todo", "doing", "done"], "key_write": true, "reset_on_change": false}});
    types["test"]["fields"] = json!({"repository": {"type": "enum", "values": ["app", "api"], "key_write": true}, "reporter_name": {"type": "text", "key_write": true}});
    let rev = tree["schema"]["revision"].clone();
    exec(
        &pool,
        &ws,
        &owner_hex,
        json!({"op":"set_tree_schema","revision":rev,"reason":"Configure schema","types":types}),
    )
    .await?;

    exec(&pool, &ws, &owner_hex, json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Billing rule","owner":owner_hex,"body":"Original billing requirement text."},"reason":"Seed"})).await?;
    exec(&pool, &ws, &owner_hex, json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"Reject negative amount","owner":owner_hex,"body":"Return HTTP 400 for negative sums.","summary":"Applies to card payments.","assignee":"worker-alpha","stage":"todo","tags":["urgent"],"priority":"p0","returns":1,"return_note":"Fix lint noise","before_launch":true,"depends_on":[],"commit":commit_hex,"ac_contract_hash":contract_hex,"runner":{"lease":{"expires_at":"2026-12-19T10:00:00Z"}},"delivery":{"branch":"feat/a","pr":7},"skip_commit":true},"reason":"Seed"})).await?;
    exec(&pool, &ws, &owner_hex, json!({"op":"save_object","kind":"task","id":"k1","revision":0,"parent":"ac:a1","data":{"title":"Implement guard","owner":owner_hex,"body":"Add validation in handler.","stage":"todo","assignee":"worker-beta","runner":{"lease":{"expires_at":"2026-12-19T10:00:00Z"}},"delivery":{"pr":7},"skip_commit":true},"reason":"Seed"})).await?;
    exec(&pool, &ws, &owner_hex, json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a1","data":{"title":"Negative sum test","owner":owner_hex,"body":"Asserts 400 status.","repository":"api","reporter_name":"suite::neg_amount"},"reason":"Seed"})).await?;

    let (fake, endpoint) = world::provider().await?;
    let embedder = Embedder::new("test-only-key".into(), endpoint)?;
    search_indexer::drain(&pool, &embedder).await?;
    ensure!(counts(&pool, &ws).await? == (0, 0), "docs only");
    let initial = sent_texts(&fake);
    ensure!(
        initial.len() == 4,
        "expected 4 current-doc vectors: {initial:?}"
    );
    let joined = initial.join("\n---\n");
    for allowed in [
        "Return HTTP 400 for negative sums.",
        "Applies to card payments.",
        "Requirement: Billing rule",
    ] {
        ensure!(
            joined.contains(allowed),
            "missing prose {allowed:?} in {joined}"
        );
    }
    for bad in [
        owner_hex.as_str(),
        commit_hex.as_str(),
        contract_hex.as_str(),
        "worker-alpha",
        "worker-beta",
        "Fix lint noise",
        "suite::neg_amount",
        "expires_at",
        "skip_commit",
        "\"stage\"",
        "\"priority\"",
        "\"delivery\"",
    ] {
        ensure!(
            !joined.contains(bad),
            "leaked non-prose {bad:?} in {joined}"
        );
    }

    // Operational, quiet, key_write, lease, and comment writes send zero provider requests.
    fake.requests.lock().unwrap().clear();
    let scope = store::ObjectScope {
        address: Some("ac:a1"),
        ..Default::default()
    };
    let mut ac_data =
        store::read_objects(&pool, &ws, &owner_hex, &scope).await?["document"]["data"].clone();
    ac_data["assignee"] = json!("worker-gamma");
    ac_data["stage"] = json!("doing");
    ac_data["tags"] = json!(["urgent", "retry"]);
    ac_data["priority"] = json!("p1");
    ac_data["returns"] = json!(2);
    ac_data["return_note"] = json!("Second retry operational note");
    ac_data["runner"] = json!({"lease": {"expires_at": "2026-12-19T10:03:00Z"}});
    ac_data["delivery"] = json!({"branch": "feat/b", "pr": 8});
    ac_data["skip_commit"] = json!(false);
    ac_data["commit"] = json!("d".repeat(40));
    ac_data["ac_contract_hash"] = json!("e".repeat(64));
    exec(&pool, &ws, &owner_hex, json!({"op":"save_object","kind":"ac","id":"a1","revision":1,"parent":"requirement:r1","data":ac_data,"reason":"Operational edit"})).await?;
    exec(
        &pool,
        &ws,
        &owner_hex,
        json!({"op":"note","target":"ac:a1","id":"c1","text":"UniqueAuditToken42 comment text"}),
    )
    .await?;
    exec(&pool, &ws, &owner_hex, json!({"op":"save_object","kind":"task","id":"k1","revision":1,"parent":"ac:a1","data":{"stage":"doing","assignee":"worker-delta","runner":{"lease":{"expires_at":"2026-12-19T10:06:00Z"}},"skip_commit":false},"reason":"Lease refresh"})).await?;
    exec(&pool, &ws, &owner_hex, json!({"op":"save_object","kind":"test","id":"t1","revision":1,"parent":"ac:a1","data":{"repository":"app","reporter_name":"suite::neg_amount_v2"},"reason":"Runner rename"})).await?;

    search_indexer::drain(&pool, &embedder).await?;
    ensure!(counts(&pool, &ws).await? == (0, 0), "post-metadata counts");
    let after_meta = sent_texts(&fake);
    ensure!(
        after_meta.is_empty(),
        "operational and comment edits sent requests: {after_meta:?}"
    );

    // FTS still finds the new comment even though no embedding request was sent.
    let found =
        store::search::find(&pool, "bot", &ws, "UniqueAuditToken42", None, 10, None).await?;
    ensure!(
        found["items"]
            .as_array()
            .is_some_and(|a| a.iter().any(|i| i["id"] == "a1")),
        "{found}"
    );

    // Editing parent body embeds only the parent once (deduped across doc and rev), zero children.
    fake.requests.lock().unwrap().clear();
    exec(&pool, &ws, &owner_hex, json!({"op":"save_object","kind":"requirement","id":"r1","revision":1,"parent":null,"data":{"title":"Billing rule","owner":owner_hex,"body":"Updated billing requirement text."},"reason":"Body edit"})).await?;
    search_indexer::drain(&pool, &embedder).await?;
    let after_parent = sent_texts(&fake);
    ensure!(
        after_parent.len() == 1 && after_parent[0].contains("Updated billing requirement text."),
        "{after_parent:?}"
    );

    // Editing AC body embeds only AC clean prose (no comment text, no operational fields, no children).
    fake.requests.lock().unwrap().clear();
    ac_data["body"] = json!("Return HTTP 422 for negative sums.");
    let ac_rev = store::read_objects(&pool, &ws, &owner_hex, &scope).await?["current_revision"]
        .as_u64()
        .unwrap();
    exec(&pool, &ws, &owner_hex, json!({"op":"save_object","kind":"ac","id":"a1","revision":ac_rev,"parent":"requirement:r1","data":ac_data,"reason":"Word change"})).await?;
    search_indexer::drain(&pool, &embedder).await?;
    let after_ac = sent_texts(&fake);
    ensure!(
        after_ac.len() == 1
            && after_ac[0].contains("HTTP 422")
            && !after_ac[0].contains("UniqueAuditToken42")
            && !after_ac[0].contains("worker-gamma")
            && counts(&pool, &ws).await? == (0, 0),
        "expected 1 clean AC vector and 0 revision vectors: {after_ac:?}"
    );

    // all_versions still finds old wording via FTS and stays semantic_status ready.
    let flags = store::search::Flags {
        all_versions: true,
        ..Default::default()
    };
    let hist = store::search::find_with(
        &pool,
        "bot",
        &ws,
        "HTTP 400",
        &Default::default(),
        10,
        Some(&embedder),
        flags,
    )
    .await?;
    ensure!(
        hist["semantic_status"] == "ready"
            && hist["items"]
                .as_array()
                .is_some_and(|a| a.iter().any(|i| i["id"] == "a1" && i["historical"] == true)),
        "{hist}"
    );
    Ok(())
}
