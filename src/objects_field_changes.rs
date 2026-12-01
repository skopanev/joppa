//! Part of `objects_project`: the change time of each data field (migration 084). A revision
//! changes a field when the value of the field differs from the revision before it. The first
//! revision sets each field that it has, and a removal of the field is a change. Only the
//! revisions after the stored row count, so a write reads no older revision from PostgreSQL.
use crate::objects::ObjectRevision;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The time of the last change of each field in the revisions after revision `after`. A
/// revision without the revision before it in `revisions` is only the base of the next one,
/// so a shortened history sets no time. A time that does not parse sets none.
pub(super) fn changes(revisions: &[ObjectRevision], after: u32) -> BTreeMap<String, String> {
    let empty = Map::new();
    let data = |r: &ObjectRevision| r.data.as_object().unwrap_or(&empty).clone();
    let mut times = BTreeMap::new();
    for (i, r) in revisions.iter().enumerate() {
        if r.revision <= after || crate::node_filter::journal_time(&r.at).is_none() {
            continue;
        }
        let previous = match i {
            0 if r.revision == 1 => Map::new(),
            0 => continue,
            _ => data(&revisions[i - 1]),
        };
        let current = data(r);
        for key in current.keys().chain(previous.keys()) {
            if current.get(key) != previous.get(key) {
                times.insert(key.clone(), r.at.clone());
            }
        }
    }
    times
}

/// The rows of joppa.field_changes for the changes of the object at `address`.
pub(super) fn rows(address: &str, times: BTreeMap<String, String>) -> impl Iterator<Item = Value> {
    times
        .into_iter()
        .map(move |(field, at)| serde_json::json!({"address": address, "field": field, "at": at}))
}

#[cfg(test)]
#[path = "objects_field_changes_tests.rs"]
mod tests;
