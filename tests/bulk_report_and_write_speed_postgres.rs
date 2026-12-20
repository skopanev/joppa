//! Postgres integration tests for speed pass 3:
//! - Bulk single-dimension report pruning (4-report hot pass + untouched dim_tones reuse).
//! - Narrow AC-only `state_rows::affected` + fast `validate_step` / `ReviseTrack` / leaf archive.
use anyhow::{Context, Result, ensure};
use joppa::store::{self, BatchOperation};
use serde_json::{Value, json};

#[path = "bulk_report_and_write_speed_postgres/narrow_ac.rs"]
mod narrow_ac;

pub(crate) async fn db() -> Result<deadpool_postgres::Pool> {
    static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    let pool = store::pool(&std::env::var("JOPPA_TEST_DATABASE_URL")?)?;
    let name: String = pool
        .get()
        .await?
        .query_one("SELECT current_database()", &[])
        .await?
        .get(0);
    ensure!(name.starts_with("joppa_test"), "isolated test DB required");
    MIGRATED
        .get_or_try_init(|| async { store::migrate(&pool).await })
        .await?;
    Ok(pool)
}

async fn ensure_pg_stat_statements(conn: &deadpool_postgres::Object) -> Result<()> {
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .context(
            "pg_stat_statements extension requires shared_preload_libraries=pg_stat_statements",
        )?;
    Ok(())
}

pub(crate) async fn exec(pool: &deadpool_postgres::Pool, ws: &str, cmd: Value) -> Result<Value> {
    store::execute_input(pool, ws, "owner", &uuid::Uuid::new_v4().to_string(), &cmd).await
}

pub(crate) fn op(command: Value) -> BatchOperation {
    BatchOperation {
        reference: None,
        command,
    }
}

pub(crate) async fn read_proj(pool: &deadpool_postgres::Pool, ws: &str) -> Result<Vec<Value>> {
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

// ac:q29h9q7b
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pg_stat_statements"]
async fn bulk_single_dim_report_prunes_old_reports_and_keeps_untouched_dims() -> Result<()> {
    let pool = db().await?;
    let conn = pool.get().await?;
    ensure_pg_stat_statements(&conn).await?;
    let ws = format!("bulkr-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"BulkRep"})).await?;
    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["ac"]["references"] = json!({});
    let tr = json!({
        "statuses":{"pass":"pass","fail":"fail","skip":"skip","todo":"todo"},
        "green_if_all":["pass"],"red_if_any":["fail"],"same_commit":"fail_wins",
        "reset_on_change":true,"max_tests":300,"max_results":1000,"failure_field":"note",
        "fields":[
            {"name":"note","title":"Note","type":"text","max_length":1024},
            {"name":"env","title":"Env","type":"enum","values":["dev","prod"]}
        ]
    });
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Dims","types":types,"filters":["env"],"test_results":tr}),
    )
    .await?;

    // Seed 260 test nodes (> HOT_MIN_TESTS=250) under 2 ACs.
    let mut ops = vec![
        op(
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"R1","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
        op(
            json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
        op(
            json!({"op":"save_object","kind":"ac","id":"a2","revision":0,"parent":"requirement:r1","data":{"title":"A2","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
    ];
    for i in 0..260 {
        let p = if i < 255 { "ac:a1" } else { "ac:a2" };
        ops.push(op(json!({"op":"save_object","kind":"test","id":format!("t{i}"),"revision":0,"parent":p,"data":{"title":format!("suite > t{i}"),"owner":"owner"},"reason":"Seed"})));
        if ops.len() == 95 {
            store::execute_batch(&pool, &ws, "owner", &format!("seed-{i}"), &ops).await?;
            ops.clear();
        }
    }
    if !ops.is_empty() {
        store::execute_batch(&pool, &ws, "owner", "seed-last", &ops).await?;
    }

    // Seed 1 oldest prod failure on t0 plus 45 older untagged reports on t1..t9 (> NEWEST=32).
    let prod_rec =
        json!({"commit":"0000001","results":[{"test":"suite > t0","status":"fail","env":"prod"}]});
    store::record_results(&pool, &ws, "owner", &prod_rec).await?;
    for i in 2..=46 {
        let res = json!([{"test":format!("suite > t{}", 1 + (i % 9)),"status":"pass"}]);
        store::record_results(
            &pool,
            &ws,
            "owner",
            &json!({"commit":format!("{i:07x}"),"results":res}),
        )
        .await?;
    }

    // Upload a single bulk env=dev report covering all 260 tests via deferred bulk path.
    let all_dev: Vec<Value> = (0..260)
        .map(|i| json!({"test":format!("suite > t{i}"),"status":"pass","env":"dev"}))
        .collect();
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"0000099","results":all_dev}),
    )
    .await?;
    conn.batch_execute("SELECT pg_stat_statements_reset()")
        .await?;
    store::flush_reports(&pool, &ws).await?;

    // Hot 4-report pass + untouched-dim pruning must scan test_results at most once (no Pass 2).
    let calls: i64 = conn
        .query_one(
            "SELECT COALESCE(SUM(calls),0)::bigint FROM pg_stat_statements WHERE query LIKE '%FROM joppa.test_results t JOIN joppa.test_reports r%' AND query NOT LIKE '%pg_stat_statements%'",
            &[],
        )
        .await?
        .get(0);
    ensure!(calls == 1, "expected 1 test_results scan, got {calls}");

    // Untouched prod failure on test:t0 must stay red while dev is green.
    let dt: Value = serde_json::from_str(
        conn.query_one(
            "SELECT dim_tones::text FROM joppa.objects WHERE workspace=$1 AND address='test:t0'",
            &[&ws],
        )
        .await?
        .get(0),
    )?;
    ensure!(
        dt[r#"{"env":"dev"}"#] == "green" && dt[r#"{"env":"prod"}"#] == "red",
        "{dt}"
    );

    // Full clean-slate rebuild must match incremental projection 100%.
    let inc = read_proj(&pool, &ws).await?;
    conn.execute(
        "UPDATE joppa.board_cache SET first_view='{}'::jsonb WHERE workspace=$1",
        &[&ws],
    )
    .await?;
    store::backfill_board(&pool).await?;
    ensure!(
        read_proj(&pool, &ws).await? == inc,
        "bulk report projection diverged"
    );

    // Fallback check: if an untouched dimension tone is missing in dim_tones, flush recomputes it.
    conn.execute(
        "UPDATE joppa.objects SET dim_tones='{}'::jsonb WHERE workspace=$1 AND address='test:t0'",
        &[&ws],
    )
    .await?;
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"0000100","results":[{"test":"suite > t0","status":"pass","env":"dev"}]}),
    )
    .await?;
    store::flush_reports(&pool, &ws).await?;
    let dt2: Value = serde_json::from_str(
        conn.query_one(
            "SELECT dim_tones::text FROM joppa.objects WHERE workspace=$1 AND address='test:t0'",
            &[&ws],
        )
        .await?
        .get(0),
    )?;
    ensure!(
        dt2[r#"{"env":"dev"}"#] == "green" && dt2[r#"{"env":"prod"}"#] == "red",
        "fallback lost untouched dim: {dt2}"
    );
    Ok(())
}
