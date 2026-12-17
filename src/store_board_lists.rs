//! Incremental update of board filter values, assignees and type counts. A write updates only
//! the values touched by changed objects, so common writes avoid scanning every object.
use super::*;
use crate::filter_dimensions::Dimension;
use crate::filter_fields::MAX_VALUES;
use crate::objects::Object;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[path = "store_board_filters.rs"]
mod filters;

pub(super) type Delta<'a> = (Option<&'a Arc<Object>>, Option<&'a Arc<Object>>);

/// Update stored `(filters, assignees, counts)` from `previous` to `state` when the schema
/// revision stayed the same and a current board row exists.
pub(super) async fn update_lists(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    previous: Option<&Workspace>,
    dimensions: &[Dimension],
) -> Result<Option<(Value, Value, Value)>> {
    let Some(previous) = previous else {
        return Ok(None);
    };
    let rev = |w: &Workspace| w.tree_schema.last().map(|s| s.revision);
    if rev(state) != rev(previous) {
        return Ok(None);
    }
    let sql = "SELECT (first_view->'filters')::text,(first_view->'assignees')::text,(first_view->'counts')::text FROM joppa.board_cache WHERE workspace=$1 AND first_view->>'projection_version'=$2";
    let Some(row) = client
        .query_opt(sql, &[&workspace, &BOARD_PROJECTION_VERSION])
        .await?
    else {
        return Ok(None);
    };
    let parse = |i: usize| serde_json::from_str::<Value>(row.get::<_, Option<&str>>(i)?).ok();
    let (Some(f), Some(a), Some(c)) = (parse(0), parse(1), parse(2)) else {
        return Ok(None);
    };
    Ok(apply_delta(state, previous, dimensions, (f, a, c)))
}

pub(super) fn apply_delta(
    state: &Workspace,
    previous: &Workspace,
    dimensions: &[Dimension],
    (stored_filters, stored_assignees, stored_counts): (Value, Value, Value),
) -> Option<(Value, Value, Value)> {
    let deltas: Vec<Delta<'_>> = crate::map_pairs::pairs(&previous.objects, &state.objects)
        .filter(|p| !matches!((p.old, p.new), (Some(a), Some(b)) if Arc::ptr_eq(a, b)))
        .map(|p| (p.old, p.new))
        .collect();
    let counts = update_counts(stored_counts, &deltas)?;
    let assignees = update_assignees(state, stored_assignees, &deltas)?;
    let filters = filters::update_filters(state, stored_filters, &deltas, dimensions)?;
    Some((filters, assignees, counts))
}

fn update_counts(stored: Value, deltas: &[Delta<'_>]) -> Option<Value> {
    let mut counts: BTreeMap<String, usize> = serde_json::from_value(stored).ok()?;
    for (old, new) in deltas {
        if let Some(o) = old.filter(|o| o.current().present) {
            let entry = counts.get_mut(&o.kind)?;
            if *entry <= 1 {
                counts.remove(&o.kind);
            } else {
                *entry -= 1;
            }
        }
        if let Some(n) = new.filter(|o| o.current().present) {
            *counts.entry(n.kind.clone()).or_default() += 1;
        }
    }
    Some(json!(counts))
}

fn assignee_of(obj: Option<&Arc<Object>>) -> Option<&str> {
    let r = obj?.current();
    r.present
        .then(|| r.data["assignee"].as_str().filter(|a| !a.is_empty()))
        .flatten()
}

fn update_assignees(state: &Workspace, stored: Value, deltas: &[Delta<'_>]) -> Option<Value> {
    let mut set: BTreeSet<String> = serde_json::from_value::<Vec<String>>(stored)
        .ok()?
        .into_iter()
        .collect();
    let (mut added, mut removed) = (BTreeSet::new(), BTreeSet::new());
    for (old, new) in deltas {
        let (a, b) = (assignee_of(*old), assignee_of(*new));
        if a != b {
            removed.extend(a);
            added.extend(b);
        }
    }
    if added.is_empty() && removed.is_empty() {
        return Some(json!(set.into_iter().collect::<Vec<_>>()));
    }
    let was_capped = set.len() >= MAX_VALUES;
    set.extend(added.iter().map(|a| (*a).to_owned()));
    while set.len() > MAX_VALUES {
        set.pop_last();
    }
    for r in removed {
        if added.contains(r) || !set.contains(r) {
            continue;
        }
        let still = state
            .objects
            .values()
            .any(|o| o.current().present && o.current().data["assignee"].as_str() == Some(r));
        if !still {
            if was_capped {
                return Some(json!(crate::filter_fields::assignees(state)));
            }
            set.remove(r);
        }
    }
    Some(json!(set.into_iter().collect::<Vec<_>>()))
}

#[cfg(test)]
#[path = "store_board_lists_tests.rs"]
mod tests;
