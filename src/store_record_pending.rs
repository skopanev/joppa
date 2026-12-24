//! The records whose status projection waits. A record commits its results and its journal
//! event, joins the pending reports of the board row and replies. The board position and a
//! current status stamp move to the event, because a record changes no workspace state and no
//! search row. A detached task then projects the pending reports, chunking bulk reports
//! (`> CHUNK_TESTS` tests) across short transactions so concurrent writes do not wait on the lock.
//! An unstarted small pending report joins the next write (store_board.rs), and catch-up at serve
//! start takes every pending report of a stop.
use super::*;
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

/// Maximum active tests projected in one background `flush_once` transaction.
pub(super) const CHUNK_TESTS: usize = 1_500;

/// Maximum background `flush_once` turns per `pour` invocation.
const MAX_TURNS: usize = 128;

/// The workspaces with a detached projection in this process.
static POURING: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
/// Workspaces whose detached `pour` is paused by a `PourHold` guard (tests only).
static PAUSED: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();

/// Add `report` to the pending reports at the record event `position`, one after `base`.
/// Large reports (`result_count > CHUNK_TESTS`) mark `pending_after` immediately when the queue
/// was empty so a concurrent write does not absorb the full bulk report under its own lock.
pub(super) async fn hold(
    client: &impl GenericClient,
    workspace: &str,
    report: i64,
    result_count: usize,
    (base, position): (u64, u64),
) -> Result<()> {
    let chunked = result_count > CHUNK_TESTS;
    let sql = "UPDATE joppa.board_cache SET position=$3, first_view=jsonb_set(first_view,'{pending_reports}',COALESCE(first_view->'pending_reports','[]'::jsonb)||to_jsonb($2::bigint)) || CASE WHEN $6 AND NOT (first_view ? 'pending_after') THEN jsonb_build_object('pending_after',''::text) ELSE '{}'::jsonb END || CASE WHEN (first_view->'status_projection'->>'version')::int=$5 AND (first_view->'status_projection'->>'position')::bigint=$4 THEN jsonb_build_object('status_projection',jsonb_set(first_view->'status_projection','{position}',to_jsonb($3::bigint))) ELSE '{}'::jsonb END WHERE workspace=$1";
    let version = super::objects::STATUS_PROJECTION_VERSION;
    let (base, position) = (base as i64, position as i64);
    client
        .execute(
            sql,
            &[&workspace, &report, &position, &base, &version, &chunked],
        )
        .await?;
    Ok(())
}

/// Remove and return all pending reports of `workspace`, clearing any chunk cursor.
pub(super) async fn take(client: &impl GenericClient, workspace: &str) -> Result<Vec<i64>> {
    let sql = "UPDATE joppa.board_cache b SET first_view=b.first_view-'pending_reports'-'pending_after' FROM (SELECT first_view->'pending_reports' AS p FROM joppa.board_cache WHERE workspace=$1) o WHERE b.workspace=$1 AND o.p IS NOT NULL RETURNING o.p::text";
    let Some(row) = client.query_opt(sql, &[&workspace]).await? else {
        return Ok(vec![]);
    };
    Ok(serde_json::from_str(row.get::<_, &str>(0))?)
}

/// Remove and return pending reports only when no chunked bulk flush (`pending_after`) owns them.
pub(super) async fn take_if_unstarted(
    client: &impl GenericClient,
    workspace: &str,
) -> Result<Vec<i64>> {
    let sql = "UPDATE joppa.board_cache b SET first_view=b.first_view-'pending_reports' FROM (SELECT first_view->'pending_reports' AS p FROM joppa.board_cache WHERE workspace=$1 AND NOT (first_view ? 'pending_after')) o WHERE b.workspace=$1 AND o.p IS NOT NULL RETURNING o.p::text";
    let Some(row) = client.query_opt(sql, &[&workspace]).await? else {
        return Ok(vec![]);
    };
    Ok(serde_json::from_str(row.get::<_, &str>(0))?)
}

/// Start one detached projection of the pending reports of `workspace`.
pub(super) fn pour(pool: &Pool, workspace: &str) {
    if PAUSED
        .get()
        .is_some_and(|p| p.lock().is_ok_and(|s| s.contains(workspace)))
    {
        return;
    }
    let pouring = POURING.get_or_init(Default::default);
    if !pouring
        .lock()
        .is_ok_and(|mut s| s.insert(workspace.to_owned()))
    {
        return;
    }
    let (pool, workspace) = (pool.clone(), workspace.to_owned());
    tokio::spawn(async move {
        for _ in 0..MAX_TURNS {
            match flush_once(&pool, &workspace).await {
                Ok(true) => {
                    tokio::task::yield_now().await;
                    continue;
                }
                Ok(false) => break,
                Err(error) => {
                    eprintln!(
                        "joppa: record statuses wait for the next write or catch-up: {error:#}"
                    );
                    break;
                }
            }
        }
        if let Ok(mut set) = pouring.lock() {
            set.remove(&workspace);
        }
    });
}

