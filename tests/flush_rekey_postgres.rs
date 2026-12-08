//! The status projection of a bulk record changes only the board row, so the next write starts
//! from the state in memory and reads no current rows (`ac:mqasml80`). The test reads
//! process-wide probe counters, so it is the only test of this binary.
#[path = "common/pg_plan.rs"]
mod pg_plan;
use anyhow::{Result, ensure};
use joppa::{probe, store};
use serde_json::json;

// ac:mqasml80
// test:fa4or3y0
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn a_write_after_a_bulk_record_and_its_projection_reads_no_rows() -> Result<()> {
    let pool = pg_plan::db().await?;
    let ws = format!("rekey-{}", uuid::Uuid::new_v4().simple());
    let op = json!({"op":"workspace","title":"Rekey"});
    store::execute_input(&pool, &ws, "owner", "workspace", &op).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;
    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let schema = json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Configure","types":{
        "requirement":{"title":"Requirements","role":"requirement","status":"children","root":true,"parents":[]},
        "ac":{"title":"Criteria","role":"ac","status":"children","parents":["requirement"]},
        "test":{"title":"Tests","role":"test","status":"own","parents":["ac"]}},
        "test_results":tree["schema"]["test_results"]});
    store::execute_remote_input(&pool, &ws, "owner", "schema", &schema).await?;
    let node = |kind: &str, id: &str, revision: u32, parent: Option<&str>, body: &str| {
        json!({"op":"save_object","kind":kind,"id":id,"revision":revision,"parent":parent,
            "data":{"title":id,"owner":"owner","body":body},"reason":"Fixture"})
    };
    let setup = [
        node("requirement", "r", 0, None, "Rule"),
        node("ac", "a1", 0, Some("requirement:r"), "Criterion"),
        node("test", "t1", 0, Some("ac:a1"), "Check"),
    ];
    for (i, command) in setup.iter().enumerate() {
        store::execute_remote_input(&pool, &ws, "owner", &format!("setup-{i}"), command).await?;
    }
    let record = json!({"commit":"c0ffee7","results":[{"test":"test:t1","status":"pass"}]});
    let reply = store::record_results_bulk(&pool, &ws, "bot", &record).await?;
    ensure!(reply.get("error").is_none(), "{reply}");
    let (loads, reuses) = (
        probe::read(&probe::STATE_LOADS),
        probe::read(&probe::STATE_REUSES),
    );
    store::flush_reports(&pool, &ws).await?;
    let change = node("ac", "a1", 1, Some("requirement:r"), "Changed criterion");
    let reply = store::execute_remote_input(&pool, &ws, "owner", "change", &change).await?;
    ensure!(reply.get("object").is_some(), "{reply}");
    let loads = probe::read(&probe::STATE_LOADS) - loads;
    let reuses = probe::read(&probe::STATE_REUSES) - reuses;
    ensure!(
        loads == 0,
        "expected no state load after the record, got {loads}"
    );
    ensure!(
        reuses >= 1,
        "expected the write to reuse the kept state, got {reuses}"
    );
    let sql = "SELECT first_view ? 'pending_reports' FROM joppa.board_cache WHERE workspace=$1";
    let waits: bool = pool.get().await?.query_one(sql, &[&ws]).await?.get(0);
    ensure!(!waits, "a report still waits after the flush");
    Ok(())
}
