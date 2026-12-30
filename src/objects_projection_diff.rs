//! Tone and dimension-tone diff pruning plus ancestor/link walk for `objects_projection_delta`.
use super::super::tone_items::rule_of;
use super::walk::{link_targets, parent};
use super::{Types, Workspace};
use crate::filter_dimensions as dims;
use crate::store::*;
use std::collections::{BTreeMap, BTreeSet};

/// Stored rollup/tone/dimension snapshot of a status-owning node before writing new `test_status`.
pub(super) struct StoredSnap {
    pub has_rollup: bool,
    pub tone: Option<String>,
    pub manual: bool,
    pub reason: Option<String>,
    pub dim_tones: Option<Value>,
}

/// Read present objects named by `reports` together with their stored tone and `dim_tones`
/// snapshots in one query (pure-report fast path).
pub(super) async fn read_report_snaps(
    client: &impl GenericClient,
    workspace: &str,
    reports: &[i64],
    need_dims: bool,
) -> Result<(BTreeSet<String>, BTreeMap<String, StoredSnap>)> {
    let mut active = BTreeSet::new();
    let mut snaps = BTreeMap::new();
    let sql = "SELECT o.address, o.rollup IS NOT NULL, COALESCE(o.rollup->'signal'->>'tone', o.signal->>'tone'), o.test_status->>'manual', o.test_status->>'reason', CASE WHEN $3 THEN o.dim_tones::text END FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND o.address IN (SELECT address FROM joppa.test_results WHERE report_id=ANY($2))";
    for r in client
        .query(sql, &[&workspace, &reports, &need_dims])
        .await?
    {
        let addr: String = r.get(0);
        let dim_tones = r
            .get::<_, Option<String>>(5)
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        active.insert(addr.clone());
        snaps.insert(
            addr,
            StoredSnap {
                has_rollup: r.get(1),
                tone: r.get(2),
                manual: r.get::<_, Option<String>>(3).as_deref() == Some("true"),
                reason: r.get(4),
                dim_tones,
            },
        );
    }
    Ok((active, snaps))
}

/// Read stored tone and `dim_tones` snapshots for `addresses` in one primary-key query.
pub(super) async fn read_snaps(
    client: &impl GenericClient,
    workspace: &str,
    addresses: &[String],
    need_dims: bool,
) -> Result<BTreeMap<String, StoredSnap>> {
    let mut out = BTreeMap::new();
    if addresses.is_empty() {
        return Ok(out);
    }
    let sql = "SELECT address, rollup IS NOT NULL, COALESCE(rollup->'signal'->>'tone', signal->>'tone'), test_status->>'manual', test_status->>'reason', CASE WHEN $3 THEN dim_tones::text END FROM joppa.objects WHERE workspace=$1 AND address=ANY($2)";
    for r in client
        .query(sql, &[&workspace, &addresses, &need_dims])
        .await?
    {
        let dim_tones = r
            .get::<_, Option<String>>(5)
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        out.insert(
            r.get(0),
            StoredSnap {
                has_rollup: r.get(1),
                tone: r.get(2),
                manual: r.get::<_, Option<String>>(3).as_deref() == Some("true"),
                reason: r.get(4),
                dim_tones,
            },
        );
    }
    Ok(out)
}

fn tone_of_status(status: Option<&Value>) -> &'static str {
    match status.and_then(|s| s["status"].as_str()) {
        Some("green") => "green",
        Some("red") => "red",
        _ => "blue",
    }
}

