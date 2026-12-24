//! Deterministic mid-chunk invariant checks for chunked `flush_once`:
//! 1. Between two chunks, every AC is either fully old or fully new (never mixed across its
//!    tests), and every AC's `test_status` and board `rollup` tone agree with its own tests.
//! 2. Interleaved `save_object` edits and cross-chunk test moves (Chunk 2 -> Chunk 1 and
//!    Chunk 1 -> Chunk 2) produce 0 differences against full `backfill_board` after the last chunk.
use super::{pg_plan, read_proj};
use anyhow::{Context, Result, ensure};
use joppa::store::{self, BatchOperation};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const ACS: usize = 500;
const TESTS_PER_AC: usize = 4;

fn op(command: Value) -> BatchOperation {
    BatchOperation {
        reference: None,
        command,
    }
}

/// Seed a full journal-backed workspace with 500 ACs x 4 tests = 2000 tests (> CHUNK_TESTS=1500)
/// so real `backfill_board` can replay every event and compare field by field.
async fn seed_chunk_workspace(pool: &pg_plan::Pool, label: &str) -> Result<String> {
    let ws = pg_plan::workspace(pool, label).await?;
    let write = async |req: &str, cmd: Value| {
        store::execute_remote_input(pool, &ws, "owner", req, &cmd).await
    };
    let tree = store::tree_schema(pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["ac"]["references"] = json!({});
    let tr = json!({
        "statuses":{"pass":"pass","fail":"fail","skip":"skip","todo":"todo"},
        "green_if_all":["pass"],"red_if_any":["fail"],"same_commit":"fail_wins",
        "reset_on_change":true,"max_tests":200,"max_results":1000,"failure_field":"note",
        "fields":[
            {"name":"note","title":"Note","type":"text","max_length":1024},
            {"name":"env","title":"Env","type":"enum","values":["dev","prod"]}
        ]
    });
    write(
        "schema",
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Schema","types":types,"filters":["env"],"test_results":tr}),
    )
    .await?;
    write(
        "r0",
        json!({"op":"save_object","kind":"requirement","id":"r0","revision":0,"parent":null,"data":{"title":"R0","owner":"owner","body":"B"},"reason":"Seed"}),
    )
    .await?;
    let mut batch = Vec::with_capacity(100);
    let mut seq = 0usize;
    for a in 0..ACS {
        let ac_id = format!("a{a:03}");
        batch.push(op(json!({
            "op":"save_object","kind":"ac","id":ac_id,"revision":0,"parent":"requirement:r0",
            "data":{"title":format!("AC {a:03}"),"owner":"owner","body":"B"},"reason":"Seed"
        })));
        for k in 0..TESTS_PER_AC {
            let tid = format!("t{a:03}_{k}");
            batch.push(op(json!({
                "op":"save_object","kind":"test","id":tid,"revision":0,"parent":format!("ac:a{a:03}"),
                "data":{"title":format!("suite > a{a:03} > {k}"),"owner":"owner"},"reason":"Seed"
            })));
            if batch.len() >= 95 {
                seq += 1;
                store::execute_batch(pool, &ws, "owner", &format!("seed-{seq}"), &batch).await?;
                batch.clear();
            }
        }
    }
    if !batch.is_empty() {
        seq += 1;
        store::execute_batch(pool, &ws, "owner", &format!("seed-{seq}"), &batch).await?;
    }
    Ok(ws)
}

fn all_results(status_first: &str) -> Vec<Value> {
    let mut out = Vec::with_capacity(ACS * TESTS_PER_AC);
    for a in 0..ACS {
        for k in 0..TESTS_PER_AC {
            let st = if k == 0 { status_first } else { "pass" };
            out.push(json!({"test":format!("test:t{a:03}_{k}"),"status":st,"env":"dev"}));
        }
    }
    out
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn chunk_boundary_keeps_each_ac_atomic_and_mid_chunk_saves_match_backfill() -> Result<()> {
    let pool = pg_plan::db().await?;
    let ws = seed_chunk_workspace(&pool, "ci-chunk").await?;

    // Baseline report on commit 0000001: all 2000 tests pass (every AC green).
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"0000001","results":all_results("pass")}),
    )
    .await?;
    store::flush_reports(&pool, &ws).await?;

    // Pause background pour and submit commit 0000002 (2000 tests, k=0 flips pass->fail on every AC).
    let _hold = store::hold_pending_pour(&ws);
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"0000002","results":all_results("fail")}),
    )
    .await?;

    // Execute strictly Chunk 1 (1500 tests = 375 ACs) and inspect state BEFORE Chunk 2 runs.
    ensure!(
        store::flush_report_step(&pool, &ws).await?,
        "chunk 1 must run"
    );
    let conn = pool.get().await?;
    let cursor: Option<String> = conn
        .query_one(
            "SELECT first_view->>'pending_after' FROM joppa.board_cache WHERE workspace=$1",
            &[&ws],
        )
        .await?
        .get(0);
    let cursor = cursor.context("expected pending_after cursor between chunk 1 and chunk 2")?;
    ensure!(
        !cursor.is_empty(),
        "pending_after must name the last chunk-1 AC"
    );

    // Condition 1: every AC is fully old (0000001/green) or fully new (0000002/red), never mixed,
    // and its test_status + board tone match its own child tests.
    let rows = conn
        .query(
            "SELECT address, kind, parent, test_status::text, COALESCE(rollup->'signal'->>'tone',signal->>'tone') FROM joppa.objects WHERE workspace=$1 AND present AND kind IN ('ac','test') ORDER BY address",
            &[&ws],
        )
        .await?;
    let mut ac_rows: BTreeMap<String, (Value, String)> = BTreeMap::new();
    let mut tests_by_ac: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for r in rows {
        let (addr, kind, parent, ts_txt, tone): (String, String, Option<String>, String, String) =
            (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
        let ts: Value = serde_json::from_str(&ts_txt)?;
        if kind == "ac" {
            ac_rows.insert(addr, (ts, tone));
        } else if let Some(p) = parent {
            tests_by_ac.entry(p).or_default().push(ts);
        }
    }
    let (mut done_acs, mut todo_acs) = (vec![], vec![]);
    for (ac, (ac_ts, ac_tone)) in &ac_rows {
        let children = tests_by_ac.get(ac).context("AC missing child tests")?;
        let commits: BTreeSet<&str> = children
            .iter()
            .filter_map(|c| c["commit"].as_str())
            .collect();
        ensure!(commits.len() == 1, "{ac} mixed commits: {commits:?}");
        let commit = *commits.iter().next().unwrap();
        ensure!(
            ac_ts["commit"].as_str() == Some(commit),
            "{ac} commit mismatch"
        );
        let expected: Vec<&Value> = children.iter().map(|c| &c["tests"][0]).collect();
        let actual: Vec<&Value> = ac_ts["tests"]
            .as_array()
            .context("ac tests")?
            .iter()
            .collect();
        ensure!(actual == expected, "{ac} test_status.tests mismatch");
        ensure!(
            ac_ts["status"].as_str() == Some(ac_tone.as_str()),
            "{ac} tone mismatch"
        );
        if commit == "0000002" {
            done_acs.push(ac.clone());
        } else {
            ensure!(commit == "0000001", "unexpected commit {commit}");
            todo_acs.push(ac.clone());
        }
    }
    ensure!(
        !done_acs.is_empty() && !todo_acs.is_empty() && done_acs.len() + todo_acs.len() == ACS,
        "expected split chunks, got {}/{}",
        done_acs.len(),
        todo_acs.len()
    );
    let (done1, done2) = (&done_acs[0], &done_acs[1]);
    let (todo1, todo2) = (&todo_acs[0], &todo_acs[1]);

    // Condition 2: between Chunk 1 and Chunk 2, edit a test in Chunk 2, move a test Chunk 2 -> Chunk 1,
    // and move a test Chunk 1 -> Chunk 2.
    let tid_of = |ac: &str, k: usize| format!("t{}_{k}", ac.strip_prefix("ac:a").unwrap());
    let write = async |req: &str, cmd: Value| {
        store::execute_remote_input(&pool, &ws, "owner", req, &cmd).await
    };
    write(
        "mid-edit",
        json!({"op":"save_object","kind":"test","id":tid_of(todo1, 0),"revision":1,"parent":todo1,"data":{"title":"renamed mid-chunk","owner":"owner"},"reason":"Edit mid-chunk"}),
    )
    .await?;
    write(
        "mid-move-2to1",
        json!({"op":"save_object","kind":"test","id":tid_of(todo2, 1),"revision":1,"parent":done1,"data":{"title":"moved 2 to 1","owner":"owner"},"reason":"Move 2->1"}),
    )
    .await?;
    write(
        "mid-move-1to2",
        json!({"op":"save_object","kind":"test","id":tid_of(done2, 2),"revision":1,"parent":todo2,"data":{"title":"moved 1 to 2","owner":"owner"},"reason":"Move 1->2"}),
    )
    .await?;

    // Finish Chunk 2 (queue drains cleanly).
    ensure!(
        store::flush_report_step(&pool, &ws).await?,
        "chunk 2 must run"
    );
    ensure!(
        !store::flush_report_step(&pool, &ws).await?,
        "queue must be empty after chunk 2"
    );

    // Full journal replay via backfill_board must have 0 differences field by field.
    let inc = read_proj(&pool, &ws).await?;
    conn.execute("DELETE FROM joppa.objects WHERE workspace=$1", &[&ws])
        .await?;
    conn.execute(
        "UPDATE joppa.board_cache SET first_view='{}'::jsonb WHERE workspace=$1",
        &[&ws],
    )
    .await?;
    store::backfill_board(&pool).await?;
    ensure!(
        read_proj(&pool, &ws).await? == inc,
        "mid-chunk edits/moves diverged from full backfill_board rebuild"
    );
    conn.execute("SELECT joppa.purge_workspace($1)", &[&ws])
        .await?;
    Ok(())
}
