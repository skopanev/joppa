//! Narrow `state_rows::affected` when a requirement revision changes only criteria.
use crate::model::{Ac, Requirement};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Return differing criterion IDs when a requirement revision changed only criteria (no
/// removal, no legacy runs, issues, confirmation, or acceptance, and identical header fields).
pub(super) fn ac_only_diff(
    new: &Requirement,
    old: Option<&Arc<Requirement>>,
) -> Option<Vec<String>> {
    let old = old?;
    if new.capability != old.capability || new.comments != old.comments {
        return None;
    }
    let (nr, or) = (new.revisions.last()?, old.revisions.last()?);
    let same_meta = nr.capability == or.capability
        && nr.consumers == or.consumers
        && nr.title == or.title
        && nr.body == or.body
        && nr.owner == or.owner
        && nr.confirmed == or.confirmed
        && !nr.confirmed
        && nr.tasks == or.tasks
        && nr.runs.is_empty()
        && or.runs.is_empty()
        && nr.issues.is_empty()
        && or.issues.is_empty()
        && nr.acceptance.is_none()
        && or.acceptance.is_none()
        && nr.coverage_policy == or.coverage_policy
        && nr.coverage_change == or.coverage_change
        && nr.prior_checks == or.prior_checks
        && nr.coverage_review == or.coverage_review
        && nr.verification_scope == or.verification_scope
        && nr.sources == or.sources;
    if !same_meta {
        return None;
    }
    let old_map: BTreeMap<&str, &Ac> = or.acs.iter().map(|a| (a.id.as_str(), a)).collect();
    let new_map: BTreeMap<&str, &Ac> = nr.acs.iter().map(|a| (a.id.as_str(), a)).collect();
    if old_map.keys().any(|id| !new_map.contains_key(id)) {
        return None;
    }
    Some(
        nr.acs
            .iter()
            .filter(|a| old_map.get(a.id.as_str()).copied() != Some(*a))
            .map(|a| a.id.clone())
            .collect(),
    )
}