/// Partition `own_nodes` into nodes whose overall tone/rollup changed and nodes whose `dim_tones`
/// changed (or missed a stored applicable combination).
#[allow(clippy::too_many_arguments)]
pub(super) fn changed_sets(
    state: &Workspace,
    own_nodes: &[String],
    extra_active: &BTreeSet<String>,
    statuses: &BTreeMap<String, Value>,
    snaps: &BTreeMap<String, StoredSnap>,
    dimensions: &[dims::Dimension],
    touched: Option<&BTreeSet<String>>,
    loaded: Option<&super::super::super::reports::Loaded>,
) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    let mut rollup_changed: BTreeSet<String> = extra_active.clone();
    let mut dim_changed: BTreeSet<String> = extra_active.clone();

    for addr in own_nodes {
        let status = statuses.get(addr);
        let new_tone = tone_of_status(status);
        let new_manual = status
            .and_then(|s| s.get("manual"))
            .and_then(Value::as_bool)
            == Some(true);
        let new_reason = status.and_then(|s| s.get("reason")).and_then(Value::as_str);
        let same_rollup = snaps.get(addr).is_some_and(|s| {
            s.has_rollup
                && s.tone.as_deref() == Some(new_tone)
                && s.manual == new_manual
                && (!new_manual || s.reason.as_deref() == new_reason)
        });
        if !same_rollup {
            rollup_changed.insert(addr.clone());
        }
    }

    if dimensions.is_empty() {
        return Ok((rollup_changed, dim_changed));
    }
    let combos = dims::combinations(dimensions);
    let effective: BTreeMap<&str, Option<BTreeMap<String, Vec<String>>>> = own_nodes
        .iter()
        .map(|a| (a.as_str(), dims::effective_of(state, dimensions, a)))
        .collect();

    // First ensure every applicable combination already has a stored tone (preserves fallback).
    for addr in own_nodes {
        let eff = effective.get(addr.as_str()).and_then(Option::as_ref);
        let stored_dt = snaps.get(addr).and_then(|s| s.dim_tones.as_ref());
        let complete = combos.iter().all(|c| {
            !dims::applies(eff, c)
                || stored_dt
                    .and_then(|t| t.get(dims::key(c)))
                    .and_then(Value::as_str)
                    .is_some()
        });
        if !complete {
            dim_changed.insert(addr.clone());
        }
    }

    // Compare each touched combination's new tone against the stored tone for remaining own_nodes.
    let mut criteria_cache = None;
    for combo in &combos {
        let key = dims::key(combo);
        if touched.is_some_and(|t| !t.contains(&key)) {
            continue;
        }
        let all_match = loaded.is_some_and(|(_, results)| {
            results
                .iter()
                .all(|(_, r)| dims::counts(r.fields.as_ref(), combo, dimensions))
        });
        let combo_statuses: Option<BTreeMap<String, Value>> = if all_match {
            None
        } else {
            let (reports, results) = match loaded {
                Some(l) => l,
                None => {
                    dim_changed.extend(own_nodes.iter().cloned());
                    break;
                }
            };
            let (criteria, rules, checks) = match &criteria_cache {
                Some(c) => c,
                None => {
                    let (criteria, rules) =
                        super::super::super::reports::criteria_and_rules(state, own_nodes)?;
                    let checks = crate::manual_checks::Checks::of(state, own_nodes);
                    criteria_cache.insert((criteria, rules, checks))
                }
            };
            let counted = results
                .iter()
                .filter(|(_, r)| dims::counts(r.fields.as_ref(), combo, dimensions));
            Some(super::super::super::reports::compute(
                criteria.clone(),
                reports,
                counted,
                rules,
                checks,
            )?)
        };
        let source = combo_statuses.as_ref().unwrap_or(statuses);
        for addr in own_nodes {
            if dim_changed.contains(addr) {
                continue;
            }
            let eff = effective.get(addr.as_str()).and_then(Option::as_ref);
            if !dims::applies(eff, combo) {
                continue;
            }
            let new_tone = tone_of_status(source.get(addr));
            let old_tone = snaps
                .get(addr)
                .and_then(|s| s.dim_tones.as_ref())
                .and_then(|t| t.get(&key))
                .and_then(Value::as_str);
            if old_tone != Some(new_tone) {
                dim_changed.insert(addr.clone());
            }
        }
    }
    Ok((rollup_changed, dim_changed))
}

/// Walk every ancestor and `links` target above `seeds` in `state` and `previous`.
pub(super) fn walk_above(
    state: &Workspace,
    previous: &Workspace,
    types: &Types,
    seeds: &BTreeSet<String>,
    active_links: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut nodes = seeds.clone();
    let mut queue: Vec<String> = nodes.iter().cloned().collect();
    while let Some(address) = queue.pop() {
        for w in [state, previous] {
            let mut above: Vec<String> = parent(w, &address).into_iter().collect();
            above.extend(link_targets(w, &address).into_iter().filter(|t| {
                active_links.contains(&address)
                    || w.objects
                        .get(t)
                        .is_some_and(|o| rule_of(types, &o.kind) == "links")
            }));
            for next in above {
                if state.objects.contains_key(&next) && nodes.insert(next.clone()) {
                    queue.push(next);
                }
            }
        }
    }
    nodes
}
