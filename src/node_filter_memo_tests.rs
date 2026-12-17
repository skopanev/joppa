use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn snapshot_cache_reuses_same_snapshot_and_evicts_on_advance() {
    let ws = format!("memo-test-{}", uuid::Uuid::new_v4());
    let calls = AtomicUsize::new(0);
    let load = |tag: &str| {
        let count = &calls;
        let tag = tag.to_owned();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(vec![tag])
        }
    };

    let first = scoped_at(&ws, "1:10:1".into(), kept(format!("k {ws}"), load("v1")))
        .await
        .unwrap();
    let second = scoped_at(
        &ws,
        "1:10:1".into(),
        kept(format!("k {ws}"), load("v1-dup")),
    )
    .await
    .unwrap();
    assert_eq!(first, vec!["v1"]);
    assert_eq!(second, vec!["v1"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // A new snapshot computes a fresh value and keeps the previous snapshot in the ring of 2.
    let next = scoped_at(&ws, "2:11:2".into(), kept(format!("k {ws}"), load("v2")))
        .await
        .unwrap();
    assert_eq!(next, vec!["v2"]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let still_old = scoped_at(
        &ws,
        "1:10:1".into(),
        kept(format!("k {ws}"), load("v1-again")),
    )
    .await
    .unwrap();
    assert_eq!(still_old, vec!["v1"]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // A third snapshot evicts the oldest snapshot (1:10:1).
    let third = scoped_at(&ws, "3:12:3".into(), kept(format!("k {ws}"), load("v3")))
        .await
        .unwrap();
    assert_eq!(third, vec!["v3"]);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let evicted = scoped_at(
        &ws,
        "1:10:1".into(),
        kept(format!("k {ws}"), load("v1-reloaded")),
    )
    .await
    .unwrap();
    assert_eq!(evicted, vec!["v1-reloaded"]);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}
