use super::*;
use anyhow::anyhow;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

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

    let k = format!("k {ws}");
    let v = |s: &str, t: &str| scoped_at(&ws, s.into(), kept(k.clone(), load(t)));
    assert_eq!(v("1:10:1", "v1").await.unwrap(), vec!["v1"]);
    assert_eq!(v("1:10:1", "v1-dup").await.unwrap(), vec!["v1"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    assert_eq!(v("2:11:2", "v2").await.unwrap(), vec!["v2"]);
    assert_eq!(v("1:10:1", "v1-again").await.unwrap(), vec!["v1"]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    assert_eq!(v("3:12:3", "v3").await.unwrap(), vec!["v3"]);
    assert_eq!(
        v("1:10:1", "v1-reloaded").await.unwrap(),
        vec!["v1-reloaded"]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn singleflight_shares_one_leader_across_concurrent_snapshot_reads() {
    let ws = format!("memo-sf-{}", uuid::Uuid::new_v4());
    let key = format!("bind {ws}");
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let leader = tokio::spawn({
        let (ws, key, calls) = (ws.clone(), key.clone(), calls.clone());
        let (started, release) = (started.clone(), release.clone());
        async move {
            scoped_at(&ws, "5:1:1".into(), async {
                kept(key, async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    release.notified().await;
                    Ok(vec!["shared".to_owned()])
                })
                .await
            })
            .await
        }
    });
    started.notified().await;

    let mut waiters = Vec::new();
    for _ in 0..3 {
        let (ws, key, calls) = (ws.clone(), key.clone(), calls.clone());
        waiters.push(tokio::spawn(async move {
            scoped_at(&ws, "5:1:1".into(), async {
                kept(key, async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(vec!["follower".to_owned()])
                })
                .await
            })
            .await
        }));
    }
    tokio::task::yield_now().await;
    release.notify_one();

    assert_eq!(leader.await.unwrap().unwrap(), vec!["shared"]);
    for waiter in waiters {
        assert_eq!(waiter.await.unwrap().unwrap(), vec!["shared"]);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn singleflight_recovers_after_leader_error_and_drop() {
    let ws = format!("memo-err-{}", uuid::Uuid::new_v4());
    let key = format!("err {ws}");
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let fail_leader = tokio::spawn({
        let (ws, key) = (ws.clone(), key.clone());
        let (started, release) = (started.clone(), release.clone());
        async move {
            scoped_at(&ws, "6:1:1".into(), async {
                kept::<Vec<String>, _>(key, async {
                    started.notify_one();
                    release.notified().await;
                    Err(anyhow!("transient read error"))
                })
                .await
            })
            .await
        }
    });
    started.notified().await;

    let waiter = tokio::spawn({
        let (ws, key) = (ws.clone(), key.clone());
        async move {
            scoped_at(&ws, "6:1:1".into(), async {
                kept(key, async { Ok(vec!["recovered".to_owned()]) }).await
            })
            .await
        }
    });
    tokio::task::yield_now().await;
    release.notify_one();
    assert!(fail_leader.await.unwrap().is_err());
    assert_eq!(waiter.await.unwrap().unwrap(), vec!["recovered"]);

    // Aborting a leader clears the in-flight slot so a waiting task recovers.
    let drop_key = format!("drop {ws}");
    let drop_started = Arc::new(Notify::new());
    let dropped_leader = tokio::spawn({
        let (ws, key, drop_started) = (ws.clone(), drop_key.clone(), drop_started.clone());
        async move {
            scoped_at(&ws, "6:1:1".into(), async {
                kept::<Vec<String>, _>(key, async {
                    drop_started.notify_one();
                    std::future::pending::<Result<Vec<String>>>().await
                })
                .await
            })
            .await
        }
    });
    drop_started.notified().await;

    let after_drop = tokio::spawn({
        let (ws, key) = (ws.clone(), drop_key.clone());
        async move {
            scoped_at(&ws, "6:1:1".into(), async {
                kept(key, async { Ok(vec!["after-drop".to_owned()]) }).await
            })
            .await
        }
    });
    tokio::task::yield_now().await;
    dropped_leader.abort();
    assert_eq!(after_drop.await.unwrap().unwrap(), vec!["after-drop"]);
}

#[tokio::test]
async fn nested_kept_and_cached_within_avoid_deadlock_and_reuse_supersets() {
    let ws = format!("memo-sub-{}", uuid::Uuid::new_v4());
    let out = scoped_at(&ws, "7:1:1".into(), async {
        kept(format!("outer {ws}"), async {
            let inner = kept(format!("inner {ws}"), async { Ok(vec!["ok".to_owned()]) }).await?;
            let same = kept(format!("outer {ws}"), async { Ok(vec!["re".to_owned()]) }).await?;
            Ok([inner, same].concat())
        })
        .await
    })
    .await
    .unwrap();
    assert_eq!(out, vec!["ok", "re"]);

    let (full_calls, narrow_calls) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let key = format!("range {ws}");
    let full = || async {
        full_calls.fetch_add(1, Ordering::SeqCst);
        Ok(set(&["a", "b", "d"]))
    };
    let narrow = |hits: &'static [&'static str]| async {
        narrow_calls.fetch_add(1, Ordering::SeqCst);
        Ok(set(hits))
    };
    let counts = || {
        (
            full_calls.load(Ordering::SeqCst),
            narrow_calls.load(Ordering::SeqCst),
        )
    };

    scoped_at(&ws, "7:1:1".into(), async {
        let s1 = set(&["a", "b", "c"]);
        let r1 = cached_within(key.clone(), Some(&s1), 3, full(), narrow(&["a", "b"])).await;
        assert_eq!((r1.unwrap(), counts()), (set(&["a", "b"]), (0, 1)));

        let s2 = set(&["a", "c"]);
        let r2 = cached_within(key.clone(), Some(&s2), 3, full(), narrow(&["x"])).await;
        assert_eq!((r2.unwrap(), counts()), (set(&["a"]), (0, 1)));

        let big = set(&["a", "b", "c", "d"]);
        let r3 = cached_within(key.clone(), Some(&big), 2, full(), narrow(&["x"])).await;
        assert_eq!((r3.unwrap(), counts()), (set(&["a", "b", "d"]), (1, 1)));

        let empty = BTreeSet::new();
        let r4 = cached_within(key.clone(), Some(&empty), 3, full(), narrow(&["x"])).await;
        assert_eq!((r4.unwrap(), counts()), (BTreeSet::new(), (1, 1)));
    })
    .await;

    // A fresh scope on the same snapshot reuses the cached global set via peek without SQL.
    scoped_at(&ws, "7:1:1".into(), async {
        let s5 = set(&["b", "d"]);
        let r5 = cached_within(key.clone(), Some(&s5), 3, full(), narrow(&["x"])).await;
        assert_eq!((r5.unwrap(), counts()), (set(&["b", "d"]), (1, 1)));
    })
    .await;
}
