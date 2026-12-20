//! The types that a walk expands to reach the read types (`ancestors`).
use super::ancestors;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn types(rules: Value) -> BTreeMap<String, Value> {
    serde_json::from_value(rules).unwrap()
}

fn kinds(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

// ac:sdrzwwcx
// test:jfg6td9y
#[test]
fn a_walk_expands_only_the_types_that_can_be_an_ancestor_of_the_read_types() {
    let tree = types(json!({
        "domain": {"parents": []},
        "tech": {"parents": ["domain"]},
        "requirement": {"parents": ["tech"]},
        "ac": {"parents": ["requirement", "ac"]},
        "test": {"parents": ["ac"]},
        "task": {"parents": ["ac"]},
        "note": {"parents": ["*"]}
    }));
    let all = |names: &[&str]| ancestors(&tree, &kinds(names));
    assert_eq!(all(&["requirement"]), Some(kinds(&["domain", "tech"])));
    // A type that can be its own parent expands too, and no read expands a test or a task.
    let ac = Some(kinds(&["ac", "domain", "requirement", "tech"]));
    assert_eq!(all(&["ac"]), ac);
    assert_eq!(all(&["test", "task"]), ac);
    assert_eq!(all(&["domain"]), Some(vec![]));
    // A parents rule `*` on the way, or a type outside the schema, expands each type.
    assert_eq!(all(&["note"]), None);
    assert_eq!(all(&["ac", "note"]), None);
    assert_eq!(all(&["gone"]), None);
}

#[test]
fn tier_kinds_infers_union_when_every_tier_narrows_kind() {
    let parse = |v: Value| crate::node_filter::NodeFilter::parse(&v).unwrap();
    let f1 = parse(json!({
        "tiers": [
            {"kind": "ac", "data": {"stage": "todo"}},
            {"any_of": [{"kind": "ac"}, {"kind": "task"}]}
        ]
    }));
    assert_eq!(
        super::tier_kinds(f1.tiers.as_deref()),
        Some(kinds(&["ac", "task"]))
    );
    let f2 = parse(json!({
        "tiers": [
            {"kind": "ac"},
            {"data": {"stage": "todo"}}
        ]
    }));
    assert_eq!(super::tier_kinds(f2.tiers.as_deref()), None);
}
