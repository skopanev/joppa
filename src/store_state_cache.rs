//! The current state of each workspace after the last write of this process. A write that
//! finds the same key in the database starts from this state and reads no current rows.
//!
//! The key is the position and the row version (`xmin`) of the board row, and the state version
//! of the workspace. Each write and each projection rewrites the board row, and a trigger raises
//! the state version on each statement that changes the current rows (migration 059). So a change
//! by another process, another path or by hand gives a new key. The state goes into memory only
//! after the commit, and a write takes it out first, so
//! a failed write or a deleted workspace leaves no state. The kept state is the state that a
//! read of the rows gives: only the last revisions, and compact inbox documents. The kept states
//! hold at most CAP objects together: the state used least recently leaves first, and the last
//! kept state always stays.
use super::*;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// The position, and the row version of the board row with the state version.
pub(super) type Key = (i64, String);

/// The most objects of the kept states together, and how often steady writes trim the heap.
const CAP: usize = 100_000;
const TRIM_EVERY: u64 = 64;

/// The kept states, each with its key and the tick of its last use.
#[derive(Default)]
struct Cache {
    states: HashMap<String, (Key, Workspace, u64)>,
    tick: u64,
    keeps: u64,
}

impl Cache {
    /// The kept state of `workspace`, marked as used now.
    fn get(&mut self, workspace: &str) -> Option<(Key, Workspace)> {
        self.tick += 1;
        let (key, state, used) = self.states.get_mut(workspace)?;
        *used = self.tick;
        Some((key.clone(), state.clone()))
    }

    fn remove(&mut self, workspace: &str) -> Option<(Key, Workspace)> {
        let (key, state, _) = self.states.remove(workspace)?;
        Some((key, state))
    }

    /// Keep the state of `workspace`. The states used least recently leave while the kept
    /// objects pass CAP, and this state stays. Gives the states that left, so the caller frees
    /// them outside the lock.
    fn insert(&mut self, workspace: String, key: Key, state: Workspace) -> Vec<Workspace> {
        self.tick += 1;
        let mut left = vec![];
        let old = self
            .states
            .insert(workspace.clone(), (key, state, self.tick));
        left.extend(old.map(|(_, state, _)| state));
        let objects = |c: &Cache| {
            c.states
                .values()
                .map(|(_, s, _)| s.objects.len())
                .sum::<usize>()
        };
        while objects(self) > CAP {
            let oldest = self
                .states
                .iter()
                .filter(|(w, _)| **w != workspace)
                .min_by_key(|(_, (_, _, used))| *used)
                .map(|(w, _)| w.clone());
            let Some(oldest) = oldest else { break };
            left.extend(self.states.remove(&oldest).map(|(_, state, _)| state));
        }
        left
    }
}

static STATES: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

pub(super) async fn key(client: &impl GenericClient, workspace: &str) -> Result<Option<Key>> {
    let sql = "SELECT b.position,b.xmin::text||':'||COALESCE(v.version,0) FROM joppa.board_cache b LEFT JOIN joppa.state_versions v ON v.workspace=b.workspace WHERE b.workspace=$1";
    let row = client.query_opt(sql, &[&workspace]).await?;
    Ok(row.map(|row| (row.get(0), row.get(1))))
}

/// Move the kept state of `workspace` from the key `old` to `new` after a commit that changed
/// only the board row. A changed state version or another kept key leaves the cache as it is.
pub(super) fn rekey(workspace: &str, old: Option<Key>, new: Option<Key>) {
    let (Some(old), Some(new)) = (old, new) else {
        return;
    };
    let version = |k: &Key| k.1.rsplit(':').next().map(str::to_owned);
    if version(&old) != version(&new) || old.0 != new.0 {
        return;
    }
    if let Some((key, _, _)) = STATES.lock().unwrap().states.get_mut(workspace)
        && *key == old
    {
        *key = new;
    }
}

/// The current state of `workspace` and its position. The caller holds the advisory lock of
/// the workspace.
pub(super) async fn take(client: &impl GenericClient, workspace: &str) -> Result<(Workspace, u64)> {
    let kept = STATES.lock().unwrap().remove(workspace);
    if let Some((kept_key, state)) = kept
        && let Some(key) = key(client, workspace).await?
        && kept_key == key
    {
        crate::probe::count(&crate::probe::STATE_REUSES);
        #[cfg(debug_assertions)]
        same_as_rows(client, workspace, &state).await?;
        return Ok((state, key.0 as u64));
    }
    state_rows::current(client, workspace).await
}

