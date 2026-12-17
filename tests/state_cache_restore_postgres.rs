//! Verifies that refused writes restore the in-memory workspace state cache without reloading
//! rows, and that snapshot-keyed node filter reads stay coherent across writes and tiers.
#[path = "common/pg_plan.rs"]
mod pg_plan;
use anyhow::Result;
use joppa::{node_filter::NodeFilter, probe, store};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

#[tokio::test]
async fn refused_write_restores_state_cache_and_reads_stay_coherent() -> Result<()> {
    if std::env::var("JOPPA_TEST_DATABASE_URL").is_err() {
        return Ok(());
    }
    let pool = pg_plan::db().await?;
    let ws = pg_plan::workspace(&pool, "restore-cache").await?;
    let write = async |req: &str, cmd: Value| {
        store::execute_remote_input(&pool, &ws, "owner", req, &cmd).await
    };
    write(
        "d1",
        json!({"op":"save_object","kind":"domain","id":"d1","revision":0,"parent":null,"data":{"title":"Domain 1","owner":"owner","body":"Full body text"},"reason":"Seed"}),
    )
    .await?;
    write(
        "c1",
        json!({"op":"save_object","kind":"capability","id":"c1","revision":0,"parent":"domain:d1","data":{"title":"Cap 1","owner":"owner","body":"Cap body"},"reason":"Seed"}),
    )
    .await?;

    // Warm snapshot cache with tiered and plain list reads before a refused write.
    let filter = NodeFilter::parse(&json!({
        "tiers": [
            {"not_data": {"title": "Cap 1"}},
            {}
        ]
    }))?;
    let scope = store::ObjectScope {
        filter,
        limit: 50,
        ..Default::default()
    };
    let before_list = store::read_objects(&pool, &ws, "owner", &scope).await?;
    let again_list = store::read_objects(&pool, &ws, "owner", &scope).await?;
    assert_eq!(before_list["items"], again_list["items"]);
    assert_eq!(before_list["items"][0]["address"], "domain:d1");

    // A refused write hydrates the compact object then fails stale-revision check.
    let loads_before = probe::STATE_LOADS.load(Ordering::Relaxed);
    let reuses_before = probe::STATE_REUSES.load(Ordering::Relaxed);
    let err = write(
        "bad-rev",
        json!({"op":"save_object","kind":"domain","id":"d1","revision":99,"data":{"title":"Bad"},"reason":"Stale"}),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("revision"), "unexpected: {err:#}");

    // The next legitimate write must reuse the restored cache with zero DB row reload.
    // In debug builds, `same_as_rows` also proves bit-for-bit equality with DB rows.
    write(
        "d2",
        json!({"op":"save_object","kind":"domain","id":"d2","revision":0,"parent":null,"data":{"title":"Domain 2","owner":"owner","body":"Second body"},"reason":"Add"}),
    )
    .await?;
    assert_eq!(
        probe::STATE_LOADS.load(Ordering::Relaxed),
        loads_before,
        "refused write must not force a state_cache DB reload"
    );
    assert!(
        probe::STATE_REUSES.load(Ordering::Relaxed) >= reuses_before + 2,
        "both the refused write and the follow-up write must hit state_cache"
    );

    // After the committed write, snapshot cache advances and shows the new object.
    let after_list = store::read_objects(&pool, &ws, "owner", &scope).await?;
    let addrs: Vec<&str> = after_list["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["address"].as_str())
        .collect();
    assert!(addrs.contains(&"domain:d2"), "got {addrs:?}");

    // Compact list also sees the new object immediately.
    let compact =
        store::compact_list(&pool, &ws, "owner", &NodeFilter::default(), 50, None, false).await?;
    let caddrs: Vec<&str> = compact["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["address"].as_str())
        .collect();
    assert!(caddrs.contains(&"domain:d2"), "got {caddrs:?}");
    Ok(())
}
