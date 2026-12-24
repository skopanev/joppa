//! Parent-grouped chunk selection and pure-report status loading for `objects_projection_delta`.
//! Keeps every test node of the same parent AC in one chunk so parent recombination is atomic
//! while capping each transaction to `limit` active tests.
use super::super::tone_items::rule_of;
use super::diff::{StoredSnap, read_report_snaps, read_snaps};
use super::walk::{is_test, parent};
use super::{Types, Workspace};
use crate::store::*;
use std::collections::{BTreeMap, BTreeSet};

/// Collect parent nodes of active test nodes (or all active nodes on legacy workspaces).
pub(super) fn collect_parents(
    state: &Workspace,
    previous: &Workspace,
    types: &Types,
    active: &BTreeSet<String>,
    legacy: bool,
) -> BTreeSet<String> {
    let mut parents = BTreeSet::new();
    for address in active {
        if legacy || is_test(state, previous, types, address) {
            for w in [state, previous] {
                if let Some(p) = parent(w, address)
                    && state.objects.contains_key(&p)
                    && !active.contains(&p)
                {
                    parents.insert(p);
                }
            }
        }
    }
    parents
}

/// Outcome of one chunked status projection step.
pub(in crate::store) enum ChunkStatus {
    Done,
    More(String),
    Rebuild,
}

/// Active-node selection result before computing statuses.
pub(super) struct Selected {
    pub active: BTreeSet<String>,
    pub pre_snaps: Option<BTreeMap<String, StoredSnap>>,
    pub next_after: Option<String>,
}

/// Load report-affected active nodes (plus optional stored snaps and chunk cursor).
#[allow(clippy::too_many_arguments)]
pub(super) async fn load_active(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    types: &Types,
    reports: &[i64],
    mut active: BTreeSet<String>,
    pure_migrated: bool,
    slice: Option<(Option<&str>, usize)>,
    need_dims: bool,
) -> Result<Selected> {
    if pure_migrated {
        let (found, snaps, next_after) = if let Some((after, limit)) = slice {
            select(
                client, workspace, state, types, reports[0], after, limit, need_dims,
            )
            .await?
        } else {
            let (found, snaps) = read_report_snaps(client, workspace, reports, need_dims).await?;
            (found, snaps, None)
        };
        active.extend(found);
        return Ok(Selected {
            active,
            pre_snaps: Some(snaps),
            next_after,
        });
    }
    if !reports.is_empty() {
        let sql = "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND o.address IN (SELECT address FROM joppa.test_results WHERE report_id=ANY($2))";
        for row in client.query(sql, &[&workspace, &reports]).await? {
            active.insert(row.get(0));
        }
    }
    Ok(Selected {
        active,
        pre_snaps: None,
        next_after: None,
    })
}

/// Computed statuses plus pure-report diff inputs.
pub(super) struct StatusLoad {
    pub statuses: BTreeMap<String, Value>,
    pub loaded: super::super::super::reports::Loaded,
    pub covered: BTreeSet<String>,
    pub own_nodes: Vec<String>,
    pub extra_active: BTreeSet<String>,
    pub snaps: Option<BTreeMap<String, StoredSnap>>,
}

/// Compute `test_status` for `targets`, using pure-report recombination when `pre_snaps` is set.
#[allow(clippy::too_many_arguments)]
pub(super) async fn load_statuses(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    types: &Types,
    active: &BTreeSet<String>,
    parents: &BTreeSet<String>,
    tested: &BTreeSet<String>,
    targets: &[String],
    reports: &[i64],
    dim_keys: &[String],
    wanted: Option<&[super::super::super::reports_dims::DimTag]>,
    pre_snaps: Option<BTreeMap<String, StoredSnap>>,
) -> Result<StatusLoad> {
    let Some(mut snaps) = pre_snaps else {
        let (statuses, loaded) = super::super::super::reports::state_statuses_wanted(
            client, workspace, state, targets, dim_keys, wanted,
        )
        .await?;
        return Ok(StatusLoad {
            statuses,
            loaded,
            covered: tested.clone(),
            own_nodes: vec![],
            extra_active: BTreeSet::new(),
            snaps: None,
        });
    };
    let (mut own_nodes, mut extra_active, mut extra_snaps) = (vec![], BTreeSet::new(), vec![]);
    for a in tested {
        let rule = state
            .objects
            .get(a)
            .map_or("none", |o| rule_of(types, &o.kind));
        if matches!(rule, "own" | "tests") {
            if !snaps.contains_key(a) {
                extra_snaps.push(a.clone());
            }
            own_nodes.push(a.clone());
        } else if active.contains(a) {
            extra_active.insert(a.clone());
        }
    }
    if !extra_snaps.is_empty() {
        snaps.extend(read_snaps(client, workspace, &extra_snaps, !dim_keys.is_empty()).await?);
    }
    let (statuses, loaded, covered) = super::super::super::reports::pure_report_statuses(
        client, workspace, state, active, parents, reports, dim_keys, wanted,
    )
    .await?;
    Ok(StatusLoad {
        statuses,
        loaded,
        covered,
        own_nodes,
        extra_active,
        snaps: Some(snaps),
    })
}

/// Select the next chunk of active objects of `report` strictly after `after` (grouped by parent
/// AC) and read their stored tone/dimension snapshots in one primary-key query.
#[allow(clippy::too_many_arguments)]
async fn select(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    types: &Types,
    report: i64,
    after: Option<&str>,
    limit: usize,
    need_dims: bool,
) -> Result<(
    BTreeSet<String>,
    BTreeMap<String, StoredSnap>,
    Option<String>,
)> {
    let sql = "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND o.address IN (SELECT address FROM joppa.test_results WHERE report_id=$2)";
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in client.query(sql, &[&workspace, &report]).await? {
        let addr: String = row.get(0);
        let group = if is_test(state, state, types, &addr) {
            parent(state, &addr).unwrap_or_else(|| addr.clone())
        } else {
            addr.clone()
        };
        if let Some(cursor) = after
            && !cursor.is_empty()
            && group.as_str() <= cursor
        {
            continue;
        }
        groups.entry(group).or_default().push(addr);
    }
    let mut chosen = BTreeSet::new();
    let mut last_group: Option<String> = None;
    let mut iter = groups.into_iter().peekable();
    for (group, addrs) in iter.by_ref() {
        chosen.extend(addrs);
        last_group = Some(group);
        if chosen.len() >= limit {
            break;
        }
    }
    let next_after = if iter.peek().is_some() {
        last_group
    } else {
        None
    };
    let list: Vec<String> = chosen.iter().cloned().collect();
    let snaps = read_snaps(client, workspace, &list, need_dims).await?;
    Ok((chosen, snaps, next_after))
}
