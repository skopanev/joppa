//! Part of `reports`: the results that can still decide a status. The rows of a workspace only
//! grow, so the stream keeps a row only while its commit can be the deciding commit of its test.
//! A test decides by its newest eligible counted record, and fail_wins reads every record of
//! that commit. So a row whose commit has no record as new as the best counted row of the same
//! test, field dimensions and boundary can decide nothing. A skip or a todo outside a record
//! never counts.
use super::reports_dims::DimTag;
use crate::ac_tests::{Boundary, Listed, Report};
use std::collections::HashMap;

/// The order of a record: its commit order, then its first receipt. Higher is newer.
pub(super) type Key = (i64, i64);

pub(super) struct Prune<'a> {
    reports: HashMap<i64, &'a Report>,
    /// The newest record of each commit.
    commits: HashMap<&'a str, Key>,
    /// The boundaries of each stored test name: one for each criterion or test node that reads it.
    boundaries: HashMap<String, Vec<Boundary>>,
    /// The best counted record of each test name, field dimensions and boundary.
    best: HashMap<(String, Option<String>, usize), Key>,
    /// The best counted record of each test name, parsed dimension tag, and boundary.
    tag_best: HashMap<(String, DimTag, usize), Key>,
}

impl<'a> Prune<'a> {
    pub(super) fn new(
        reports: &'a [Report],
        criteria: &[(String, Option<Listed>, Boundary)],
        reset: bool,
    ) -> Self {
        let mut commits: HashMap<&str, Key> = HashMap::new();
        for r in reports {
            let top = commits.entry(&r.commit).or_insert((r.order, r.received_us));
            *top = (*top).max((r.order, r.received_us));
        }
        let effective = |b: Boundary| if reset { b } else { Boundary::None };
        let mut boundaries: HashMap<String, Vec<Boundary>> = HashMap::new();
        for (_, listed, boundary) in criteria {
            let Some(listed) = listed else { continue };
            let each: Vec<Boundary> = match &listed.boundaries {
                Some(own) => own.clone(),
                None => {
                    // A list without test nodes reads the results under the test names.
                    for test in &listed.tests {
                        let all = boundaries.entry(test.clone()).or_default();
                        all.push(effective(*boundary));
                    }
                    vec![*boundary; listed.keys.len()]
                }
            };
            for (keys, b) in listed.keys.iter().zip(each) {
                for key in keys {
                    boundaries
                        .entry(key.clone())
                        .or_default()
                        .push(effective(b));
                }
            }
        }
        Prune {
            reports: reports.iter().map(|r| (r.id, r)).collect(),
            commits,
            boundaries,
            best: HashMap::new(),
            tag_best: HashMap::new(),
        }
    }

    /// The newest record key of `report`'s commit, or the report's own key without a commit.
    pub(super) fn top_commit(&self, report: i64) -> Option<Key> {
        let r = self.reports.get(&report)?;
        let key = (r.order, r.received_us);
        Some(if r.commit.is_empty() {
            key
        } else {
            self.commits[r.commit.as_str()]
        })
    }

    /// True when every boundary of `address` has a counted row at least as new as `newest`.
    /// A row of an older report with an older commit can then decide nothing.
    pub(super) fn decided(&self, address: &str, newest: Key) -> bool {
        self.boundaries.get(address).is_some_and(|all| {
            (0..all.len()).all(|index| {
                let slot = (address.to_owned(), None, index);
                self.best.get(&slot).is_some_and(|best| *best >= newest)
            })
        })
    }

    /// True when every boundary of `address` has a counted row strictly newer than `max_top`
    /// for `tag` (or for the untagged `all_none` tuple, which counts for every combination).
    pub(super) fn decided_for_tag(
        &self,
        address: &str,
        max_top: Key,
        tag: &DimTag,
        all_none: &DimTag,
    ) -> bool {
        self.boundaries.get(address).is_some_and(|all| {
            (0..all.len()).all(|index| {
                let exact = self
                    .tag_best
                    .get(&(address.to_owned(), tag.clone(), index))
                    .is_some_and(|best| *best > max_top);
                exact
                    || (tag != all_none
                        && self
                            .tag_best
                            .get(&(address.to_owned(), all_none.clone(), index))
                            .is_some_and(|best| *best > max_top))
            })
        })
    }

    /// True when the row of `report` for `address` can still decide a status.
    pub(super) fn keep(
        &mut self,
        report: i64,
        address: &str,
        dims: Option<&str>,
        tag: Option<&DimTag>,
        status: &str,
    ) -> bool {
        let Some(r) = self.reports.get(&report) else {
            return false;
        };
        if !r.recorded && matches!(status, "skipped" | "todo") {
            return false;
        }
        let key = (r.order, r.received_us);
        // A record without a commit is a commit of its own.
        let top = match r.commit.is_empty() {
            true => key,
            false => self.commits[r.commit.as_str()],
        };
        // A name that no list names here keeps its rows: the status decides without this pass.
        let Some(boundaries) = self.boundaries.get(address) else {
            return true;
        };
        let mut keep = false;
        for (index, boundary) in boundaries.iter().enumerate() {
            let eligible = match boundary {
                Boundary::None => true,
                Boundary::After(at) => r.receipt_us > *at,
                Boundary::Unreadable => false,
            };
            if !eligible {
                continue;
            }
            if let Some(tag) = tag {
                let top_tag = self
                    .tag_best
                    .entry((address.to_owned(), tag.clone(), index))
                    .or_insert(key);
                *top_tag = (*top_tag).max(key);
            }
            let slot = (address.to_owned(), dims.map(str::to_owned), index);
            let best = self.best.entry(slot).or_insert(key);
            keep |= top >= *best;
            *best = (*best).max(key);
        }
        keep
    }
}
