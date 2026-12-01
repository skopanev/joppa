//! Tests of the change time of each data field (ac:atl6jufo, ac:nj6lu2qg).
use super::*;
use serde_json::json;

fn revision(number: u32, at: &str, data: Value) -> ObjectRevision {
    serde_json::from_value(
        json!({"revision": number, "schema_revision": 1, "parent": null,
        "data": data, "actor": "bot", "at": at, "position": number, "reason": "r",
        "present": true}),
    )
    .unwrap()
}

fn times(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    (pairs.iter())
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

const T1: &str = "2026-12-01T10:00:00Z";
const T2: &str = "2026-12-01 11:00:00.123456+00";
const T3: &str = "2026-12-01T12:00:00Z";

#[test]
fn a_field_keeps_the_time_of_the_last_change_of_its_value() {
    let revisions = [
        revision(1, T1, json!({"title": "a", "stage": "new", "tags": ["x"]})),
        revision(2, T2, json!({"title": "b", "stage": "done", "tags": ["x"]})),
        revision(3, T3, json!({"title": "c", "stage": "done"})),
    ];
    // The first revision sets each field. The same value keeps its time, and a removal is a
    // change.
    let all = changes(&revisions, 0);
    let want = [("stage", T2), ("tags", T3), ("title", T3)];
    assert_eq!(all, times(&want));
    // Only the revisions after the stored row count.
    assert_eq!(
        changes(&revisions, 2),
        times(&[("tags", T3), ("title", T3)])
    );
    assert_eq!(changes(&revisions, 3), BTreeMap::new());
}

#[test]
fn a_shortened_history_and_a_bad_time_set_no_time() {
    // The state cache keeps only the current revision: the change of revision 5 is unknown.
    let current = [revision(5, T3, json!({"stage": "done"}))];
    assert_eq!(changes(&current, 0), BTreeMap::new());
    let revisions = [
        revision(4, T1, json!({"stage": "new"})),
        revision(5, "yesterday", json!({"stage": "done"})),
        revision(6, T3, json!({"stage": "done", "title": "t"})),
    ];
    assert_eq!(changes(&revisions, 4), times(&[("title", T3)]));
    let rows: Vec<Value> = rows("ac:a", times(&[("stage", T2)])).collect();
    assert_eq!(
        rows,
        [json!({"address": "ac:a", "field": "stage", "at": T2})]
    );
}
