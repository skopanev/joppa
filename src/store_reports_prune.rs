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
    /// Effective reset boundary of each logical test slot (grouped across node address and titles).
    slots: Vec<Boundary>,
    /// Logical test slots that read each stored test name (address, current title, former titles).
    slots_of: HashMap<String, Vec<usize>>,
    /// The best counted record of each logical test slot and field dimensions.
    best: HashMap<(usize, Option<String>), Key>,
    /// The best counted record of each logical test slot and parsed dimension tag.
    tag_best: HashMap<(usize, DimTag), Key>,
    /// The best counted record of each logical test slot across all dimension tags.
    any_best: HashMap<usize, Key>,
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
        let mut slot_ids: HashMap<(Vec<String>, Boundary), usize> = HashMap::new();
        let mut slots: Vec<Boundary> = vec![];
        let mut slots_of: HashMap<String, Vec<usize>> = HashMap::new();
        let mut add_slot = |mut keys: Vec<String>, b: Boundary| {
            keys.sort();
            keys.dedup();
            if keys.is_empty() {
                return;
            }
            let eff = effective(b);
            slot_ids.entry((keys.clone(), eff)).or_insert_with(|| {
                let id = slots.len();
                slots.push(eff);
                for key in &keys {
                    slots_of.entry(key.clone()).or_default().push(id);
                }
                id
            });
        };
        for (_, listed, boundary) in criteria {
            let Some(listed) = listed else { continue };
            match &listed.boundaries {
                Some(own) => {
                    for (keys, b) in listed.keys.iter().zip(own) {
                        add_slot(keys.clone(), *b);
                    }
                }
                None => {
                    // A list without test nodes reads each test under its own stored name.
                    for test in &listed.tests {
                        add_slot(vec![test.clone()], *boundary);
                    }
                    for keys in &listed.keys {
                        add_slot(keys.clone(), *boundary);
                    }
                }
            }
        }
        Prune {
            reports: reports.iter().map(|r| (r.id, r)).collect(),
            commits,
            slots,
            slots_of,
            best: HashMap::new(),
            tag_best: HashMap::new(),
            any_best: HashMap::new(),
        }
    }

    /// True when `address` maps to at least one tracked test slot.
    pub(super) fn tracks(&self, address: &str) -> bool {
        self.slots_of.contains_key(address)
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

    /// True when every logical slot of `address` has a counted row at least as new as `newest`.
    /// A row of an older report with an older commit can then decide nothing.
    pub(super) fn decided(&self, address: &str, newest: Key) -> bool {
        self.slots_of.get(address).is_some_and(|all| {
            all.iter().all(|&slot| {
                self.best
                    .get(&(slot, None))
                    .is_some_and(|best| *best >= newest)
            })
        })
    }

    /// True when every logical slot of `address` has any counted row strictly newer than `max_top`.
    pub(super) fn decided_overall(&self, address: &str, max_top: Key) -> bool {
        self.slots_of.get(address).is_some_and(|all| {
            all.iter()
                .all(|&slot| self.any_best.get(&slot).is_some_and(|best| *best > max_top))
        })
    }

    /// True when an older report with `tag` and `max_top` cannot change either the overall status
    /// or any combination in `wanted` (or all combinations when `wanted` is None).
    pub(super) fn decided_for_wanted(
        &self,
        address: &str,
        max_top: Key,
        tag: &DimTag,
        strict: &[bool],
        wanted: Option<&[DimTag]>,
        all_none: &DimTag,
    ) -> bool {
        let Some(combos) = wanted else {
            return self.decided_for_tag(address, max_top, tag, strict, all_none);
        };
        if !self.decided_overall(address, max_top) {
            return false;
        }
        combos.iter().all(|combo| {
            !super::reports_dims::tag_matches(tag, combo, strict)
                || self.decided_for_tag(address, max_top, combo, strict, all_none)
        })
    }

    /// True when every logical slot of `address` has a counted row strictly newer than `max_top`
    /// for `tag` (or for the untagged `all_none` tuple when `all_none` counts for `tag`).
    pub(super) fn decided_for_tag(
        &self,
        address: &str,
        max_top: Key,
        tag: &DimTag,
        strict: &[bool],
        all_none: &DimTag,
    ) -> bool {
        let untagged_counts =
            tag != all_none && super::reports_dims::tag_matches(all_none, tag, strict);
        self.slots_of.get(address).is_some_and(|all| {
            all.iter().all(|&slot| {
                let exact = self
                    .tag_best
                    .get(&(slot, tag.clone()))
                    .is_some_and(|best| *best > max_top);
                exact
                    || (untagged_counts
                        && self
                            .tag_best
                            .get(&(slot, all_none.clone()))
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
        let Some(slots) = self.slots_of.get(address) else {
            return true;
        };
        let mut keep = false;
        for &slot in slots {
            let eligible = match self.slots[slot] {
                Boundary::None => true,
                Boundary::After(at) => r.receipt_us > at,
                Boundary::Unreadable => false,
            };
            if !eligible {
                continue;
            }
            let top_any = self.any_best.entry(slot).or_insert(key);
            *top_any = (*top_any).max(key);
            if let Some(tag) = tag {
                let top_tag = self.tag_best.entry((slot, tag.clone())).or_insert(key);
                *top_tag = (*top_tag).max(key);
            }
            let best_key = (slot, dims.map(str::to_owned));
            let best = self.best.entry(best_key).or_insert(key);
            keep |= top >= *best;
            *best = (*best).max(key);
        }
        keep
    }
}
