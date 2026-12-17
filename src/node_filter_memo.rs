//! Part of the node filter: the memo of one read and the bounded snapshot cache shared across
//! concurrent reads at the same workspace snapshot `(position, board_xmin, state_version)`.
//! Without a snapshot key, the memo lives only in the task of one read.
use anyhow::Result;
use std::any::Any;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

const MAX_WORKSPACES: usize = 16;
const MAX_SNAPSHOTS: usize = 2;
const MAX_ENTRIES: usize = 128;

type Entry = Arc<dyn Any + Send + Sync>;

struct Scope {
    snapshot: Option<(String, String)>,
    local: HashMap<String, Entry>,
}

struct WorkspaceSnapshots {
    /// Up to MAX_SNAPSHOTS recent `(snapshot_key, entries)` pairs, newest last.
    ring: Vec<(String, HashMap<String, Entry>)>,
    used: u64,
}

#[derive(Default)]
struct SharedCache {
    workspaces: HashMap<String, WorkspaceSnapshots>,
    tick: u64,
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

static SHARED: LazyLock<Mutex<SharedCache>> = LazyLock::new(Default::default);

tokio::task_local! {
    /// The value of each key in the current read, with its optional shared snapshot key.
    static MEMO: RefCell<Scope>;
}

/// Run `work` with an empty task-local memo, or reuse the enclosing scope.
pub async fn scoped<F: Future>(work: F) -> F::Output {
    match MEMO.try_with(|_| ()) {
        Ok(()) => work.await,
        Err(_) => {
            let scope = Scope {
                snapshot: None,
                local: HashMap::new(),
            };
            MEMO.scope(RefCell::new(scope), work).await
        }
    }
}

/// Run `work` with a memo backed by the shared snapshot cache for `(workspace, snapshot)`.
pub async fn scoped_at<F: Future>(workspace: &str, snapshot: String, work: F) -> F::Output {
    let scope = Scope {
        snapshot: Some((workspace.to_owned(), snapshot)),
        local: HashMap::new(),
    };
    MEMO.scope(RefCell::new(scope), work).await
}

/// The addresses of `key` from the memo, else from `read`, which the memo then keeps.
/// Outside a scope, `read` runs each time.
pub async fn cached<F>(key: String, read: F) -> Result<BTreeSet<String>>
where
    F: Future<Output = Result<BTreeSet<String>>>,
{
    kept(key, read).await
}

/// The value of `key` from the local or snapshot memo, else from `read`, which the memo keeps.
pub async fn kept<T, F>(key: String, read: F) -> Result<T>
where
    T: Clone + Send + Sync + 'static,
    F: Future<Output = Result<T>>,
{
    let lookup = MEMO.try_with(|memo| {
        let memo = memo.borrow();
        let local = memo
            .local
            .get(&key)
            .and_then(|v| v.downcast_ref::<T>())
            .cloned();
        (local, memo.snapshot.clone())
    });
    let snapshot = match lookup {
        Ok((Some(value), _)) => return Ok(value),
        Ok((None, snap)) => snap,
        Err(_) => None,
    };
    if let Some((ref ws, ref snap)) = snapshot
        && let Some(entry) = SHARED.lock().unwrap().get(ws, snap, &key)
        && let Some(value) = entry.downcast_ref::<T>()
    {
        let value = value.clone();
        let _ = MEMO.try_with(|memo| memo.borrow_mut().local.insert(key, entry));
        return Ok(value);
    }
    let value = read.await?;
    let entry: Entry = Arc::new(value.clone());
    if let Some((ws, snap)) = snapshot {
        SHARED
            .lock()
            .unwrap()
            .insert(&ws, &snap, key.clone(), entry.clone());
    }
    let _ = MEMO.try_with(|memo| memo.borrow_mut().local.insert(key, entry));
    Ok(value)
}

#[cfg(test)]
#[path = "node_filter_memo_tests.rs"]
mod tests;
