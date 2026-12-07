//! requirement:hybrid-search over a real server: a search read never waits for the search
//! lock. While a transaction holds the lock, joppa_search by words and by similar_to answers
//! at once from the rows that exist, and the rows of a new node come after the release.
#[path = "common/similar_world.rs"]
mod similar_world;
use anyhow::{Result, ensure};
use serde_json::json;
use similar_world::{SERIAL, hits, setup};
use std::time::{Duration, Instant};

/// The lock of the search builders of one workspace (src/search_pending.rs).
const LOCK: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1,91827103))";

// ac:6zvnk4k2
// test:keaixiu7
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn a_search_answers_in_300_ms_while_a_builder_holds_the_lock_and_new_rows_follow()
-> Result<()> {
    let _serial = SERIAL.lock().await;
    let s = setup().await?;
    let mut holder = s.pool.get().await?;
    let lock = holder.transaction().await?;
    lock.execute(LOCK, &[&s.ws]).await?;
    // A write after the lock leaves the rows of the new renewal node waiting.
    s.save("fresh", "Renewal reminder 7 days before").await?;
    let calls = [
        json!({"query":"renewal"}),
        json!({"similar_to":"domain:plans"}),
        json!({"similar_to":"domain:fresh","min_score":1}),
    ];
    let mut replies = vec![];
    for args in calls {
        let start = Instant::now();
        let reply = s.similar(args.clone()).await?;
        let took = start.elapsed();
        ensure!(
            took < Duration::from_millis(300),
            "{args} took {took:?}: {reply}"
        );
        replies.push(reply);
    }
    let fresh = |reply: &serde_json::Value| hits(reply).iter().any(|(a, _)| a == "domain:fresh");
    // The rows that exist answer: the new node has no row yet, but its similar_to reads it.
    ensure!(!fresh(&replies[0]) && !fresh(&replies[1]), "{replies:?}");
    let want = vec![
        ("domain:extend".to_owned(), 1.0),
        ("domain:plans".to_owned(), 1.0),
    ];
    ensure!(hits(&replies[2]) == want, "{}", replies[2]);
    lock.commit().await?;
    // After the release the rows of the new node pour in without another write.
    let start = Instant::now();
    loop {
        let reply = s
            .similar(json!({"similar_to":"domain:plans","min_score":1}))
            .await?;
        if fresh(&reply) {
            break;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(15),
            "no row for fresh: {reply}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}
