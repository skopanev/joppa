//! Tests of the parse of changed, empty and filled (ac:nj6lu2qg, ac:msaue4cc).
use super::*;
use serde_json::json;

#[test]
fn changed_takes_a_field_and_time_bounds() {
    let a = json!({"changed": {"field": "stage", "gte": "2026-12-01T10:00:00Z", "lt": "2026-12-02T10:00:00+02:00"}});
    let changed = changed(&a).unwrap().unwrap();
    assert_eq!(changed.field, "stage");
    let want = [
        (">=", "2026-12-01T10:00:00+00:00".to_owned()),
        ("<", "2026-12-02T10:00:00+02:00".to_owned()),
    ];
    assert_eq!(changed.bounds, want);
    // HTTP sends JSON text, and the journal form of a time also reads.
    let text =
        json!({"changed": "{\"field\":\"stage\",\"lte\":\"2026-12-01 19:02:29.123456+00\"}"});
    let changed = super::changed(&text).unwrap().unwrap();
    assert_eq!(
        changed.bounds,
        [("<=", "2026-12-01T19:02:29.123456+00:00".to_owned())]
    );
    assert_eq!(super::changed(&json!({"changed": null})).unwrap(), None);
    assert_eq!(super::changed(&json!({})).unwrap(), None);
}

#[test]
fn changed_refuses_a_malformed_filter() {
    let time = "2026-12-01T10:00:00Z";
    for bad in [
        json!({"field": "stage"}),
        json!({"gte": time}),
        json!({"field": "stage", "after": time}),
        json!({"field": "stage", "gte": "yesterday"}),
        json!({"field": "stage", "gte": 5}),
        json!({"field": "a.b", "gte": time}),
        json!({"field": "", "gte": time}),
        json!("stage"),
        json!(["stage"]),
    ] {
        let refusal = changed(&json!({"changed": bad})).unwrap_err().to_string();
        assert!(refusal.starts_with("changed "), "{bad}: {refusal}");
    }
}

#[test]
fn empty_and_filled_take_field_names_and_dotted_paths() {
    let a =
        json!({"empty": ["sources", "delivery.state", "relations.depends_on"], "filled": "tags"});
    let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let want = vec![
        path(&["sources"]),
        path(&["delivery", "state"]),
        path(&["relations", "depends_on"]),
    ];
    assert_eq!(paths(&a, "empty").unwrap(), Some(want));
    assert_eq!(paths(&a, "filled").unwrap(), Some(vec![path(&["tags"])]));
    for bad in [json!(["relations"]), json!(["relations.depends_on.to"])] {
        let refusal = paths(&json!({"empty": bad}), "empty")
            .unwrap_err()
            .to_string();
        assert_eq!(refusal, "relations path in empty must be relations.<key>");
    }
    // HTTP sends a JSON list or keys separated by commas.
    let text = json!({"empty": "[\"sources\"]", "filled": "sources,a.b"});
    assert_eq!(
        paths(&text, "empty").unwrap(),
        Some(vec![path(&["sources"])])
    );
    let two = vec![path(&["sources"]), path(&["a", "b"])];
    assert_eq!(paths(&text, "filled").unwrap(), Some(two));
    assert_eq!(paths(&json!({}), "empty").unwrap(), None);
    for bad in [
        json!([]),
        json!(["a..b"]),
        json!([""]),
        json!([5]),
        json!({"a": 1}),
    ] {
        let refusal = paths(&json!({"filled": bad}), "filled")
            .unwrap_err()
            .to_string();
        assert!(
            refusal.starts_with("filled takes a list"),
            "{bad}: {refusal}"
        );
    }
}