/// The current state of `workspace` without taking it: a copy of the kept state when its key
/// is current, else the rows. A search builder calls it under the search lock, so the state
/// can be older than the next write, never newer than the rows.
pub(super) async fn read(client: &impl GenericClient, workspace: &str) -> Result<(Workspace, u64)> {
    let kept = STATES.lock().unwrap().get(workspace);
    if let Some((kept_key, state)) = kept
        && let Some(key) = key(client, workspace).await?
        && kept_key == key
    {
        return Ok((state, key.0 as u64));
    }
    state_rows::current(client, workspace).await
}

/// The state of a write, to keep after its transaction commits.
pub(super) struct Kept {
    workspace: String,
    key: Key,
    state: Workspace,
}

impl Kept {
    /// Keep the state. Call it only after the commit succeeded.
    pub(super) fn keep(self) {
        let (left, trim) = {
            let mut cache = STATES.lock().unwrap();
            cache.keeps += 1;
            let trim = cache.keeps.is_multiple_of(TRIM_EVERY);
            (cache.insert(self.workspace, self.key, self.state), trim)
        };
        // Give freed arena pages back on large evictions and periodically on steady writes.
        if trim || left.iter().any(|w| w.objects.len() > super::stream::PART) {
            drop(left);
            super::stream::trim_heap();
        }
    }
}

/// Read the key that the write gives, and make the state equal to a read of its rows. Call it
/// after the last change of the transaction.
pub(super) async fn settle(
    client: &impl GenericClient,
    workspace: &str,
    mut state: Workspace,
) -> Result<Option<Kept>> {
    let Some(key) = key(client, workspace).await? else {
        return Ok(None);
    };
    let types = crate::objects::schema(&state).types;
    for (address, object) in &mut state.objects {
        // A source keeps its body: the contract hash of a node reads it (parent_hash.rs).
        let compact = types.get(&object.kind).is_some_and(|t| !t.source);
        let has_body = compact
            && (object.current().data.get("body").is_some()
                || object.current().data.get("description").is_some());
        let need_unload = compact && (!state.unloaded_objects.contains(address) || has_body);
        if object.revisions.len() <= 1 && !need_unload {
            continue;
        }
        let object = std::sync::Arc::make_mut(object);
        object
            .revisions
            .drain(..object.revisions.len().saturating_sub(1));
        if need_unload {
            state.unloaded_objects.insert(address.clone());
            if let Some(data) = object.revisions[0].data.as_object_mut() {
                data.remove("body");
                data.remove("description");
            }
        }
    }
    for requirement in state.requirements.values_mut() {
        if requirement.revisions.len() > 1 {
            let requirement = std::sync::Arc::make_mut(requirement);
            requirement
                .revisions
                .drain(..requirement.revisions.len().saturating_sub(1));
        }
    }
    state
        .tree_schema
        .drain(..state.tree_schema.len().saturating_sub(1));
    // A removed field of an older schema is never stored: the round trip drops it, as a read
    // of the meta row does.
    state.tree_schema = serde_json::from_value(serde_json::to_value(&state.tree_schema)?)?;
    (state.alias, state.claim_time_ms) = (None, None);
    (state.in_place, state.replaying) = (false, false);
    let workspace = workspace.to_owned();
    Ok(Some(Kept {
        workspace,
        key,
        state,
    }))
}

/// In a debug build, each reuse proves that the kept state is the state of the rows.
#[cfg(debug_assertions)]
async fn same_as_rows(
    client: &impl GenericClient,
    workspace: &str,
    kept: &Workspace,
) -> Result<()> {
    let (rows, _) = state_rows::current(client, workspace).await?;
    // This proof is not a load of the write: the counter stays as it was.
    crate::probe::STATE_LOADS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    let (kept_json, rows_json) = (serde_json::to_value(kept)?, serde_json::to_value(&rows)?);
    ensure!(
        kept_json == rows_json && kept.unloaded_objects == rows.unloaded_objects,
        "the kept state of {workspace} differs from its rows at {}",
        first_difference(&kept_json, &rows_json, String::new())
            .unwrap_or_else(|| "unloaded_objects".into())
    );
    Ok(())
}

/// The path of the first value that differs, with both values.
#[cfg(debug_assertions)]
fn first_difference(kept: &Value, rows: &Value, path: String) -> Option<String> {
    match (kept, rows) {
        (Value::Object(k), Value::Object(r)) => k.keys().chain(r.keys()).find_map(|key| {
            let (a, b) = (k.get(key), r.get(key));
            let (a, b) = (a.unwrap_or(&Value::Null), b.unwrap_or(&Value::Null));
            first_difference(a, b, format!("{path}/{key}"))
        }),
        (Value::Array(k), Value::Array(r)) if k.len() == r.len() => {
            let mut pairs = k.iter().zip(r).enumerate();
            pairs.find_map(|(i, (a, b))| first_difference(a, b, format!("{path}/{i}")))
        }
        _ => (kept != rows).then(|| format!("{path}: kept {kept}, rows {rows}")),
    }
}
