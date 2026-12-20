use super::*;
use crate::commands::{Command, apply as apply_command};
use crate::model::Workspace;
use serde_json::json;

fn cmd(v: Value) -> Command {
    serde_json::from_value(v).unwrap()
}

fn seed_workspace() -> Workspace {
    let mut w = Workspace::default();
    let create = cmd(json!({"op": "workspace", "title": "Reset"}));
    apply_command(&mut w, "bob", &create, 1, "2026-12-20T00:00:00Z").unwrap();
    for (n, op) in [
        "migrate_notes",
        "migrate_tasks",
        "migrate_schema",
        "migrate_documents",
        "migrate_task_claims",
        "migrate_persistent_claims",
        "migrate_consumers",
        "migrate_consumer_drops",
        "migrate_test_rules",
        "migrate_note_parents",
        "migrate_body",
        "migrate_purpose",
        "migrate_test_nodes",
        "migrate_generic_nodes",
        "migrate_decision_required",
    ]
    .into_iter()
    .enumerate()
    {
        crate::commands::apply_replay(
            &mut w,
            "bob",
            &cmd(json!({"op": op})),
            n as u64 + 2,
            "2026-12-20T00:00:00Z",
        )
        .unwrap();
    }
    let rev = schema(&w).revision;
    let schema_cmd = cmd(json!({
        "op": "set_tree_schema",
        "revision": rev,
        "reason": "Setup reset_rules",
        "put_types": {
            "requirement": {"title": "REQ", "role": "requirement", "status": "children", "root": true, "parents": []},
            "source": {"title": "SRC", "role": "document", "status": "none", "root": true, "source": true, "parents": []},
            "ac": {
                "title": "AC",
                "role": "ac",
                "status": "children",
                "root": false,
                "parents": ["requirement"],
                "references": {
                    "sources": {"title": "Sources", "target": "source", "multiple": true, "required": false}
                },
                "fields": {
                    "stage": {"type": "enum", "values": ["to_decide", "to_audit", "done"], "reset_on_change": false},
                    "approved_revision": {"type": "number"},
                    "return_note": {"type": "text", "reset_on_change": false},
                    "tags": {"type": "list", "reset_on_change": false}
                },
                "reset_rules": [
                    {
                        "on": ["title", "body", "sources", "relations.depends_on"],
                        "set": {"stage": "to_decide", "return_note": null, "assignee": null}
                    },
                    {
                        "on": ["contract"],
                        "set": {"approved_revision": null},
                        "force": true
                    }
                ]
            }
        }
    }));
    apply_command(&mut w, "bob", &schema_cmd, 200, "2026-12-20T00:00:01Z").unwrap();
    for (pos, raw) in [
        (
            201,
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"R1","owner":"bob","body":"Rule"},"reason":"Seed"}),
        ),
        (
            202,
            json!({"op":"save_object","kind":"source","id":"s1","revision":0,"parent":null,"data":{"title":"S1","owner":"bob","body":"Src"},"reason":"Seed"}),
        ),
        (
            203,
            json!({"op":"save_object","kind":"ac","id":"dep","revision":0,"parent":"requirement:r1","data":{"title":"Dep","owner":"bob","body":"Dep"},"reason":"Seed"}),
        ),
        (
            204,
            json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"bob","body":"Initial","stage":"done","approved_revision":1,"return_note":"old","assignee":"worker1","tags":["v1"]},"reason":"Seed"}),
        ),
    ] {
        apply_command(&mut w, "bob", &cmd(raw), pos, "2026-12-20T00:00:02Z").unwrap();
    }
    w
}

#[test]
fn reset_rules_validation_refuses_bad_triggers_targets_and_overlap() {
    let check = |rules: Value| {
        let t: TreeType = serde_json::from_value(json!({
            "title": "AC",
            "role": "ac",
            "fields": {
                "stage": {"type": "enum", "values": ["to_decide", "done"]},
                "comp": {"type": "enum", "values": ["a", "b"], "from": "children"},
                "tags": {"type": "list"}
            },
            "required_fields": {"stage": "stage required"},
            "reset_rules": rules
        }))
        .unwrap();
        validate(&t).unwrap_err().to_string()
    };
    assert!(check(json!([{"on": [], "set": {"stage": "to_decide"}}])).contains("1 to 10"));
    assert!(check(json!([{"on": ["body"], "set": {}}])).contains("1 to 20"));
    assert!(
        check(json!([{"on": ["stage"], "set": {"stage": "to_decide"}}]))
            .contains("both on and set")
    );
    assert!(
        check(json!([{"on": ["nope"], "set": {"stage": "to_decide"}}]))
            .contains("unknown reset_rules.on")
    );
    assert!(check(json!([{"on": ["body"], "set": {"comp": "a"}}])).contains("only an own field"));
    assert!(
        check(json!([{"on": ["body"], "set": {"stage": "bad"}}]))
            .contains("invalid reset_rules.set")
    );
    assert!(
        check(json!([{"on": ["body"], "set": {"stage": null}}]))
            .contains("cannot clear a required field")
    );
    assert!(check(json!([{"on": ["body"], "set": {"assignee": 5}}])).contains("assignee"));
    assert!(
        check(json!([
            {"on": ["body"], "set": {"stage": "to_decide"}},
            {"on": ["title"], "set": {"stage": "done"}}
        ]))
        .contains("more than one rule")
    );
}

