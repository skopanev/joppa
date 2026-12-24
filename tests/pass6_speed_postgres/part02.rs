//! Repeated cache hit, stalled-provider timeout, and post-embed revocation checks (ac:kvw67swp).
use super::{item_keys, pg_plan, save_domain, set_unit_vector, world};
use anyhow::{Result, ensure};
use joppa::embeddings::Embedder;
use joppa::node_filter::NodeFilter;
use joppa::store;
use joppa::store::search::Flags;
use std::sync::atomic::Ordering;
use std::time::Instant;

// ac:kvw67swp
#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn cache_hit_stalled_timeout_and_revoked_reader_enforcement() -> Result<()> {
    let pool = pg_plan::db().await?;
    let ws = pg_plan::workspace(&pool, "pass6-lru-auth").await?;
    save_domain(
        &pool,
        &ws,
        "s-word",
        "word",
        "Passkey security guide",
        "Passkey sign in instructions",
    )
    .await?;
    store::search::build_now(&pool, &ws).await?;
    set_unit_vector(&pool, &ws, "domain", "word", 0).await?;

    let filter = NodeFilter::default();
    let cur_flags = Flags::default();

    // Repeated prompt hits QueryCache with 0 provider calls and keeps identical items.
    let (cache_fake, cache_endpoint) = world::provider().await?;
    let cache_embedder = Embedder::new("test-key".into(), cache_endpoint)?;
    let r1 = store::search::find_with(
        &pool,
        "bot",
        &ws,
        "extend membership",
        &filter,
        5,
        Some(&cache_embedder),
        cur_flags,
    )
    .await?;
    let calls = cache_fake.calls.load(Ordering::SeqCst);
    ensure!(calls == 1 && r1["mode"] == "hybrid", "calls={calls} {r1}");
    let r2 = store::search::find_with(
        &pool,
        "bot",
        &ws,
        "extend membership",
        &filter,
        5,
        Some(&cache_embedder),
        cur_flags,
    )
    .await?;
    ensure!(
        cache_fake.calls.load(Ordering::SeqCst) == calls && item_keys(&r1) == item_keys(&r2),
        "repeated prompt must hit query cache with 0 extra provider calls"
    );

    // Slow provider under the 10s query timeout still returns hybrid vector matches.
    let (slow_fake, slow_endpoint) = world::provider().await?;
    let slow_embedder = Embedder::new("test-key".into(), slow_endpoint)?;
    slow_fake.delay_ms.store(1_500, Ordering::SeqCst);
    let slow_ok = store::search::find_with(
        &pool,
        "bot",
        &ws,
        "extend membership",
        &filter,
        10,
        Some(&slow_embedder),
        cur_flags,
    )
    .await?;
    ensure!(
        slow_ok["mode"] == "hybrid" && slow_ok["semantic_status"] == "ready",
        "1.5s provider reply must keep hybrid semantic results: {slow_ok}"
    );

    // Stalled provider over the 10s timeout returns word matches (+ small overhead).
    let (stall_fake, stall_endpoint) = world::provider().await?;
    let stall_embedder = Embedder::new("test-key".into(), stall_endpoint)?;
    stall_fake.delay_ms.store(12_000, Ordering::SeqCst);
    let t_stall = Instant::now();
    let stalled = store::search::find_with(
        &pool,
        "bot",
        &ws,
        "passkey",
        &filter,
        10,
        Some(&stall_embedder),
        cur_flags,
    )
    .await?;
    let stall_ms = t_stall.elapsed().as_millis();
    ensure!(
        stalled["semantic_status"] == "unavailable"
            && item_keys(&stalled).iter().any(|(_, id, _)| id == "word")
            && (9_900..11_500).contains(&stall_ms),
        "stalled search took {stall_ms}ms: {stalled}"
    );

    // Revoking reader access while embedding must reject the reply with zero leaked items.
    let (rev_fake, rev_endpoint) = world::provider().await?;
    let rev_embedder = Embedder::new("test-key".into(), rev_endpoint)?;
    rev_fake.hold_first.store(true, Ordering::SeqCst);
    let (pool2, ws2) = (pool.clone(), ws.clone());
    let task = tokio::spawn(async move {
        let f = NodeFilter::default();
        store::search::find_with(
            &pool2,
            "bot",
            &ws2,
            "revoked check query",
            &f,
            10,
            Some(&rev_embedder),
            Flags::default(),
        )
        .await
    });
    rev_fake.held.notified().await;
    store::remove_member(&pool, &ws, "owner", "bot").await?;
    rev_fake.release.notify_one();
    let res = task.await?;
    ensure!(
        res.is_err(),
        "revoked reader received search reply: {res:?}"
    );
    Ok(())
}
