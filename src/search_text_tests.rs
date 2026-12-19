//! Unit tests for clean search and embedding prose extraction.
use super::*;
use crate::model::{Attachment, Note, Notes};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn strips_operational_quiet_reference_structured_and_machine_fields() {
    let tree_type: TreeType = serde_json::from_value(json!({
        "title": "Item",
        "role": "ac",
        "parents": [],
        "references": {
            "consumer": {"target": "consumer", "multiple": false, "required": false, "title": "Consumer"}
        },
        "fields": {
            "stage": {"type": "enum", "values": ["todo", "done"], "key_write": true, "reset_on_change": false},
            "tags": {"type": "list", "key_write": true, "reset_on_change": false},
            "priority": {"type": "enum", "values": ["p0", "p1"], "key_write": true, "reset_on_change": false},
            "returns": {"type": "number", "key_write": true, "reset_on_change": false},
            "return_note": {"type": "text", "key_write": true, "reset_on_change": false},
            "quiet_note": {"type": "text", "reset_on_change": false},
            "computed_text": {"type": "text", "from": "parent"},
            "summary": {"type": "text"}
        }
    }))
    .unwrap();
    let data = json!({
        "title": "Payment refund rule",
        "body": "Refunds must settle in 5 business days.",
        "summary": "Applies to card payments only.",
        "owner": format!("user-{}", "a".repeat(64)),
        "assignee": "worker-1",
        "stage": "todo",
        "tags": ["payments", "urgent"],
        "priority": "p0",
        "returns": 3,
        "return_note": "Fix lint before retry",
        "quiet_note": "Internal operational note",
        "computed_text": "Inherited text",
        "consumer": "consumer:buyer",
        "depends_on": ["ac:other"],
        "before_launch": true,
        "commit": "a".repeat(40),
        "content_sha256": "b".repeat(64),
        "runner": {"lease": {"expires_at": "2026-12-19T12:00:00Z"}},
        "delivery": {"branch": "main", "pr": 42},
        "skip_commit": true,
        "external_url": "https://example.com/spec",
        "created_at": "2026-12-19T12:00:00Z",
        "ref_addr": "source:spec1",
        "uuid_val": "550e8400-e29b-41d4-a716-446655440000"
    });
    let prose = object_prose(&data, Some(&tree_type));
    assert_eq!(
        prose,
        "Refunds must settle in 5 business days.\nApplies to card payments only."
    );
}

#[test]
fn preserves_body_and_sorted_extra_prose_chunks() {
    let data = json!({
        "title": "Long doc",
        "owner": "owner",
        "part2": "second chunk",
        "body": "lead body",
        "part1": "first chunk"
    });
    assert_eq!(
        object_prose(&data, None),
        "lead body\nfirst chunk\nsecond chunk"
    );
}

#[test]
fn notes_fts_keeps_live_comments_and_attachment_names_only() {
    let mut comments = BTreeMap::new();
    comments.insert(
        "c1".into(),
        Note {
            actor: "user-deadbeef".into(),
            alias: Some("bot".into()),
            at: "2026-12-19T10:00:00Z".into(),
            text: "Active review comment".into(),
            reply_to: None,
            withdrawn: false,
        },
    );
    comments.insert(
        "c2".into(),
        Note {
            actor: "user-deadbeef".into(),
            alias: None,
            at: "2026-12-19T10:01:00Z".into(),
            text: "Withdrawn draft".into(),
            reply_to: None,
            withdrawn: true,
        },
    );
    let mut attachments = BTreeMap::new();
    attachments.insert(
        "f1".into(),
        Attachment {
            name: "receipt.pdf".into(),
            content_type: "application/pdf".into(),
            size: 1234,
            hash: "c".repeat(64),
            actor: "user-deadbeef".into(),
            alias: None,
            at: "2026-12-19T10:02:00Z".into(),
            removed: false,
            removed_at: None,
            check_result: None,
            valid_until: None,
        },
    );
    attachments.insert(
        "f2".into(),
        Attachment {
            name: "old.pdf".into(),
            content_type: "application/pdf".into(),
            size: 55,
            hash: "d".repeat(64),
            actor: "user-deadbeef".into(),
            alias: None,
            at: "2026-12-19T10:03:00Z".into(),
            removed: true,
            removed_at: Some("2026-12-19T10:04:00Z".into()),
            check_result: None,
            valid_until: None,
        },
    );
    let notes = Notes {
        description: "Fallback description".into(),
        comments,
        attachments,
    };
    let lines = notes_fts(&notes);
    assert_eq!(
        lines,
        vec![
            "Fallback description".to_owned(),
            "Active review comment".to_owned(),
            "receipt.pdf".to_owned(),
        ]
    );
}
