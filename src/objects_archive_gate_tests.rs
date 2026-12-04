//! The archive gate: the rule check, the refusal of done work at and below a node, the gate
//! field on the node or an ancestor, and the replay (objects_archive_gate.rs).
use super::*;
use crate::commands::{Command, apply};
use crate::objects::parent_hash::tests::{AT, save, workspace};

const REFUSAL: &str = "ac:a has done work below it: fill retire, remove the code, then archive";

fn command(value: Value) -> Command {
    serde_json::from_value(value).unwrap()
}

fn archive_op(w: &Workspace, target: &str) -> Command {
    let revision = w.objects[target].current().revision;
    command(json!({"op": "archive_object", "target": target, "revision": revision, "reason": "r"}))
}

fn archive(w: &mut Workspace, target: &str, position: u64) -> Result<()> {
    apply(w, "bob", &archive_op(w, target), position, AT)
}

/// The tree W of parent_hash with a gate on ac, no consumer rule, a done rule on task, and requirement r, ac a,
/// task t with `stage` and test x below a.
fn gated(stage: &str) -> Workspace {
    let mut w = workspace();
    let mut types = schema(&w).types;
    let ac = types.get_mut("ac").unwrap();
    ac.fields.insert(
        "retire".into(),
        serde_json::from_value(json!({"type": "text"})).unwrap(),
    );
    ac.archive_gate = Some("retire".into());
    ac.references.clear();
    let task = types.get_mut("task").unwrap();
    task.fields.insert(
        "stage".into(),
        serde_json::from_value(json!({"type": "enum", "values": ["todo", "done"]})).unwrap(),
    );
    task.done = Some(json!({"stage": "done"}).as_object().unwrap().clone());
    let put = json!({"op": "set_tree_schema", "revision": schema(&w).revision, "reason": "r",
        "put_types": {"ac": types["ac"], "task": types["task"]}});
    apply(&mut w, "bob", &command(put), 104, AT).unwrap();
    let nodes = [
        (
            "requirement",
            "r",
            "capability:c",
            json!({"title": "R", "owner": "bob", "body": "b"}),
        ),
        (
            "ac",
            "a",
            "requirement:r",
            json!({"title": "A", "owner": "bob", "body": "b"}),
        ),
        (
            "task",
            "t",
            "ac:a",
            json!({"title": "T", "owner": "bob", "body": "b", "stage": stage}),
        ),
        (
            "test",
            "x",
            "ac:a",
            json!({"title": "X", "owner": "bob", "body": "b"}),
        ),
    ];
    for (n, (kind, id, parent, data)) in nodes.into_iter().enumerate() {
        apply(
            &mut w,
            "bob",
            &save(kind, id, Some(parent), 0, data),
            105 + n as u64,
            AT,
        )
        .unwrap();
    }
    w
}

#[test]
fn done_work_below_a_closed_gate_refuses_ac_while_allowing_child_task_archive() {
    let mut w = gated("done");
    assert_eq!(
        archive(&mut w, "ac:a", 120).unwrap_err().to_string(),
        REFUSAL
    );
    // Normal PR landing archives completed tasks and tests while their parent AC stays live.
    archive(&mut w, "task:t", 120).unwrap();
    archive(&mut w, "test:x", 121).unwrap();
    // Archiving the AC afterwards still catches the archived done task in AC's subtree.
    assert_eq!(
        archive(&mut w, "ac:a", 122).unwrap_err().to_string(),
        REFUSAL
    );
    assert!(!REFUSAL.contains(';'));
}

#[test]
fn a_filled_gate_field_on_an_ancestor_opens_the_gate_for_child_criteria() {
    let mut w = gated("done");
    let mut types = schema(&w).types;
    types.get_mut("requirement").unwrap().fields.insert(
        "retire".into(),
        serde_json::from_value(json!({"type": "text"})).unwrap(),
    );
    let put = json!({"op": "set_tree_schema", "revision": schema(&w).revision, "reason": "r",
        "put_types": {"requirement": types["requirement"]}});
    apply(&mut w, "bob", &command(put), 119, AT).unwrap();
    let revision = w.objects["requirement:r"].current().revision;
    let fill = save(
        "requirement",
        "r",
        Some("capability:c"),
        revision,
        json!({"title": "R", "owner": "bob", "body": "b", "retire": "decommissioned"}),
    );
    apply(&mut w, "bob", &fill, 120, AT).unwrap();
    archive(&mut w, "task:t", 121).unwrap();
    archive(&mut w, "test:x", 122).unwrap();
    archive(&mut w, "ac:a", 123).unwrap();
    assert!(!w.objects["ac:a"].current().present);
}

#[test]
fn an_archived_done_node_still_counts_and_open_work_does_not() {
    let mut w = gated("todo");
    // No done work: the gate stays out of the way and the older rules decide.
    let live = archive(&mut w, "ac:a", 120).unwrap_err().to_string();
    assert_eq!(live, "cannot archive an object with active children");
    archive(&mut w, "task:t", 121).unwrap();
    let types = schema(&w).types;
    assert_eq!(closed(&w, &types, "test:x"), None);
    assert_eq!(closed(&w, &types, "ac:a").as_deref(), Some("retire"));
    assert!(check(&w, "ac:a", false).is_ok());
    // A passing test result below the node counts as done work.
    assert_eq!(check(&w, "ac:a", true).unwrap_err().to_string(), REFUSAL);
    // The archived task with a done stage counts too.
    let mut w = gated("done");
    let op = archive_op(&w, "task:t");
    crate::commands::apply_replay(&mut w, "bob", &op, 120, AT).unwrap();
    assert_eq!(check(&w, "ac:a", false).unwrap_err().to_string(), REFUSAL);
    assert_eq!(subtree(&w, "ac:a"), ["ac:a", "task:t", "test:x"]);
}

#[test]
fn the_rule_names_an_own_typed_field() {
    let rule = |gate: &str, field: Value| -> String {
        let t: TreeType = serde_json::from_value(json!({"title": "A", "role": "ac",
            "archive_gate": gate, "fields": {"retire": field}}))
        .unwrap();
        check_rule(&t)
            .map(|_| "ok".into())
            .unwrap_or_else(|e| e.to_string())
    };
    assert_eq!(rule("retire", json!({"type": "text"})), "ok");
    assert_eq!(
        rule(" ", json!({"type": "text"})),
        "archive_gate must name a field"
    );
    let absent = "archive_gate field other must be an own typed field of the type";
    assert_eq!(rule("other", json!({"type": "text"})), absent);
    let computed = json!({"type": "enum", "values": ["x"], "from": "children"});
    assert!(rule("retire", computed).ends_with("must be an own typed field of the type"));
    let none: TreeType = serde_json::from_value(json!({"title": "A", "role": "ac"})).unwrap();
    assert!(
        serde_json::to_value(&none)
            .unwrap()
            .get("archive_gate")
            .is_none()
    );
}

#[test]
fn a_value_counts_unless_it_is_null_false_blank_or_empty() {
    for empty in [
        json!(null),
        json!(false),
        json!(""),
        json!("  "),
        json!([]),
        json!({}),
    ] {
        assert!(!filled(Some(&empty)), "{empty}");
    }
    assert!(!filled(None));
    for value in [
        json!("x"),
        json!(0),
        json!(true),
        json!(["a"]),
        json!({"a": 1}),
    ] {
        assert!(filled(Some(&value)), "{value}");
    }
}
