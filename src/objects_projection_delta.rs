//! The status projection of one write. Only the changed nodes and the nodes whose status
//! reads them get new values: each parent up to the top, and each node of the `links` rule
//! that a changed node links to. A node reads its children and its linking objects from
//! their stored values. The values equal a full rebuild (objects_projection.rs), which the
//! daily catch-up also runs; a write that changes the schema or that meets a cycle of
//! recomputed nodes runs the full rebuild.
use super::projection::{STATUS_PROJECTION_VERSION, stamp, stamp_revisions, store_map, store_rows};
use super::tone_items::{PRIORITY, highest, label, rule_of};
use super::*;
use std::collections::{BTreeMap, BTreeSet};
#[path = "objects_projection_chunk.rs"]
mod chunk;
#[path = "objects_projection_diff.rs"]
mod diff;
#[path = "objects_projection_rows.rs"]
mod rows_io;
#[path = "objects_projection_walk.rs"]
mod walk;
pub(in crate::store) use chunk::ChunkStatus;

type Types = BTreeMap<String, objects::TreeType>;

/// A cycle among the recomputed nodes: only the full rebuild gives its order.
struct Cycle;

/// Recompute the nodes that `dirty` reaches. Returns false when the full rebuild must run.
pub(in crate::store) async fn update(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    previous: &Workspace,
    at: (u64, u64),
    reports: &[i64],
    dirty: BTreeSet<String>,
) -> Result<bool> {
    let status = run(client, workspace, state, previous, at, reports, dirty, None).await?;
    Ok(!matches!(status, ChunkStatus::Rebuild))
}

