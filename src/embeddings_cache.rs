//! Singleflight deduplication for concurrent identical query embedding requests.
//! Concurrent callers asking for the same prompt share one in-flight provider request.
//! Once the leader finishes (or drops on timeout/cancellation), the in-flight slot clears
//! so subsequent sequential queries observe live provider availability and latency.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

type WaitRx = watch::Receiver<Option<Option<Vec<f32>>>>;
type WaitTx = watch::Sender<Option<Option<Vec<f32>>>>;

#[derive(Clone, Default)]
pub struct QueryCache {
    inflight: Arc<Mutex<HashMap<String, WaitRx>>>,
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
