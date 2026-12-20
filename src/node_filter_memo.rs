//! Part of the node filter: the memo of one read and the bounded snapshot cache shared across
//! concurrent reads at the same workspace snapshot `(position, board_xmin, state_version)`.
//! Without a snapshot key, the memo lives only in the task of one read.
use anyhow::Result;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

#[path = "node_filter_memo_shared.rs"]
mod shared;
use shared::{Entry, Lookup};

const MAX_SUBSETS: usize = 4;

type SubsetEntry = (BTreeSet<String>, BTreeSet<String>);

struct Scope {
    snapshot: Option<(String, String)>,
    local: HashMap<String, Entry>,
    subsets: HashMap<String, Vec<SubsetEntry>>,
    active: HashSet<String>,
}

impl Scope {
    fn new(snapshot: Option<(String, String)>) -> Self {
        Self {
            snapshot,
            local: HashMap::new(),
            subsets: HashMap::new(),
            active: HashSet::new(),
        }
    }
}

struct ActiveGuard(String);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let _ = MEMO.try_with(|memo| memo.borrow_mut().active.remove(&self.0));
    }
}

tokio::task_local! {
    /// The value of each key in the current read, with its optional shared snapshot key.
    static MEMO: RefCell<Scope>;
}

/// Run `work` with an empty task-local memo, or reuse the enclosing scope.
pub async fn scoped<F: Future>(work: F) -> F::Output {
    match MEMO.try_with(|_| ()) {
        Ok(()) => work.await,
        Err(_) => MEMO.scope(RefCell::new(Scope::new(None)), work).await,
    }
}

/// Run `work` with a memo backed by the shared snapshot cache for `(workspace, snapshot)`.
pub async fn scoped_at<F: Future>(workspace: &str, snapshot: String, work: F) -> F::Output {
    let scope = Scope::new(Some((workspace.to_owned(), snapshot)));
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

/// Return a cached value for `key` from the local or shared memo without running SQL.
pub fn peek<T: Clone + Send + Sync + 'static>(key: &str) -> Option<T> {
    let lookup = MEMO.try_with(|memo| {
        let memo = memo.borrow();
        let local = memo
            .local
            .get(key)
            .and_then(|v| v.downcast_ref::<T>())
            .cloned();
        (local, memo.snapshot.clone())
    });
    let (local, snapshot) = lookup.ok()?;
    if local.is_some() {
        return local;
    }
    let (ws, snap) = snapshot?;
    let entry = shared::get(&ws, &snap, key)?;
    let value = entry.downcast_ref::<T>()?.clone();
    let _ = MEMO.try_with(|memo| memo.borrow_mut().local.insert(key.to_owned(), entry));
    Some(value)
}

/// Read matching addresses for `key`, optionally narrowed to `within` when its size is at most
/// `limit`. Reuses any cached workspace result or superset local read before running SQL.
pub async fn cached_within<F1, F2>(
    key: String,
    within: Option<&BTreeSet<String>>,
    limit: usize,
    full: F1,
    narrow: F2,
) -> Result<BTreeSet<String>>
where
    F1: Future<Output = Result<BTreeSet<String>>>,
    F2: Future<Output = Result<BTreeSet<String>>>,
{
    let Some(scope) = within else {
        return cached(key, full).await;
    };
    if scope.is_empty() {
        return Ok(BTreeSet::new());
    }
    if let Some(all) = peek::<BTreeSet<String>>(&key) {
        return Ok(intersect(&all, scope));
    }
    if scope.len() > limit {
        let all = cached(key, full).await?;
        return Ok(intersect(&all, scope));
    }
    if let Some(hit) = subset_hit(&key, scope) {
        return Ok(hit);
    }
    let out = narrow.await?;
    save_subset(key, scope, &out);
    Ok(out)
}

/// The value of `key` from the local or snapshot memo, else from `read`, which the memo keeps.
/// Concurrent callers on the same snapshot share one in-flight read per key.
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
        (local, memo.snapshot.clone(), memo.active.contains(&key))
    });
    let (snapshot, reentrant) = match lookup {
        Ok((Some(value), _, _)) => return Ok(value),
        Ok((None, snap, active)) => (snap, active),
        Err(_) => (None, false),
    };
    let leader = match (&snapshot, reentrant) {
        (Some((ws, snap)), false) => match shared::acquire(ws, snap, &key) {
            Lookup::Hit(entry) => {
                if let Some(value) = downcast_store(&key, entry) {
                    return Ok(value);
                }
                None
            }
            Lookup::Wait(mut rx) => {
                if let Ok(done) = rx.wait_for(Option::is_some).await
                    && let Some(Some(entry)) = done.as_ref()
                    && let Some(value) = downcast_store(&key, entry.clone())
                {
                    return Ok(value);
                }
                None
            }
            Lookup::Lead(leader) => Some(leader),
        },
        _ => None,
    };
    let _active = enter_active(&key);
    let value = read.await?;
    let entry: Entry = Arc::new(value.clone());
    match (leader, snapshot) {
        (Some(leader), _) => leader.finish(entry.clone()),
        (None, Some((ws, snap))) => shared::insert(&ws, &snap, key.clone(), entry.clone()),
        (None, None) => {}
    }
    let _ = MEMO.try_with(|memo| memo.borrow_mut().local.insert(key, entry));
    Ok(value)
}

fn downcast_store<T: Clone + Send + Sync + 'static>(key: &str, entry: Entry) -> Option<T> {
    let value = entry.downcast_ref::<T>()?.clone();
    let _ = MEMO.try_with(|memo| memo.borrow_mut().local.insert(key.to_owned(), entry));
    Some(value)
}

fn enter_active(key: &str) -> Option<ActiveGuard> {
    let inserted = MEMO
        .try_with(|memo| memo.borrow_mut().active.insert(key.to_owned()))
        .ok()
        .unwrap_or(false);
    inserted.then(|| ActiveGuard(key.to_owned()))
}

fn intersect(all: &BTreeSet<String>, scope: &BTreeSet<String>) -> BTreeSet<String> {
    scope
        .iter()
        .filter(|address| all.contains(*address))
        .cloned()
        .collect()
}

fn subset_hit(key: &str, scope: &BTreeSet<String>) -> Option<BTreeSet<String>> {
    MEMO.try_with(|memo| {
        let memo = memo.borrow();
        let entries = memo.subsets.get(key)?;
        let (_, result) = entries.iter().find(|(cached, _)| scope.is_subset(cached))?;
        Some(intersect(result, scope))
    })
    .ok()
    .flatten()
}

fn save_subset(key: String, scope: &BTreeSet<String>, out: &BTreeSet<String>) {
    let _ = MEMO.try_with(|memo| {
        let mut memo = memo.borrow_mut();
        let entries = memo.subsets.entry(key).or_default();
        entries.retain(|(prev, _)| !prev.is_subset(scope));
        if entries.len() < MAX_SUBSETS {
            entries.push((scope.clone(), out.clone()));
        }
    });
}

#[cfg(test)]
#[path = "node_filter_memo_tests.rs"]
mod tests;
