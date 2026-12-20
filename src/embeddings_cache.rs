//! Singleflight deduplication and LRU cache for query embedding requests.
//! Concurrent callers asking for the same prompt share one in-flight provider request.
//! Once the leader finishes (or drops on timeout or cancellation), the in-flight slot clears.
//! The cache keeps the KEPT most recently used prompt vectors in memory.
//! A cache hit refreshes the recency of that prompt. A failure is not kept.
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

type WaitRx = watch::Receiver<Option<Option<Vec<f32>>>>;
type WaitTx = watch::Sender<Option<Option<Vec<f32>>>>;

/// The most prompts with a kept vector.
pub const KEPT: usize = 256;

/// The kept vector of each prompt, and the prompts in the order they came.
type Done = (HashMap<String, Vec<f32>>, VecDeque<String>);

#[derive(Clone, Default)]
pub struct QueryCache {
    inflight: Arc<Mutex<HashMap<String, WaitRx>>>,
    done: Arc<Mutex<Done>>,
}

pub enum Lookup {
    Wait(WaitRx),
    Lead(Leader),
}

pub struct Leader {
    key: String,
    tx: WaitTx,
    inflight: Arc<Mutex<HashMap<String, WaitRx>>>,
    finished: bool,
}

impl QueryCache {
    /// Return the kept vector of `key` and mark `key` as most recently used.
    pub fn kept(&self, key: &str) -> Option<Vec<f32>> {
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        let (map, order) = &mut *done;
        let vec = map.get(key).cloned()?;
        touch(order, key);
        Some(vec)
    }

    /// Keep the vector of `key`. Evict the least recently used prompt above KEPT.
    pub fn keep(&self, key: &str, vector: &[f32]) {
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        let (map, order) = &mut *done;
        if map.insert(key.to_owned(), vector.to_vec()).is_none() {
            order.push_back(key.to_owned());
        } else {
            touch(order, key);
        }
        while order.len() > KEPT {
            order.pop_front().map(|old| map.remove(&old));
        }
    }

    /// Join an existing in-flight request for `key`, or become the leader.
    pub fn acquire(&self, key: &str) -> Lookup {
        let mut inflight = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rx) = inflight.get(key) {
            return Lookup::Wait(rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        inflight.insert(key.to_owned(), rx);
        Lookup::Lead(Leader {
            key: key.to_owned(),
            tx,
            inflight: self.inflight.clone(),
            finished: false,
        })
    }
}

/// Move `key` to the back of the LRU queue when present and not already most recent.
fn touch(order: &mut VecDeque<String>, key: &str) {
    if order.back().map(String::as_str) == Some(key) {
        return;
    }
    if let Some(pos) = order.iter().position(|k| k == key)
        && let Some(item) = order.remove(pos)
    {
        order.push_back(item);
    }
}

impl Leader {
    /// Clear the in-flight slot and deliver `result` to all concurrent waiters.
    pub fn finish(mut self, result: Option<Vec<f32>>) {
        self.finished = true;
        {
            let mut inflight = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            inflight.remove(&self.key);
        }
        let _ = self.tx.send(Some(result));
    }
}

impl Drop for Leader {
    fn drop(&mut self) {
        if !self.finished {
            if let Ok(mut inflight) = self.inflight.lock() {
                inflight.remove(&self.key);
            }
            let _ = self.tx.send(Some(None));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ac:un0z63wl
    // test:zcqij3ht
    #[test]
    fn the_cache_keeps_the_vectors_of_the_last_256_prompts() {
        let cache = QueryCache::default();
        for i in 0..=KEPT {
            cache.keep(&format!("q{i}"), &[i as f32]);
        }
        assert_eq!(cache.kept("q0"), None, "the oldest prompt left");
        assert_eq!(cache.kept("q1"), Some(vec![1.0]));
        assert_eq!(cache.kept(&format!("q{KEPT}")), Some(vec![KEPT as f32]));
        cache.keep("q1", &[9.0]);
        assert_eq!(
            cache.kept("q1"),
            Some(vec![9.0]),
            "a new vector replaces the old one"
        );
    }

    // ac:kvw67swp
    #[test]
    fn kept_hit_refreshes_lru_order() {
        let cache = QueryCache::default();
        for i in 0..KEPT {
            cache.keep(&format!("q{i}"), &[i as f32]);
        }
        assert_eq!(cache.kept("q0"), Some(vec![0.0]));
        cache.keep("fresh", &[999.0]);
        assert_eq!(cache.kept("q0"), Some(vec![0.0]), "touched key stays warm");
        assert_eq!(cache.kept("q1"), None, "untouched oldest key leaves");
    }

    // ac:dtov9c45
    #[tokio::test]
    async fn singleflight_shares_inflight_leader_and_clears_after_finish_or_drop() {
        let cache = QueryCache::default();
        let Lookup::Lead(leader) = cache.acquire("same-q") else {
            panic!("expected lead");
        };
        let Lookup::Wait(mut rx) = cache.acquire("same-q") else {
            panic!("expected wait while in flight");
        };
        leader.finish(Some(vec![0.5, 0.5]));
        let got = rx.wait_for(Option::is_some).await.unwrap().clone();
        assert_eq!(got, Some(Some(vec![0.5, 0.5])));

        // After completion, the next sequential call becomes a fresh leader.
        let Lookup::Lead(dropped_leader) = cache.acquire("same-q") else {
            panic!("expected fresh lead after finish");
        };
        let Lookup::Wait(mut rx2) = cache.acquire("same-q") else {
            panic!("expected second wait");
        };
        drop(dropped_leader);
        let cancelled = rx2.wait_for(Option::is_some).await.unwrap().clone();
        assert_eq!(cancelled, Some(None));
    }
}
