use super::{db, exec, read_proj, save};
use anyhow::{Context, Result, ensure};
use joppa::store;
use serde_json::{Value, json};

async fn seed_dim_workspace(pool: &deadpool_postgres::Pool, ws: &str) -> Result<()> {
    exec(pool, ws, json!({"op":"workspace","title":"DimPrune"})).await?;
    store::enroll_service(pool, ws, "owner", "bot", "agent").await?;
    let tree = store::tree_schema(pool, ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["domain"] =
        json!({"title":"Domains","role":"group","status":"children","root":true,"parents":[]});
    types["requirement"]["parents"] = json!(["domain"]);
    types["requirement"]["root"] = json!(false);
    types["ac"]["references"] = json!({});
    types["task"] = json!({"title":"Tasks","role":"task","status":"none","parents":["ac"]});
    let tr = json!({
        "statuses":{"pass":"pass","fail":"fail","skip":"skip","todo":"todo"},
        "green_if_all":["pass"],"red_if_any":["fail"],"same_commit":"fail_wins",
        "reset_on_change":true,"max_tests":200,"max_results":1000,"failure_field":"note",
        "fields":[
            {"name":"note","title":"Note","type":"text","max_length":1024},
            {"name":"env","title":"Env","type":"enum","values":["dev","prod","staging"]}
        ]
    });
    let rev = &tree["schema"]["revision"];
    let op = json!({"op":"set_tree_schema","revision":rev,"reason":"Dims","types":types,"filters":["env"],"test_results":tr});
    exec(pool, ws, op).await?;
    let objs: [(&str, &str, Option<&str>, Value); 8] = [
        ("domain", "d1", None, json!({"title":"D1","owner":"owner"})),
        (
            "requirement",
            "r1",
            Some("domain:d1"),
            json!({"title":"R1","owner":"owner","body":"B"}),
        ),
        (
            "ac",
            "a1",
            Some("requirement:r1"),
            json!({"title":"A1","owner":"owner","body":"B"}),
        ),
        (
            "ac",
            "a2",
            Some("requirement:r1"),
            json!({"title":"A2","owner":"owner","body":"B"}),
        ),
        (
            "test",
            "t1",
            Some("ac:a1"),
            json!({"title":"tests/s.rs > t1","owner":"owner"}),
        ),
        (
            "test",
            "t2",
            Some("ac:a1"),
            json!({"title":"tests/s.rs > t2","owner":"owner"}),
        ),
        (
            "test",
            "t3",
            Some("ac:a2"),
            json!({"title":"tests/s.rs > t3","owner":"owner"}),
        ),
        (
            "task",
            "k1",
            Some("ac:a1"),
            json!({"title":"Task 1","owner":"owner"}),
        ),
    ];
    for (k, id, p, d) in objs {
        save(pool, ws, (k, id, 0), p, d).await?;
    }
    Ok(())
}

async fn seed_reports(pool: &deadpool_postgres::Pool, ws: &str) -> Result<()> {
    // 40 reports (> NEWEST=32): older prod failure, same-commit staging fail_wins,
    // untagged failure on t3, followed by 36 dev passes.
    let mut batch: Vec<(String, Value)> = vec![
        (
            "0000001".into(),
            json!([
                {"test":"tests/s.rs > t1","status":"fail","env":"prod","note":"prod boom"},
                {"test":"tests/s.rs > t2","status":"pass","env":"prod"},
                {"test":"tests/s.rs > t3","status":"pass","env":"prod"}
            ]),
        ),
        (
            "0000002".into(),
            json!([
                {"test":"tests/s.rs > t1","status":"pass","env":"staging"},
                {"test":"tests/s.rs > t2","status":"pass","env":"staging"}
            ]),
        ),
        (
            "0000002".into(),
            json!([{"test":"tests/s.rs > t1","status":"fail","env":"staging","note":"same commit fail"}]),
        ),
        (
            "0000003".into(),
            json!([{"test":"tests/s.rs > t3","status":"fail","note":"untagged boom"}]),
        ),
    ];
    for i in 4..=39 {
        let s2 = if i == 37 { "fail" } else { "pass" };
        batch.push((
            format!("{i:07x}"),
            json!([
                {"test":"tests/s.rs > t1","status":"pass","env":"dev"},
                {"test":"tests/s.rs > t2","status":s2,"env":"dev","note":"old dev fail"},
                {"test":"tests/s.rs > t3","status":"pass","env":"dev"}
            ]),
        ));
    }
    for (commit, results) in batch {
        let arg = json!({"workspace":ws,"commit":commit,"results":results});
        store::record_results(pool, ws, "owner", &arg).await?;
    }
    Ok(())
}

// ac:4xxb6886
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn dimension_pruning_exact_details_and_delta_dim_reuse_match_full_rebuild() -> Result<()> {
    let pool = db().await?;
    let ws = format!("dims-{}", uuid::Uuid::new_v4().simple());
    seed_dim_workspace(&pool, &ws).await?;
    seed_reports(&pool, &ws).await?;

    let conn = pool.get().await?;
    let cnt_q = "SELECT count(*) FROM joppa.test_report_dims d JOIN joppa.test_reports r ON r.id=d.report_id WHERE r.workspace=$1";
    ensure!(conn.query_one(cnt_q, &[&ws]).await?.get::<_, i64>(0) == 40);

    // Edit non-test child task:k1 so ac:a1 enters delta nodes outside covered, then record dev fail.
    save(
        &pool,
        &ws,
        ("task", "k1", 1),
        Some("ac:a1"),
        json!({"title":"Task 1 updated"}),
    )
    .await?;
    let last = json!({"workspace":&ws,"commit":"0000040","results":[{"test":"tests/s.rs > t2","status":"fail","env":"dev","note":"dev failure 41"}]});
    store::record_results(&pool, &ws, "owner", &last).await?;

    let st = store::test_status(&pool, &ws, "bot", "ac:a1").await?;
    let msg = st["tests"]
        .as_array()
        .context("tests")?
        .iter()
        .find(|t| t["address"] == "tests/s.rs > t2")
        .and_then(|t| t["message"].as_str());
    ensure!(msg == Some("dev failure 41"), "{st}");

    let dt_q = "SELECT dim_tones::text FROM joppa.objects WHERE workspace=$1 AND address=$2";
    let a1_d: Value = serde_json::from_str(conn.query_one(dt_q, &[&ws, &"ac:a1"]).await?.get(0))?;
    let a2_d: Value = serde_json::from_str(conn.query_one(dt_q, &[&ws, &"ac:a2"]).await?.get(0))?;
    ensure!(
        a1_d[r#"{"env":"dev"}"#] == "red"
            && a1_d[r#"{"env":"prod"}"#] == "red"
            && a1_d[r#"{"env":"staging"}"#] == "red",
        "{a1_d}"
    );
    ensure!(
        a2_d[r#"{"env":"dev"}"#] == "green"
            && a2_d[r#"{"env":"prod"}"#] == "red"
            && a2_d[r#"{"env":"staging"}"#] == "red",
        "{a2_d}"
    );

    // Incremental projection must equal full backfill_board rebuild (pruned path).
    let inc = read_proj(&pool, &ws).await?;
    let reset = "UPDATE joppa.board_cache SET first_view='{}'::jsonb WHERE workspace=$1";
    conn.execute(reset, &[&ws]).await?;
    store::backfill_board(&pool).await?;
    ensure!(read_proj(&pool, &ws).await? == inc, "incremental diverged");

    // Removing all summaries forces the unpruned full-history read; output must stay identical.
    let del = "DELETE FROM joppa.test_report_dims WHERE report_id IN (SELECT id FROM joppa.test_reports WHERE workspace=$1)";
    conn.execute(del, &[&ws]).await?;
    conn.execute(reset, &[&ws]).await?;
    store::backfill_board(&pool).await?;
    ensure!(read_proj(&pool, &ws).await? == inc, "unpruned diverged");
    Ok(())
}
