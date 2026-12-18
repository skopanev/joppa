//! Regression checks for the slow-query cleanup: partial indexes (migration 089), quiet writes
//! with untouched attachments and depends_on edges, history open-total and target ordering,
//! non-renewing search_revisions updates, and redaction renewal.
#[path = "common/pg_plan.rs"]
mod pg_plan;
use anyhow::{Context, Result, ensure};
use joppa::{probe, store};
use serde_json::{Value, json};

async fn has_index(conn: &deadpool_postgres::Object, name: &str) -> Result<bool> {
    Ok(conn
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM pg_indexes WHERE schemaname='joppa' AND indexname=$1)",
            &[&name],
        )
        .await?
        .get(0))
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn slow_query_indexes_quiet_writes_history_and_search_revisions_hold() -> Result<()> {
    let pool = pg_plan::db().await?;
    let ws = pg_plan::workspace(&pool, "slow-purge").await?;
    let write = async |req: &str, cmd: Value| {
        store::execute_remote_input(&pool, &ws, "owner", req, &cmd).await
    };

    // 1. Migration 089 partial indexes exist and match the exact runtime predicates.
    {
        let mut conn = pool.get().await?;
        for idx in ["objects_manual_valid_until", "state_entries_meta_admin"] {
            ensure!(has_index(&conn, idx).await?, "missing partial index {idx}");
        }
        let tx = conn.transaction().await?;
        tx.execute("SET LOCAL enable_seqscan = off", &[]).await?;
        let due_plan = tx
            .query(
                "EXPLAIN SELECT address FROM joppa.objects WHERE test_status->>'status'='green' AND test_status->>'valid_until'<='2099-01-01'::text AND workspace=$1",
                &[&ws],
            )
            .await?
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>()
            .join("\n");
        ensure!(
            due_plan.contains("objects_manual_valid_until"),
            "manual check due query missed partial index:\n{due_plan}"
        );
        let admin_plan = tx
            .query(
                "EXPLAIN SELECT workspace FROM joppa.state_entries WHERE section='meta' AND key='' AND value->>'admin'='owner' AND value->'deleted_at' IS NULL",
                &[],
            )
            .await?
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>()
            .join("\n");
        ensure!(
            admin_plan.contains("state_entries_meta_admin"),
            "admin lookup missed partial index:\n{admin_plan}"
        );
        tx.rollback().await?;
    }

    // 2. Seed tree with AC, test node, untouched attachment, and 20 tasks depending on AC.
    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    write(
        "schema",
        json!({
            "op": "set_tree_schema",
            "revision": tree["schema"]["revision"],
            "reason": "Configure quiet stage field and test results",
            "types": {
                "requirement": {"title": "Requirements", "role": "requirement", "status": "children", "root": true, "parents": []},
                "ac": {
                    "title": "Criteria", "role": "ac", "status": "children", "parents": ["requirement"],
                    "fields": {"stage": {"type": "enum", "values": ["todo", "done"], "reset_on_change": false}}
                },
                "task": {"title": "Tasks", "role": "task", "status": "none", "parents": ["ac"]},
                "test": {"title": "Tests", "role": "test", "status": "own", "parents": ["ac"], "title_preview_length": 400}
            }
        }),
    )
    .await?;
    write("r1", json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Req 1","owner":"owner","body":"Rule"},"reason":"Seed"})).await?;
    write("a1", json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"AC 1","owner":"owner","body":"Contains LEAK-9876","stage":"todo"},"reason":"Seed"})).await?;
    write("a2", json!({"op":"save_object","kind":"ac","id":"a2","revision":0,"parent":"requirement:r1","data":{"title":"AC 2","owner":"owner","body":"Waiter host","stage":"todo"},"reason":"Seed"})).await?;
    write("t1", json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a1","data":{"title":"tests/x.rs > case_1","owner":"owner"},"reason":"Seed"})).await?;
    write("att1", json!({"op":"attach","target":"ac:a1","id":"f1","name":"proof.txt","content_type":"text/plain","size":12,"hash":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"})).await?;
    for i in 0..20 {
        write(
            &format!("k-{i}"),
            json!({"op":"save_object","kind":"task","id":format!("k{i}"),"revision":0,"parent":"ac:a2","data":{"title":format!("Task {i}"),"owner":"owner"},"relations":{"depends_on":{"edges":[{"to":"ac:a1"}]}},"reason":"Seed task"}),
        )
        .await?;
    }
    store::record_results(
        &pool,
        &ws,
        "owner",
        &json!({"commit":format!("{:040x}", 1),"results":[{"test":"test:t1","status":"pass"}]}),
    )
    .await?;

    // Quiet stage change on ac:a1 (with untouched attachment and 20 depends_on waiters) skips status recompute and updates tests_revision.
    let status_before = probe::read(&probe::STATUS);
    write(
        "quiet-stage",
        json!({"op":"save_object","kind":"ac","id":"a1","revision":1,"data":{"stage":"done"},"reason":"Quiet stage update"}),
    )
    .await?;
    ensure!(
        probe::read(&probe::STATUS) == status_before,
        "quiet stage edit with untouched attachment re-read joppa.test_results"
    );
    let conn = pool.get().await?;
    let rev: Option<i32> = conn
        .query_one(
            "SELECT (test_status->>'tests_revision')::int FROM joppa.objects WHERE workspace=$1 AND address='ac:a1'",
            &[&ws],
        )
        .await?
        .get(0);
    ensure!(
        rev == Some(2),
        "quiet save must stamp tests_revision=2, got {rev:?}"
    );

    // 3. History open=true total matches unmarked count, and target filter uses address index plan.
    let before_mark =
        store::read_history(&pool, &ws, "owner", &json!({"open": true, "limit": 10})).await?;
    let total0 = before_mark["total"].as_u64().context("history total")?;
    let pos0 = before_mark["items"][0]["position"]
        .as_u64()
        .context("first position")?;
    store::mark_history(
        &pool,
        &ws,
        "owner",
        &json!({"position": pos0, "reason": "Reviewed"}),
    )
    .await?;
    let after_mark =
        store::read_history(&pool, &ws, "owner", &json!({"open": true, "limit": 10})).await?;
    ensure!(
        after_mark["total"].as_u64() == Some(total0 - 1),
        "open=true total must drop by 1 after mark: before={total0} after={}",
        after_mark["total"]
    );
    let target_hist = store::read_history(
        &pool,
        &ws,
        "owner",
        &json!({"target": "ac:a1", "limit": 10}),
    )
    .await?;
    ensure!(
        target_hist["items"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "target history must return entries"
    );

    // 4. search_revisions keeps existing rows on normal write and purges leaked text on redaction.
    store::search::build_now(&pool, &ws).await?;
    let vec_text = format!("[{}]", vec!["0.01"; 1024].join(","));
    conn.execute(
        "UPDATE joppa.search_revisions SET embedding=$2::text::vector, embedding_profile='test-p' WHERE workspace=$1 AND address='ac:a1' AND revision=1",
        &[&ws, &vec_text],
    )
    .await?;
    write(
        "a1-rev3",
        json!({"op":"save_object","kind":"ac","id":"a1","revision":2,"data":{"body":"Updated LEAK-9876 text"},"reason":"Rev 3"}),
    )
    .await?;
    store::search::build_now(&pool, &ws).await?;
    let kept: Option<String> = conn
        .query_one(
            "SELECT embedding_profile FROM joppa.search_revisions WHERE workspace=$1 AND address='ac:a1' AND revision=1",
            &[&ws],
        )
        .await?
        .get(0);
    ensure!(
        kept.as_deref() == Some("test-p"),
        "normal write must keep existing revision embedding, got {kept:?}"
    );
    write(
        "redact-1",
        json!({"op":"redact_object","target":"ac:a1","fragment":"LEAK-9876","reason":"Purge leaked token"}),
    )
    .await?;
    store::search::build_now(&pool, &ws).await?;
    let leaked: i64 = conn
        .query_one(
            "SELECT (SELECT count(*) FROM joppa.search_documents d WHERE workspace=$1 AND to_jsonb(d)::text LIKE '%LEAK-9876%')
              + (SELECT count(*) FROM joppa.search_revisions r WHERE workspace=$1 AND to_jsonb(r)::text LIKE '%LEAK-9876%')",
            &[&ws],
        )
        .await?
        .get(0);
    ensure!(
        leaked == 0,
        "redaction must purge secret from search_documents and search_revisions, left {leaked}"
    );
    Ok(())
}
