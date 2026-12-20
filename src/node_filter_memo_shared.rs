//! Shared snapshot cache and singleflight deduplication for node filter reads.
//! Concurrent reads on the same workspace snapshot share one leader per key.
//! A leader removes its in-flight slot on completion, error, or drop.
use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::watch;

const MAX_WORKSPACES: usize = 16;
const MAX_SNAPSHOTS: usize = 2;
const MAX_ENTRIES: usize = 512;

pub(super) type Entry = Arc<dyn Any + Send + Sync>;
type FlightKey = (String, String, String);
pub(super) type WaitRx = watch::Receiver<Option<Option<Entry>>>;
type WaitTx = watch::Sender<Option<Option<Entry>>>;

struct WorkspaceSnapshots {
    /// Recent `(snapshot_key, entries)` pairs, newest last.
    ring: Vec<(String, HashMap<String, Entry>)>,
    used: u64,
}

#[derive(Default)]
struct SharedCache {
    workspaces: HashMap<String, WorkspaceSnapshots>,
    inflight: HashMap<FlightKey, WaitRx>,
    tick: u64,
}

pub(super) enum Lookup {
    Hit(Entry),
    Wait(WaitRx),
    Lead(Leader),
}

pub(super) struct Leader {
    flight: FlightKey,
    tx: WaitTx,
    finished: bool,
}

static SHARED: LazyLock<Mutex<SharedCache>> = LazyLock::new(Default::default);

/// Read an existing shared entry without starting an in-flight read.
pub(super) fn get(workspace: &str, snapshot: &str, key: &str) -> Option<Entry> {
    let mut cache = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    cache.get(workspace, snapshot, key)
}

/// Insert an entry directly into the shared snapshot cache.
pub(super) fn insert(workspace: &str, snapshot: &str, key: String, value: Entry) {
    let mut cache = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(workspace, snapshot, key, value);
}

/// Return a cached entry, join an active leader, or become the leader for this key.
pub(super) fn acquire(workspace: &str, snapshot: &str, key: &str) -> Lookup {
    let mut cache = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = cache.get(workspace, snapshot, key) {
        return Lookup::Hit(entry);
    }
    let flight = (workspace.to_owned(), snapshot.to_owned(), key.to_owned());
    if let Some(rx) = cache.inflight.get(&flight) {
        return Lookup::Wait(rx.clone());
    }
    let (tx, rx) = watch::channel(None);
    cache.inflight.insert(flight.clone(), rx);
    Lookup::Lead(Leader {
        flight,
        tx,
        finished: false,
    })
}

impl Leader {
    /// Store the computed entry, clear the in-flight slot, and notify all waiters.
    pub(super) fn finish(mut self, entry: Entry) {
        self.finished = true;
        {
            let mut cache = SHARED.lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(
                &self.flight.0,
                &self.flight.1,
                self.flight.2.clone(),
                entry.clone(),
            );
            cache.inflight.remove(&self.flight);
        }
        let _ = self.tx.send(Some(Some(entry)));
    }
}

impl Drop for Leader {
    fn drop(&mut self) {
        if !self.finished {
            let mut cache = SHARED.lock().unwrap_or_else(|e| e.into_inner());
            cache.inflight.remove(&self.flight);
            drop(cache);
            let _ = self.tx.send(Some(None));
        }
    }
}

impl SharedCache {
    fn get(&mut self, workspace: &str, snapshot: &str, key: &str) -> Option<Entry> {
        self.tick += 1;
        let ws = self.workspaces.get_mut(workspace)?;
        ws.used = self.tick;
        let (_, entries) = ws.ring.iter().rev().find(|(s, _)| s == snapshot)?;
        entries.get(key).cloned()
    }

    fn insert(&mut self, workspace: &str, snapshot: &str, key: String, value: Entry) {
        self.tick += 1;
        let tick = self.tick;
        let ws = self
            .workspaces
            .entry(workspace.to_owned())
            .or_insert_with(|| WorkspaceSnapshots {
                ring: Vec::with_capacity(MAX_SNAPSHOTS),
                used: tick,
            });
        ws.used = tick;
        if let Some((_, entries)) = ws.ring.iter_mut().rev().find(|(s, _)| s == snapshot) {
            if entries.len() < MAX_ENTRIES {
                entries.insert(key, value);
            }
            return;
        }
        if ws.ring.len() >= MAX_SNAPSHOTS {
            ws.ring.remove(0);
        }
        let mut entries = HashMap::new();
        entries.insert(key, value);
        ws.ring.push((snapshot.to_owned(), entries));
        while self.workspaces.len() > MAX_WORKSPACES {
            let oldest = self
                .workspaces
                .iter()
                .filter(|(w, _)| w.as_str() != workspace)
                .min_by_key(|(_, ws)| ws.used)
                .map(|(w, _)| w.clone());
            let Some(oldest) = oldest else { break };
            self.workspaces.remove(&oldest);
        }
    }
}
