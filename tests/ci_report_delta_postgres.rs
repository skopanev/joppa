//! Postgres integration test and 10k-result benchmark for CI delta report projection.
#[path = "ci_report_delta_postgres/chunk_invariants.rs"]
mod chunk_invariants;
#[path = "ci_report_delta_postgres/edge_cases.rs"]
mod edge_cases;
#[path = "common/pg_plan.rs"]
mod pg_plan;
#[path = "ci_report_delta_postgres/seed.rs"]
mod seed;
use anyhow::{Context, Result, ensure};
use joppa::store;
use seed::{ACTIVE_TESTS, SIBLING_TESTS, seed_10k_workspace};
use serde_json::{Value, json};
use std::time::Instant;

pub(crate) async fn read_proj(pool: &pg_plan::Pool, ws: &str) -> Result<Vec<Value>> {
    let sql = "SELECT address, test_status::text, rollup::text, dims::text, dim_tones::text, computed::text FROM joppa.objects WHERE workspace=$1 ORDER BY address";
    let rows = pool.get().await?.query(sql, &[&ws]).await?;
    Ok(rows
        .iter()
        .map(|r| {
            let s = |i| r.get::<_, Option<String>>(i);
            json!([r.get::<_, String>(0), s(1), s(2), s(3), s(4), s(5)])
        })
        .collect())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pg_stat_statements"]
async fn benchmark_10k_ci_delta_report_matches_full_rebuild() -> Result<()> {
    let pool = pg_plan::db().await?;
    let conn = pool.get().await?;
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .context("pg_stat_statements required")?;
    let ws = seed_10k_workspace(&pool).await?;

    // Seed 1 oldest prod failure on t0, 50 older untagged sibling reports, and baseline 9800 dev run.
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"0000001","results":[{"test":"test:t0","status":"fail","env":"prod","repo":"svc","note":"prod boom"}]}),
    )
    .await?;
    for i in 2..=51 {
        let sibs: Vec<Value> = (0..25)
            .map(|k| {
                let idx = ((i - 2) * 24 + k) % (SIBLING_TESTS as usize);
                json!({"test":format!("test:s{idx}"),"status":"pass","repo":"app"})
            })
            .collect();
        store::record_results_bulk(
            &pool,
            &ws,
            "owner",
            &json!({"commit":format!("{i:07x}"),"results":sibs}),
        )
        .await?;
    }
    // Baseline: tests t100..t107 fail (will flip fail->pass); tests t200..t207 pass (will flip pass->fail).
    let base_dev: Vec<Value> = (0..ACTIVE_TESTS)
        .map(|i| {
            let st = if (100..108).contains(&i) {
                "fail"
            } else {
                "pass"
            };
            json!({"test":format!("test:t{i}"),"status":st,"env":"dev","repo":"svc"})
        })
        .collect();
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"0000099","results":base_dev}),
    )
    .await?;
    store::flush_reports(&pool, &ws).await?;

    // When (1)+(2)+(3): 10000 results (9800 bound + 200 unbound, 16 flipped both ways) + concurrent save_object + 500 follow-up results.
    let mut batch1: Vec<Value> = (0..ACTIVE_TESTS)
        .map(|i| {
            let st = if (200..208).contains(&i) {
                "fail"
            } else {
                "pass"
            };
            json!({"test":format!("test:t{i}"),"status":st,"env":"dev","repo":"svc"})
        })
        .collect();
    batch1.extend(
        (0..200).map(
            |i| json!({"test":format!("unbound_{i}"),"status":"pass","env":"dev","repo":"svc"}),
        ),
    );
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"0000100","results":batch1}),
    )
    .await?;
    // Fire a concurrent save_object while background pour chunks the 10k report.
    let save_t0 = Instant::now();
    store::execute_remote_input(
        &pool,
        &ws,
        "owner",
        "concurrent-save-1",
        &json!({"op":"save_object","kind":"requirement","id":"r249","revision":1,"parent":null,"data":{"title":"R249 updated","owner":"owner","body":"B"},"reason":"Concurrent write"}),
    )
    .await?;
    let save_ms = save_t0.elapsed().as_millis();
    eprintln!("BENCH concurrent save_object during 10k flush: {save_ms} ms");
    ensure!(
        save_ms < 1000,
        "concurrent save waited {save_ms} ms (>= 1 s)"
    );

    // Follow-up 500-result chunk on the same commit.
    let batch2: Vec<Value> = (0..500)
        .map(|i| json!({"test":format!("test:s{i}"),"status":"pass","env":"dev","repo":"app"}))
        .collect();
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"0000100","results":batch2}),
    )
    .await?;
    store::flush_reports(&pool, &ws).await?;

    // Verify both-way tone flips, untouched prod dim, manual check, and computed field.
    let tone = async |addr: &str| -> Result<String> {
        Ok(conn
            .query_one(
                "SELECT COALESCE(rollup->'signal'->>'tone',signal->>'tone') FROM joppa.objects WHERE workspace=$1 AND address=$2",
                &[&ws, &addr],
            )
            .await?
            .get(0))
    };
    ensure!(
        tone("ac:a100").await? == "green",
        "fail->pass AC must turn green"
    );
    ensure!(
        tone("ac:a200").await? == "red",
        "pass->fail AC must turn red"
    );
    ensure!(
        tone("ac:manual0").await? == "green",
        "manual AC must stay green"
    );
    let health_r20: String = conn
        .query_one(
            "SELECT computed->>'health' FROM joppa.objects WHERE workspace=$1 AND address='requirement:r20'",
            &[&ws],
        )
        .await?
        .get(0);
    ensure!(
        health_r20 == "red",
        "computed health on r20 must be red, got {health_r20}"
    );
    let dt0: Value = serde_json::from_str(
        conn.query_one(
            "SELECT dim_tones::text FROM joppa.objects WHERE workspace=$1 AND address='test:t0'",
            &[&ws],
        )
        .await?
        .get(0),
    )?;
    ensure!(
        dt0[r#"{"env":"dev"}"#] == "green" && dt0[r#"{"env":"prod"}"#] == "red",
        "{dt0}"
    );

    // Full clean-slate rebuild must match incremental projection 100% field by field.
    let inc = read_proj(&pool, &ws).await?;
    conn.execute(
        "UPDATE joppa.board_cache SET first_view=first_view-'status_projection' WHERE workspace=$1",
        &[&ws],
    )
    .await?;
    store::catch_up_statuses(&pool, false).await?;
    ensure!(
        read_proj(&pool, &ws).await? == inc,
        "10k CI delta projection diverged from full rebuild"
    );
    // Purge the 13.7k-object workspace so later suites in a shared test DB stay clean.
    conn.execute("SELECT joppa.purge_workspace($1)", &[&ws])
        .await?;
    Ok(())
}
