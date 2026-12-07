//! The workspace of a search read (requirement:hybrid-search). The read checks the access
//! and answers from the search rows that exist. It never waits for the search lock and builds
//! no row. When objects wait for rows, or the rows lag the journal, the read starts one
//! detached build and wakes the indexer. The build takes the search lock only when it is free,
//! so the builders never meet and a reader never waits.
use super::*;
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

/// The workspaces with a detached build in this process, so a burst of reads starts one.
static POURING: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();

/// The workspace of a search read, after the access check of `actor`.
pub(super) async fn readable(pool: &Pool, workspace: &str, actor: Option<&str>) -> Result<String> {
    let client = pool.get().await?;
    let workspace = resolve_workspace(&**client, workspace).await?;
    if let Some(actor) = actor {
        access::check(&**client, &workspace, actor, false).await?;
    }
    let row = client
        .query_one(super::search::STATUS, &[&workspace])
        .await?;
    let (pending, behind) = super::search::lag(row);
    drop(client);
    if pending || behind {
        pour(pool, &workspace);
        super::search_indexer::wake();
    }
    Ok(workspace)
}

/// Start one detached build of the waiting rows of `workspace`. After a build the task reads
/// the state again: a write that came during the build gets the next build at once.
fn pour(pool: &Pool, workspace: &str) {
    let pouring = POURING.get_or_init(Default::default);
    let start = |set: &Mutex<BTreeSet<String>>| {
        set.lock().is_ok_and(|mut s| s.insert(workspace.to_owned()))
    };
    if !start(pouring) {
        return;
    }
    let (pool, workspace) = (pool.clone(), workspace.to_owned());
    tokio::spawn(async move {
        // The mark of the workspace stays while this task builds again, at most 10 times.
        for _ in 0..10 {
            let again = match build(&pool, &workspace).await {
                // Another builder holds the lock and builds the same rows.
                Ok(false) => false,
                Ok(true) => lagging(&pool, &workspace).await.unwrap_or(false),
                Err(error) => {
                    eprintln!("joppa: search rows wait for the next pass: {error:#}");
                    false
                }
            };
            if !again {
                break;
            }
        }
        if let Ok(mut set) = pouring.lock() {
            set.remove(&workspace);
        }
    });
}

/// True when objects wait for search rows or the rows lag the journal.
async fn lagging(pool: &Pool, workspace: &str) -> Result<bool> {
    let row = pool
        .get()
        .await?
        .query_one(super::search::STATUS, &[&workspace])
        .await?;
    let (pending, behind) = super::search::lag(row);
    Ok(pending || behind)
}

/// Build the waiting rows of `workspace` when no other builder holds the search lock. False
/// when another builder holds it.
async fn build(pool: &Pool, workspace: &str) -> Result<bool> {
    let mut conn = pool.get().await?;
    let tx = conn.transaction().await?;
    let free: bool = tx
        .query_one(super::search_pending::TRY_LOCK, &[&workspace])
        .await?
        .get(0);
    if free {
        super::search::build_locked(&tx, workspace).await?;
    }
    tx.commit().await?;
    Ok(free)
}

/// Build the waiting search rows of `workspace` now, and wait for the search lock. Only the
/// tests call it: a search read never builds a row.
pub async fn build_now(pool: &Pool, workspace: &str) -> Result<()> {
    super::super::search::current(pool, workspace, None)
        .await
        .map(drop)
}
