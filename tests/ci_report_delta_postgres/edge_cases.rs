//! Full-journal `backfill_board` parity checks for Case 4 fallback paths (missing stored sibling
//! status, ambiguous overlapping commit orders, empty `dim_tones`, `fail_wins`, manual checks,
//! computed `from: status` fields, and 0-tone-change repeat reports).
use super::{pg_plan, read_proj};
use anyhow::{Result, ensure};
use joppa::store;
use serde_json::{Value, json};

async fn assert_matches_backfill(pool: &pg_plan::Pool, ws: &str, label: &str) -> Result<()> {
    let inc = read_proj(pool, ws).await?;
    let conn = pool.get().await?;
    conn.execute("DELETE FROM joppa.objects WHERE workspace=$1", &[&ws])
        .await?;
    conn.execute(
        "UPDATE joppa.board_cache SET first_view='{}'::jsonb WHERE workspace=$1",
        &[&ws],
    )
    .await?;
    store::backfill_board(pool).await?;
    let rebuilt = read_proj(pool, ws).await?;
    ensure!(
        rebuilt == inc,
        "{label}: projection diverged from backfill_board"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn ci_delta_fallback_cases_and_backfill_board_parity() -> Result<()> {
    let pool = pg_plan::db().await?;
    let ws = pg_plan::workspace(&pool, "ci-fb").await?;
    let write = async |req: &str, cmd: Value| {
        store::execute_remote_input(&pool, &ws, "owner", req, &cmd).await
    };
    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["fields"]["health"] = json!({
        "type":"enum","values":["red","blue","green","orange"],"from":"status",
        "map":{"red":"red","blue":"blue","green":"green","orange":"orange"}
    });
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
    for (req, cmd) in [
        (
            "r1",
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"R1","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
        (
            "a1",
            json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
        (
            "a2",
            json!({"op":"save_object","kind":"ac","id":"a2","revision":0,"parent":"requirement:r1","data":{"title":"A2","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
        (
            "am",
            json!({"op":"save_object","kind":"ac","id":"am","revision":0,"parent":"requirement:r1","data":{"title":"AM","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
        (
            "att",
            json!({"op":"attach","target":"ac:am","id":"f1","name":"ok.txt","content_type":"text/plain","size":4,"hash":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","check_result":"pass"}),
        ),
        (
            "t1",
            json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a1","data":{"title":"suite > t1","owner":"owner"},"reason":"Seed"}),
        ),
        (
            "s1",
            json!({"op":"save_object","kind":"test","id":"s1","revision":0,"parent":"ac:a1","data":{"title":"other > s1","owner":"owner"},"reason":"Seed"}),
        ),
        (
            "t2",
            json!({"op":"save_object","kind":"test","id":"t2","revision":0,"parent":"ac:a2","data":{"title":"suite > t2","owner":"owner"},"reason":"Seed"}),
        ),
        (
            "s2",
            json!({"op":"save_object","kind":"test","id":"s2","revision":0,"parent":"ac:a2","data":{"title":"other > s2","owner":"owner"},"reason":"Seed"}),
        ),
    ] {
        write(req, cmd).await?;
    }

    // Seed overlapping commit orders on ac:a2: aaaaaaa (order 1 & 3) overlaps bbbbbbb (order 2).
    store::record_results_bulk(&pool, &ws, "owner", &json!({"commit":"aaaaaaa","results":[{"test":"test:s2","status":"pass","env":"dev"},{"test":"test:s1","status":"pass","env":"prod"}]})).await?;
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"bbbbbbb","results":[{"test":"test:t2","status":"pass","env":"dev"}]}),
    )
    .await?;
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"aaaaaaa","results":[{"test":"test:t1","status":"pass","env":"dev"}]}),
    )
    .await?;
    store::flush_reports(&pool, &ws).await?;

    // Case 4a: missing stored sibling test_status on test:s1 + Case 4b: ambiguous commit order on ac:a2.
    let conn = pool.get().await?;
    conn.execute(
        "UPDATE joppa.objects SET test_status=NULL WHERE workspace=$1 AND address='test:s1'",
        &[&ws],
    )
    .await?;
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"ccccccc","results":[{"test":"test:t1","status":"pass","env":"dev"},{"test":"test:t2","status":"fail","env":"dev","note":"broke"}]}),
    )
    .await?;
    store::flush_reports(&pool, &ws).await?;
    // Restore s1 status via full rebuild parity check? Note: s1 was manually nulled, so first fix s1 by testing a1's test_status itself!
    let a1_ts: Value = serde_json::from_str(
        conn.query_one(
            "SELECT test_status::text FROM joppa.objects WHERE workspace=$1 AND address='ac:a1'",
            &[&ws],
        )
        .await?
        .get(0),
    )?;
    ensure!(
        a1_ts["status"] == "green" && a1_ts["tests"].as_array().is_some_and(|a| a.len() == 2),
        "missing sibling fallback failed: {a1_ts}"
    );
    // Re-seed s1 so whole-workspace parity can compare cleanly, then verify Case 4b + fail_wins + 0-change repeat!
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"ccccccc","results":[{"test":"test:s1","status":"pass","env":"prod"}]}),
    )
    .await?;
    store::flush_reports(&pool, &ws).await?;
    assert_matches_backfill(&pool, &ws, "case4-overlap-and-missing-sibling").await?;

    // Same-commit fail_wins: ccccccc already failed test:t2; a second chunk on ccccccc with pass must keep test:t2 red!
    store::record_results_bulk(
        &pool,
        &ws,
        "owner",
        &json!({"commit":"ccccccc","results":[{"test":"test:t2","status":"pass","env":"dev"}]}),
    )
    .await?;
    store::flush_reports(&pool, &ws).await?;
    let t2_tone: String = conn.query_one("SELECT COALESCE(rollup->'signal'->>'tone',signal->>'tone') FROM joppa.objects WHERE workspace=$1 AND address='test:t2'", &[&ws]).await?.get(0);
    ensure!(
        t2_tone == "red",
        "same_commit fail_wins violated: {t2_tone}"
    );
    assert_matches_backfill(&pool, &ws, "same-commit-fail-wins").await?;

    // Empty dim_tones fallback + 0-tone-change repeat on new commit ddddddd.
    conn.execute(
        "UPDATE joppa.objects SET dim_tones='{}'::jsonb WHERE workspace=$1 AND address='test:s1'",
        &[&ws],
    )
    .await?;
    store::record_results_bulk(&pool, &ws, "owner", &json!({"commit":"ddddddd","results":[{"test":"test:s1","status":"pass","env":"dev"},{"test":"test:t1","status":"pass","env":"dev"}]})).await?;
    store::flush_reports(&pool, &ws).await?;
    assert_matches_backfill(&pool, &ws, "dim-tones-fallback-and-repeat").await?;
    Ok(())
}
