//! The records whose status projection waits. A record commits its results and its journal
//! event, joins the pending reports of the board row and replies. The board position and a
//! current status stamp move to the event, because a record changes no workspace state and no
//! search row. A detached task then projects the pending reports. A write that comes first
//! takes them into its own projection (store_board.rs), and the catch-up at serve start takes
//! the reports of a stop. So no record leads to a full rebuild.
use super::*;
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

/// The workspaces with a detached projection in this process.
static POURING: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();

/// Add `report` to the pending reports at the record event `position`, one after `base`.
pub(super) async fn hold(
    client: &impl GenericClient,
    workspace: &str,
    report: i64,
    (base, position): (u64, u64),
) -> Result<()> {
    let sql = "UPDATE joppa.board_cache SET position=$3, first_view=jsonb_set(first_view,'{pending_reports}',COALESCE(first_view->'pending_reports','[]'::jsonb)||to_jsonb($2::bigint)) || CASE WHEN (first_view->'status_projection'->>'version')::int=$5 AND (first_view->'status_projection'->>'position')::bigint=$4 THEN jsonb_build_object('status_projection',jsonb_set(first_view->'status_projection','{position}',to_jsonb($3::bigint))) ELSE '{}'::jsonb END WHERE workspace=$1";
    let version = super::objects::STATUS_PROJECTION_VERSION;
    let (base, position) = (base as i64, position as i64);
    client
        .execute(sql, &[&workspace, &report, &position, &base, &version])
        .await?;
    Ok(())
}

/// Remove and return the pending reports of `workspace`. The caller holds the write lock.
pub(super) async fn take(client: &impl GenericClient, workspace: &str) -> Result<Vec<i64>> {
    let sql = "UPDATE joppa.board_cache b SET first_view=b.first_view-'pending_reports' FROM (SELECT first_view->'pending_reports' AS p FROM joppa.board_cache WHERE workspace=$1) o WHERE b.workspace=$1 AND o.p IS NOT NULL RETURNING o.p::text";
    let Some(row) = client.query_opt(sql, &[&workspace]).await? else {
        return Ok(vec![]);
    };
    Ok(serde_json::from_str(row.get::<_, &str>(0))?)
}

/// Start one detached projection of the pending reports of `workspace`.
pub(super) fn pour(pool: &Pool, workspace: &str) {
    let pouring = POURING.get_or_init(Default::default);
    if !pouring
        .lock()
        .is_ok_and(|mut s| s.insert(workspace.to_owned()))
    {
        return;
    }
    let (pool, workspace) = (pool.clone(), workspace.to_owned());
    tokio::spawn(async move {
        // A record that comes during a projection joins the next turn, at most 10 turns.
        for _ in 0..10 {
            match flush_once(&pool, &workspace).await {
                Ok(true) => continue,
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

/// Project the pending reports of `workspace` now, and wait for the write lock. The tests call
/// it to read the statuses of a record at once.
pub async fn flush_reports(pool: &Pool, workspace: &str) -> Result<()> {
    while flush_once(pool, workspace).await? {}
    Ok(())
}

/// Project the pending reports of `workspace` once. False when no report waited.
async fn flush_once(pool: &Pool, workspace: &str) -> Result<bool> {
    let mut conn = pool.get().await?;
    let tx = conn.transaction().await?;
    let workspace = resolve_workspace(&*tx, workspace).await?;
    let lock = "SELECT pg_advisory_xact_lock(hashtextextended($1,91827102))";
    tx.execute(lock, &[&workspace]).await?;
    // The projection changes only the board row and the status columns, so the kept state of
    // the workspace stays current under the new key, and the next write reads no rows.
    let waits =
        "SELECT 1 FROM joppa.board_cache WHERE workspace=$1 AND first_view ? 'pending_reports'";
    if tx.query_opt(waits, &[&workspace]).await?.is_none() {
        return Ok(false);
    }
    // The state comes before take, which changes the board row and so the key.
    let before = state_cache::key(&*tx, &workspace).await?;
    let (state, position) = state_cache::read(&*tx, &workspace).await?;
    let reports = take(&*tx, &workspace).await?;
    let waited = !reports.is_empty();
    if waited {
        let at = (position, position);
        let dirty = BTreeSet::new();
        let updated = super::objects::update_status_projection(
            &*tx, &workspace, &state, &state, at, &reports, dirty,
        )
        .await?;
        if !updated {
            super::objects::rebuild_status_projection(&*tx, &workspace, &state, position).await?;
        }
    }
    let after = state_cache::key(&*tx, &workspace).await?;
    tx.commit().await?;
    state_cache::rekey(&workspace, before, after);
    Ok(waited)
}