/// Guard that prevents background `pour` from spawning for `workspace` while held.
pub struct PourHold {
    workspace: String,
}

impl Drop for PourHold {
    fn drop(&mut self) {
        if let Some(paused) = PAUSED.get()
            && let Ok(mut set) = paused.lock()
        {
            set.remove(&self.workspace);
        }
    }
}

/// Pause background `pour` for `workspace` until dropped so tests can step chunks cleanly.
pub fn hold_pending_pour(workspace: &str) -> PourHold {
    let paused = PAUSED.get_or_init(Default::default);
    if let Ok(mut set) = paused.lock() {
        set.insert(workspace.to_owned());
    }
    PourHold {
        workspace: workspace.to_owned(),
    }
}

/// Project all pending reports of `workspace` now, waiting for the write lock between chunks.
pub async fn flush_reports(pool: &Pool, workspace: &str) -> Result<()> {
    while flush_once(pool, workspace).await? {}
    Ok(())
}

/// Project exactly one chunk of the head pending report of `workspace`. False when none waited.
pub async fn flush_report_step(pool: &Pool, workspace: &str) -> Result<bool> {
    flush_once(pool, workspace).await
}

/// Project one chunk of the head pending report of `workspace`. False when no report waited.
async fn flush_once(pool: &Pool, workspace: &str) -> Result<bool> {
    let name = workspace;
    // Queue with other writers of the workspace so state_cache::rekey finishes before the next
    // writer takes the cache and waiting writers enter FIFO between chunks.
    let _turn = super::writer::turn(name).await;
    let mut conn = pool.get().await?;
    let tx = conn.transaction().await?;
    let workspace = resolve_workspace(&*tx, workspace).await?;
    super::writer::resolved(name, &workspace);
    let lock = "SELECT pg_advisory_xact_lock(hashtextextended($1,91827102))";
    tx.execute(lock, &[&workspace]).await?;
    let read_sql = "SELECT (first_view->'pending_reports')::text, first_view->>'pending_after' FROM joppa.board_cache WHERE workspace=$1 AND first_view ? 'pending_reports'";
    let Some(row) = tx.query_opt(read_sql, &[&workspace]).await? else {
        return Ok(false);
    };
    let reports: Vec<i64> = serde_json::from_str(row.get::<_, &str>(0))?;
    let after: Option<String> = row.get(1);
    if reports.is_empty() {
        take(&*tx, &workspace).await?;
        tx.commit().await?;
        return Ok(false);
    }
    let before = state_cache::key(&*tx, &workspace).await?;
    let (state, position) = state_cache::read(&*tx, &workspace).await?;
    let at = (position, position);
    let outcome = super::objects::update_status_projection_chunk(
        &*tx,
        &workspace,
        &state,
        at,
        reports[0],
        after.as_deref(),
        CHUNK_TESTS,
    )
    .await?;
    match outcome {
        super::objects::ChunkStatus::More(next_after) => {
            tx.execute(
                "UPDATE joppa.board_cache SET first_view=jsonb_set(first_view,'{pending_after}',to_jsonb($2::text)) WHERE workspace=$1",
                &[&workspace, &next_after],
            )
            .await?;
        }
        super::objects::ChunkStatus::Done => {
            if reports.len() <= 1 {
                tx.execute(
                    "UPDATE joppa.board_cache SET first_view=first_view-'pending_reports'-'pending_after' WHERE workspace=$1",
                    &[&workspace],
                )
                .await?;
            } else {
                let rest = serde_json::to_string(&reports[1..])?;
                tx.execute(
                    "UPDATE joppa.board_cache SET first_view=jsonb_set(jsonb_set(first_view,'{pending_reports}',$2::text::jsonb),'{pending_after}','\"\"'::jsonb) WHERE workspace=$1",
                    &[&workspace, &rest],
                )
                .await?;
            }
        }
        super::objects::ChunkStatus::Rebuild => {
            take(&*tx, &workspace).await?;
            super::objects::rebuild_status_projection(&*tx, &workspace, &state, position).await?;
        }
    }
    let key_after = state_cache::key(&*tx, &workspace).await?;
    tx.commit().await?;
    state_cache::rekey(&workspace, before, key_after);
    Ok(true)
}