/// Project at most `limit` active tests (grouped by parent AC) of one pending `report` after
/// `after`. Returns `More(cursor)` when further chunks remain or `Rebuild` if base is stale.
pub(in crate::store) async fn update_chunk(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    at: (u64, u64),
    report: i64,
    after: Option<&str>,
    limit: usize,
) -> Result<ChunkStatus> {
    let slice = state.test_nodes_migrated.then_some((after, limit));
    let reports = std::slice::from_ref(&report);
    run(
        client,
        workspace,
        state,
        state,
        at,
        reports,
        BTreeSet::new(),
        slice,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    previous: &Workspace,
    (before, position): (u64, u64),
    reports: &[i64],
    dirty: BTreeSet<String>,
    slice: Option<(Option<&str>, usize)>,
) -> Result<ChunkStatus> {
    let stamped = client.query_one("SELECT (first_view->'status_projection'->>'version')::int,(first_view->'status_projection'->>'position')::bigint FROM joppa.board_cache WHERE workspace=$1", &[&workspace]).await?;
    if stamped.get::<_, Option<i32>>(0) != Some(STATUS_PROJECTION_VERSION)
        || stamped.get::<_, Option<i64>>(1) != Some(before as i64)
    {
        return Ok(ChunkStatus::Rebuild);
    }
    crate::probe::count(&crate::probe::DELTA);
    let active = walk::status_dirty(state, previous, &dirty);
    if reports.is_empty() && active.is_empty() {
        stamp_revisions(client, workspace, (state, previous), &dirty, &active).await?;
        stamp(client, workspace, position).await?;
        super::computed::update(client, workspace, state, previous, &dirty, &BTreeSet::new())
            .await?;
        return Ok(ChunkStatus::Done);
    }
    let types = crate::objects::schema(state).types;
    let dims = crate::filter_dimensions::dimensions(state);
    let dim_keys: Vec<String> = dims.iter().map(|d| d.field.clone()).collect();
    let dim_strict: Vec<bool> = dims.iter().map(|d| d.strict).collect();
    let legacy = !state.test_nodes_migrated || !previous.test_nodes_migrated;
    let pure_report = dirty.is_empty() && !reports.is_empty();
    let started = std::time::Instant::now();
    let sel = chunk::load_active(
        client,
        workspace,
        state,
        &types,
        reports,
        active,
        pure_report && !legacy,
        slice,
        !dims.is_empty(),
    )
    .await?;
    let (active, next_after) = (sel.active, sel.next_after);
    let done = || match next_after.clone() {
        Some(cursor) => ChunkStatus::More(cursor),
        None => ChunkStatus::Done,
    };
    if active.is_empty() && dirty.is_empty() {
        stamp(client, workspace, position).await?;
        return Ok(done());
    }
    let parents = chunk::collect_parents(state, previous, &types, &active, legacy);
    let mut tested = active.clone();
    tested.extend(parents.iter().cloned());
    tested.retain(|a| state.objects.contains_key(a));
    let targets: Vec<String> = tested.iter().cloned().collect();
    let touched = if pure_report && !dims.is_empty() {
        let (_, rdims) = super::reports_cache::reports(client, workspace).await?;
        let combos = crate::filter_dimensions::combinations(&dims);
        super::reports_dims::touched_combos(&rdims, reports, &dim_keys, &dim_strict, &combos)
    } else {
        None
    };
    let wanted = touched.as_ref().map(|(tags, _)| tags.as_slice());
    let t_keys = touched.as_ref().map(|(_, keys)| keys);
    let st = chunk::load_statuses(
        client,
        workspace,
        state,
        &types,
        &active,
        &parents,
        &tested,
        &targets,
        reports,
        &dim_keys,
        wanted,
        sel.pre_snaps,
    )
    .await?;
    let loaded = (!dims.is_empty()).then_some(st.loaded);
    store_map(client, workspace, "test_status", &targets, &st.statuses).await?;
    stamp_revisions(client, workspace, (state, previous), &dirty, &tested).await?;
    let reports_ms = started.elapsed().as_millis();

    let (rollup_nodes, dim_nodes) = if let Some(snaps) = st.snaps {
        let (rc, dc) = diff::changed_sets(
            state,
            &st.own_nodes,
            &st.extra_active,
            &st.statuses,
            &snaps,
            &dims,
            t_keys,
            loaded.as_ref(),
        )?;
        (
            diff::walk_above(state, previous, &types, &rc, &rc),
            diff::walk_above(state, previous, &types, &dc, &dc),
        )
    } else {
        let all = diff::walk_above(state, previous, &types, &tested, &active);
        (all.clone(), all)
    };
    let mut walk_nodes = rollup_nodes.clone();
    walk_nodes.extend(dim_nodes.iter().cloned());
    if walk_nodes.is_empty() {
        stamp(client, workspace, position).await?;
        let total_ms = started.elapsed().as_millis();
        if total_ms >= 200 {
            eprintln!(
                "joppa: span delta workspace={workspace} dirty={} nodes=0 reports_ms={reports_ms} rows_ms=0 rollup_ms=0 computed_ms=0 dims_ms=0 total_ms={total_ms}",
                active.len()
            );
        }
        return Ok(done());
    }
    let t_rows = std::time::Instant::now();
    let rows = Rows::read(client, workspace, &walk_nodes).await?;
    let rows_ms = t_rows.elapsed().as_millis();
    let t_rollup = std::time::Instant::now();
    if !rollup_nodes.is_empty() {
        let Ok(patches) = rows.patches(&types, &rollup_nodes) else {
            return Ok(ChunkStatus::Rebuild);
        };
        store_rows(client, workspace, "rollup", &patches).await?;
    }
    stamp(client, workspace, position).await?;
    let rollup_ms = t_rollup.elapsed().as_millis();
    let t_computed = std::time::Instant::now();
    if !rollup_nodes.is_empty() || !dirty.is_empty() {
        super::computed::update(client, workspace, state, previous, &dirty, &rollup_nodes).await?;
    }
    let computed_ms = t_computed.elapsed().as_millis();
    let t_dims = std::time::Instant::now();
    if !dim_nodes.is_empty() || !dirty.is_empty() {
        let loaded = loaded.map(|l| (&st.covered, l));
        let dim_rows = rows.into_dims(&dim_nodes);
        let dim_dirty = if pure_report { &dirty } else { &active };
        super::dimensions::update(
            client,
            workspace,
            (state, previous),
            dim_dirty,
            &dim_nodes,
            dim_rows,
            loaded,
            t_keys,
        )
        .await?;
    }
    let dims_ms = t_dims.elapsed().as_millis();
    let total_ms = started.elapsed().as_millis();
    if total_ms >= 200 {
        eprintln!(
            "joppa: span delta workspace={workspace} dirty={} nodes={} reports_ms={reports_ms} rows_ms={rows_ms} rollup_ms={rollup_ms} computed_ms={computed_ms} dims_ms={dims_ms} total_ms={total_ms}",
            active.len(),
            walk_nodes.len(),
        );
    }
    Ok(done())
}

/// The rows of the recomputed nodes, of their children and of their linking objects.
#[derive(Default)]
struct Rows {
    base: BTreeMap<String, Value>,
    stored: BTreeMap<String, (Value, Value)>,
    dim_tones: BTreeMap<String, Value>,
    children: BTreeMap<String, Vec<String>>,
    linked: BTreeMap<String, BTreeSet<String>>,
}
