//! Tests of the parse of range (ac:zcbgpi5g).
use super::*;
use serde_json::json;

fn one_range(a: Value) -> Range {
    let mut ranges = ranges(&json!({ "range": a })).unwrap().unwrap();
    assert_eq!(ranges.len(), 1);
    ranges.remove(0)
}

// ac:zcbgpi5g
// test:4t4szmsu
#[test]
fn range_takes_string_or_number_bounds_and_refuses_malformed_bounds() {
    let due = one_range(json!({"due_date": {"lte": "2026-12-09"}}));
    assert_eq!(due.path, ["due_date"]);
    assert!(!due.number);
    assert_eq!(due.bounds, [("<=", "2026-12-09".to_owned())]);
    let week = one_range(json!({"due_date": {"lte": "2026-12-15", "gte": "2026-12-09"}}));
    let want = [
        (">=", "2026-12-09".to_owned()),
        ("<=", "2026-12-15".to_owned()),
    ];
    assert_eq!(week.bounds, want);
    let points = one_range(json!({"plan.points": {"gt": 1, "lt": 8.5}}));
    assert_eq!(points.path, ["plan", "points"]);
    assert!(points.number);
    assert_eq!(
        points.bounds,
        [(">", "1".to_owned()), ("<", "8.5".to_owned())]
    );
    // HTTP sends JSON text.
    let text = json!({"range": "{\"due_date\":{\"gte\":\"2026-12-09\"}}"});
    assert_eq!(ranges(&text).unwrap().unwrap()[0].bounds.len(), 1);
    assert_eq!(ranges(&json!({"range": null})).unwrap(), None);
    assert_eq!(ranges(&json!({})).unwrap(), None);
    let many: serde_json::Map<String, Value> = (0..101)
        .map(|i| (format!("f{i}"), json!({"gt": i})))
        .collect();
    for bad in [
        json!({}),
        json!({"due_date": {}}),
        json!({"due_date": {"after": "2026-12-09"}}),
        json!({"due_date": {"gte": ""}}),
        json!({"due_date": {"gte": "2026-12-09", "lte": 5}}),
        json!({"due_date": {"gte": true}}),
        json!({"due_date": {"gte": []}}),
        json!({"due_date": {"gte": {}}}),
        json!({"due_date": {"gte": null}}),
        json!({"due_date": "2026-12-09"}),
        json!({"due date": {"gte": "2026-12-09"}}),
        json!({"a..b": {"gte": 1}}),
        json!("due_date"),
        json!(["due_date"]),
        Value::Object(many),
    ] {
        assert!(ranges(&json!({ "range": bad })).is_err(), "{bad}");
    }
}
