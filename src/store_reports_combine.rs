//! Part of `reports`: pure-report parent AC recombination from stored sibling `test_status`.
//! Queries `test_results` only for `active` tests, recombines parent criteria from newly
//! computed active tests plus stored sibling statuses when commit order is unambiguous, and
//! falls back to full `test_results` reads for any missing or ambiguous parent.
use super::*;
use crate::ac_tests::Report;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Status computation for a pure report with `test_nodes_migrated`: reads `test_results` only
/// for `active`, combines `parents` from `active` + stored sibling statuses, and falls back for
/// any parent whose stored sibling status is missing or has ambiguous commit order.
#[allow(clippy::too_many_arguments)]
pub(in crate::store) async fn pure_report_statuses(
    client: &impl GenericClient,
    workspace: &str,
    state: &crate::model::Workspace,
    active: &BTreeSet<String>,
    parents: &BTreeSet<String>,
    incoming: &[i64],
    dim_keys: &[String],
    wanted: Option<&[super::super::reports_dims::DimTag]>,
) -> Result<(BTreeMap<String, Value>, Loaded, BTreeSet<String>)> {
    let parent_refs: BTreeSet<&str> = parents.iter().map(String::as_str).collect();
    let children_by_parent = crate::test_nodes::nodes_below(state, Some(&parent_refs));
    let siblings: Vec<String> = children_by_parent
        .values()
        .flatten()
        .map(|(addr, _)| addr)
        .filter(|addr| !active.contains(*addr))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let stored_siblings = if siblings.is_empty() {
        BTreeMap::new()
    } else {
        super::super::objects::stored_statuses(client, workspace, &siblings).await?
    };

    let active_targets: Vec<String> = active.iter().cloned().collect();
    let (mut statuses, orders, (reports, mut results)) = super::state_statuses_incoming(
        client,
        workspace,
        state,
        &active_targets,
        dim_keys,
        wanted,
        incoming,
    )
    .await?;
    let mut covered: BTreeSet<String> = active.clone();

    let types = crate::objects::schema(state).types;
    let ranges = commit_ranges(&reports);
    let mut fallback: Vec<String> = vec![];
    for parent in parents {
        let Some(p_obj) = state.objects.get(parent) else {
            continue;
        };
        let rule = types
            .get(&p_obj.kind)
            .map(crate::objects::status_rule)
            .unwrap_or("none");
        if matches!(rule, "own" | "tests") {
            fallback.push(parent.clone());
            continue;
        }
        let Some(children) = children_by_parent.get(parent).filter(|c| !c.is_empty()) else {
            fallback.push(parent.clone());
            continue;
        };
        match combine_parent(
            parent,
            p_obj,
            children,
            &statuses,
            &orders,
            &stored_siblings,
            &ranges,
        ) {
            Some(status) => {
                statuses.insert(parent.clone(), status);
            }
            None => fallback.push(parent.clone()),
        }
    }

    if !fallback.is_empty() {
        let (fb_statuses, (_, fb_results)) =
            super::state_statuses_wanted(client, workspace, state, &fallback, dim_keys, wanted)
                .await?;
        statuses.extend(fb_statuses);
        results.extend(fb_results);
        covered.extend(fallback);
    }
    Ok((statuses, (reports, results), covered))
}

/// Min and max `commit_order` of each non-empty commit across all workspace reports.
fn commit_ranges(reports: &[Report]) -> HashMap<&str, (i64, i64)> {
    let mut out: HashMap<&str, (i64, i64)> = HashMap::new();
    for r in reports {
        if r.commit.is_empty() {
            continue;
        }
        out.entry(r.commit.as_str())
            .and_modify(|(lo, hi)| {
                *lo = (*lo).min(r.order);
                *hi = (*hi).max(r.order);
            })
            .or_insert((r.order, r.order));
    }
    out
}

/// Try to combine `parent`'s `test_status` from newly computed active children and stored
/// sibling children. Returns `None` when any sibling status is missing/stale or commit order
/// intervals overlap across two distinct commits.
fn combine_parent(
    parent: &str,
    p_obj: &crate::objects::Object,
    children: &[(String, String)],
    active_statuses: &BTreeMap<String, Value>,
    active_orders: &BTreeMap<String, Option<i64>>,
    stored_siblings: &BTreeMap<String, Value>,
    ranges: &HashMap<&str, (i64, i64)>,
) -> Option<Value> {
    let mut tests_arr: Vec<Value> = Vec::with_capacity(children.len());
    let mut any_red = false;
    let mut all_green = true;
    let mut first_reason: Option<Value> = None;
    let mut intervals: Vec<(i64, i64, &str)> = Vec::new();

    for (addr, title) in children {
        let (status_val, exact_order) = match active_statuses.get(addr) {
            Some(s) => (s, Some(active_orders.get(addr).copied().flatten())),
            None => (stored_siblings.get(addr)?, None),
        };
        if status_val.get("manual") == Some(&json!(true)) {
            return None;
        }
        let st = status_val.get("status")?.as_str()?;
        let item = status_val.get("tests")?.as_array()?;
        if item.len() != 1 || item[0].get("address").and_then(Value::as_str) != Some(title.as_str())
        {
            return None;
        }
        match st {
            "red" => {
                any_red = true;
                all_green = false;
            }
            "green" => {}
            _ => {
                all_green = false;
                if first_reason.is_none() {
                    first_reason = status_val.get("reason").filter(|v| !v.is_null()).cloned();
                }
            }
        }
        let ran = item[0].get("status").and_then(Value::as_str) != Some("not_run");
        if ran {
            let sha = status_val.get("commit").and_then(Value::as_str)?;
            match exact_order {
                Some(Some(ord)) => intervals.push((ord, ord, sha)),
                Some(None) => return None,
                None => {
                    if sha.is_empty() {
                        return None;
                    }
                    let &(lo, hi) = ranges.get(sha)?;
                    intervals.push((lo, hi, sha));
                }
            }
        }
        tests_arr.push(item[0].clone());
    }

    let commit: Option<&str> = if intervals.is_empty() {
        None
    } else {
        let &(best_lo, best_hi, best_sha) = intervals.iter().min_by_key(|(lo, _, _)| *lo)?;
        let _ = best_lo;
        // Exact iff every other distinct commit has strictly larger min order than best_hi.
        if intervals
            .iter()
            .any(|&(lo, _, sha)| sha != best_sha && lo <= best_hi)
        {
            return None;
        }
        Some(best_sha)
    };

    let (status, reason) = if any_red {
        ("red", Value::Null)
    } else if all_green {
        ("green", Value::Null)
    } else {
        ("blue", first_reason.unwrap_or(Value::Null))
    };
    let cur = p_obj.current();
    Some(json!({
        "address": parent,
        "status": status,
        "reason": reason,
        "tests_draft": false,
        "commit": commit,
        "tests": tests_arr,
        "tests_revision": cur.revision,
        "tests_saved_by": cur.actor,
    }))
}