#[test]
fn reset_rules_reset_multiple_fields_in_one_save_with_soft_and_force_modes() {
    let mut w = seed_workspace();
    let data = &w.objects["ac:a1"].current().data;
    assert_eq!(
        (
            &data["stage"],
            &data["assignee"],
            &data["approved_revision"]
        ),
        (&json!("done"), &json!("worker1"), &json!(1))
    );

    // Updating a quiet field (tags) resets nothing.
    let quiet = cmd(json!({
        "op":"save_object","kind":"ac","id":"a1","revision":1,"parent":"requirement:r1",
        "data":{"title":"A1","owner":"bob","body":"Initial","stage":"done","approved_revision":1,"return_note":"old","assignee":"worker1","tags":["urgent"]},
        "reason":"Tag"
    }));
    apply_command(&mut w, "bob", &quiet, 205, "2026-12-20T00:00:03Z").unwrap();
    assert!(w.last_reset.is_empty());
    assert_eq!(w.objects["ac:a1"].current().data["stage"], "done");

    // Updating body resets stage, return_note, assignee (soft rule 1) and clears approved_revision (force rule 2) in one save.
    let edit_body = cmd(json!({
        "op":"save_object","kind":"ac","id":"a1","revision":2,"parent":"requirement:r1",
        "data":{"title":"A1","owner":"bob","body":"Changed","stage":"done","approved_revision":2,"return_note":"old","assignee":"worker1","tags":["urgent"]},
        "reason":"Edit body"
    }));
    apply_command(&mut w, "bob", &edit_body, 206, "2026-12-20T00:00:04Z").unwrap();
    let data = &w.objects["ac:a1"].current().data;
    assert_eq!(data["stage"], "to_decide");
    assert!(data.get("return_note").is_none());
    assert!(data.get("assignee").is_none());
    assert!(data.get("approved_revision").is_none());
    assert_eq!(
        w.last_reset,
        vec!["approved_revision", "assignee", "return_note", "stage"]
    );

    // Explicit stage and assignee changes win under force: false, while force: true still clears approved_revision.
    let explicit = cmd(json!({
        "op":"save_object","kind":"ac","id":"a1","revision":3,"parent":"requirement:r1",
        "data":{"title":"A1","owner":"bob","body":"Changed again","stage":"to_audit","assignee":"worker2","approved_revision":3,"tags":["urgent"]},
        "reason":"Explicit transition"
    }));
    apply_command(&mut w, "bob", &explicit, 207, "2026-12-20T00:00:05Z").unwrap();
    let data = &w.objects["ac:a1"].current().data;
    assert_eq!(
        (&data["stage"], &data["assignee"]),
        (&json!("to_audit"), &json!("worker2"))
    );
    assert!(data.get("approved_revision").is_none());
    assert_eq!(w.last_reset, vec!["approved_revision"]);

    // Adding a related edge does NOT trigger relations.depends_on.
    let add_rel = cmd(json!({
        "op":"save_object","kind":"ac","id":"a1","revision":4,"parent":"requirement:r1",
        "data":{"title":"A1","owner":"bob","body":"Changed again","stage":"to_audit","assignee":"worker2","tags":["urgent"]},
        "relations":{"related":{"edges":[{"to":"ac:dep"}]}},
        "reason":"Add related only"
    }));
    apply_command(&mut w, "bob", &add_rel, 208, "2026-12-20T00:00:06Z").unwrap();
    assert!(w.last_reset.is_empty());
    assert_eq!(w.objects["ac:a1"].current().data["stage"], "to_audit");

    // Adding a depends_on edge triggers relations.depends_on and resets both stage and assignee.
    let add_dep = cmd(json!({
        "op":"save_object","kind":"ac","id":"a1","revision":5,"parent":"requirement:r1",
        "data":{"title":"A1","owner":"bob","body":"Changed again","stage":"to_audit","assignee":"worker2","tags":["urgent"]},
        "relations":{"related":{"edges":[{"to":"ac:dep"}]},"depends_on":{"edges":[{"to":"ac:dep"}]}},
        "reason":"Add dependency"
    }));
    apply_command(&mut w, "bob", &add_dep, 209, "2026-12-20T00:00:07Z").unwrap();
    let data = &w.objects["ac:a1"].current().data;
    assert_eq!(data["stage"], "to_decide");
    assert!(data.get("assignee").is_none());
    assert_eq!(w.last_reset, vec!["assignee", "stage"]);
}
