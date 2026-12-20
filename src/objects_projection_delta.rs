//! The status projection of one write. Only the changed nodes and the nodes whose status
//! reads them get new values: each parent up to the top, and each node of the `links` rule
//! that a changed node links to. A node reads its children and its linking objects from
//! their stored values. The values equal a full rebuild (objects_projection.rs), which the
//! daily catch-up also runs; a write that changes the schema or that meets a cycle of
//! recomputed nodes runs the full rebuild.
use super::projection::{STATUS_PROJECTION_VERSION, stamp, stamp_revisions, store_rows};
use super::tone_items::{PRIORITY, highest, label, rule_of};
use super::*;
use std::collections::{BTreeMap, BTreeSet};
#[path = "objects_projection_rows.rs"]
mod rows_io;
#[path = "objects_projection_walk.rs"]
mod walk;
use walk::{link_targets, parent};

type Types = BTreeMap<String, objects::TreeType>;

/// A cycle among the recomputed nodes: only the full rebuild gives its order.
struct Cycle;

/// Recompute the nodes that `dirty` reaches. Returns false when the full rebuild must run.
pub(in crate::store) async fn update(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    previous: &Workspace,
    (before, position): (u64, u64),
    reports: &[i64],
    dirty: BTreeSet<String>,
) -> Result<bool> {
    // Only a projection of this code version at the position before the write is a base.
    let stamped = client.query_one("SELECT (first_view->'status_projection'->>'version')::int,(first_view->'status_projection'->>'position')::bigint FROM joppa.board_cache WHERE workspace=$1", &[&workspace]).await?;
    if stamped.get::<_, Option<i32>>(0) != Some(STATUS_PROJECTION_VERSION)
        || stamped.get::<_, Option<i64>>(1) != Some(before as i64)
    {
        return Ok(false);
    }
    crate::probe::count(&crate::probe::DELTA);
    let mut active = walk::status_dirty(state, previous, &dirty);
    if reports.is_empty() && active.is_empty() {
        stamp_revisions(client, workspace, (state, previous), &dirty, &active).await?;
        stamp(client, workspace, position).await?;
        super::computed::update(client, workspace, state, previous, &dirty, &BTreeSet::new())
            .await?;
        return Ok(true);
    }
    let types = crate::objects::schema(state).types;
    // A record of results changes the test nodes whose addresses it stores.
    for report in reports {
        for row in client.query("SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND o.address IN (SELECT address FROM joppa.test_results WHERE report_id=$2)", &[&workspace, report]).await? {
            active.insert(row.get(0));
        }
    }
    // Only a test node (or a pre-migration node) changes the test_status of its parent.
    let legacy = !state.test_nodes_migrated || !previous.test_nodes_migrated;
    let mut tested = active.clone();
    for address in &active {
        if legacy || walk::is_test(state, previous, &types, address) {
            for w in [state, previous] {
                tested.extend(parent(w, address));
            }
        }
    }
    tested.retain(|a| state.objects.contains_key(a));
    let targets: Vec<String> = tested.iter().cloned().collect();
    let dims = crate::filter_dimensions::dimensions(state);
    let dim_keys: Vec<String> = dims.iter().map(|d| d.field.clone()).collect();
    let pure_report = dirty.is_empty() && !reports.is_empty();
    let touched = if pure_report && !dims.is_empty() {
        let (_, rdims) = super::reports_cache::reports(client, workspace).await?;
        let combos = crate::filter_dimensions::combinations(&dims);
        super::reports_dims::touched_combos(&rdims, reports, &dim_keys, &combos)
    } else {
        None
    };
    let wanted = touched.as_ref().map(|(tags, _)| tags.as_slice());
    let started = std::time::Instant::now();
    let (statuses, loaded) = super::reports::state_statuses_wanted(
        client, workspace, state, &targets, &dim_keys, wanted,
    )
    .await?;
    let loaded = (!dims.is_empty()).then_some(loaded);
    let rows: Vec<Value> = targets
        .iter()
        .map(|a| json!({"address":a,"value":statuses.get(a)}))
        .collect();
    store_rows(client, workspace, "test_status", &rows).await?;
    stamp_revisions(client, workspace, (state, previous), &dirty, &tested).await?;
    let reports_ms = started.elapsed().as_millis();
    let covered = tested.clone();
    let mut nodes = tested;
    // Each parent and each links target above a recomputed node.
    let mut queue: Vec<String> = nodes.iter().cloned().collect();
    while let Some(address) = queue.pop() {
        for w in [state, previous] {
            let mut above: Vec<String> = parent(w, &address).into_iter().collect();
            // A links target reads the tone of each linking node. Any target counts the
            // presence of a link in its label, which only a changed node changes.
            above.extend(link_targets(w, &address).into_iter().filter(|t| {
                active.contains(&address)
                    || w.objects
                        .get(t)
                        .is_some_and(|o| rule_of(&types, &o.kind) == "links")
            }));
            for next in above {
                if state.objects.contains_key(&next) && nodes.insert(next.clone()) {
                    queue.push(next);
                }
            }
        }
    }
    let t_rows = std::time::Instant::now();
    let rows = Rows::read(client, workspace, &nodes).await?;
    let rows_ms = t_rows.elapsed().as_millis();
    let t_rollup = std::time::Instant::now();
    let Ok(patches) = rows.patches(&types, &nodes) else {
        return Ok(false);
    };
    store_rows(client, workspace, "rollup", &patches).await?;
    stamp(client, workspace, position).await?;
    let rollup_ms = t_rollup.elapsed().as_millis();
    let t_computed = std::time::Instant::now();
    super::computed::update(client, workspace, state, previous, &dirty, &nodes).await?;
    let computed_ms = t_computed.elapsed().as_millis();
    let t_dims = std::time::Instant::now();
    let loaded = loaded.map(|l| (&covered, l));
    let dim_rows = rows.into_dims(&nodes);
    let dim_dirty = if pure_report { &dirty } else { &active };
    let t_keys = touched.as_ref().map(|(_, keys)| keys);
    let dim_args = (dim_dirty, &nodes, dim_rows);
    super::dimensions::update(
        client,
        workspace,
        (state, previous),
        dim_args.0,
        dim_args.1,
        dim_args.2,
        loaded,
        t_keys,
    )
    .await?;
    let dims_ms = t_dims.elapsed().as_millis();
    let total_ms = started.elapsed().as_millis();
    if total_ms >= 200 {
        eprintln!(
            "joppa: span delta workspace={workspace} dirty={} nodes={} reports_ms={reports_ms} rows_ms={rows_ms} rollup_ms={rollup_ms} computed_ms={computed_ms} dims_ms={dims_ms} total_ms={total_ms}",
            active.len(),
            nodes.len(),
        );
    }
    Ok(true)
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
