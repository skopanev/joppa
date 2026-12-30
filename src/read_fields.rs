//! `fields` paths on MCP object reads (requirement:read-contract): list fields, detail keys on
//! address reads, and document paths (`data.<name>`, or null when absent).
use crate::store::CardNeeds;
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

/// First path segments served directly by a list item.
pub const LIST_FIELDS: [&str; 29] = [
    "address",
    "archived",
    "data",
    "computed",
    "kind",
    "id",
    "revision",
    "parent",
    "title",
    "owner",
    "at",
    "body",
    "signal",
    "present",
    "note_status",
    "status",
    "process",
    "children",
    "child_counts",
    "relations",
    "parent_hash",
    "parent_hash_current",
    "parent_changed",
    "contract_hash",
    "excerpt",
    "data_keys",
    "status_label",
    "blocked",
    "dependents",
];

/// The keys of a detail read that a list item does not give. `comments_count` and
/// `files_count` are system fields: a data field of that name does not change them.
pub const DETAIL_FIELDS: [&str; 17] = [
    "relations",
    "comments",
    "comments_active",
    "comments_latest",
    "comments_count",
    "files",
    "files_count",
    "references",
    "relation_groups",
    "remote_links",
    "remote_review_required",
    "remote_links_revision",
    "child_workspace",
    "annotations",
    "result",
    "current_revision",
    "historical",
];

/// The detail keys that a list read gives too: one batch read of the page loads them, only
/// when the fields name them.
pub const LIST_DETAIL_FIELDS: [&str; 7] = [
    "comments",
    "comments_active",
    "comments_latest",
    "comments_count",
    "files",
    "files_count",
    "references",
];

/// The first segment of a path.
pub fn head(field: &str) -> &str {
    field.split('.').next().unwrap_or_default()
}

/// Whether a read must load the document data for `fields`.
pub fn needs_data(fields: &[String]) -> bool {
    fields.iter().any(|f| {
        let head = head(f);
        head == "data"
            || head == "data_keys"
            || head == "relations"
            || head == "references"
            || (!LIST_FIELDS.contains(&head) && !DETAIL_FIELDS.contains(&head))
    })
}

/// The facts that a read by address loads for `fields` under the active contract revision.
pub fn card_needs(fields: Option<&[String]>) -> CardNeeds {
    card_needs_for(fields, crate::contract_revision::current())
}

/// The facts that a read by address loads for `fields` at `contract_rev`.
pub fn card_needs_for(fields: Option<&[String]>, contract_rev: u32) -> CardNeeds {
    let Some(fields) = fields else {
        return match contract_rev {
            1 => CardNeeds::CARD_V1,
            _ => CardNeeds::CARD,
        };
    };
    let mut needs = CardNeeds::default();
    for field in fields {
        match head(field) {
            "data" | "data_keys" => needs.document = true,
            "relations" => (needs.document, needs.edges) = (true, true),
            "comments" | "comments_active" | "comments_latest" | "files" | "annotations" => {
                needs.notes = true
            }
            "comments_count" | "files_count" => needs.counts = true,
            "relation_groups" => needs.groups = true,
            "references" => (needs.document, needs.references) = (true, true),
            "remote_links" | "remote_review_required" | "remote_links_revision" => {
                needs.remote = true
            }
            "child_workspace" => (needs.document, needs.remote) = (true, true),
            "children" => needs.children = true,
            "result" => needs.result = true,
            "note_status" => needs.inbox = true,
            "blocked" | "dependents" => needs.dependency = true,
            // A bare name reads its data field.
            head if !LIST_FIELDS.contains(&head) && !DETAIL_FIELDS.contains(&head) => {
                needs.document = true
            }
            _ => {}
        }
    }
    needs
}

/// The detail facts (`notes`, `counts`, `references`) that a list read loads for `fields`.
pub fn list_needs(fields: Option<&[String]>) -> CardNeeds {
    let wanted: Vec<String> = fields
        .into_iter()
        .flatten()
        .filter(|f| LIST_DETAIL_FIELDS.contains(&head(f)))
        .cloned()
        .collect();
    let mut needs = match wanted.is_empty() {
        true => CardNeeds::default(),
        false => card_needs(Some(&wanted)),
    };
    let names = fields.into_iter().flatten().map(|f| head(f));
    needs.dependency = names
        .into_iter()
        .any(|f| f == "blocked" || f == "dependents");
    needs
}

/// Refuse old text fields (`description`, `contract`), `group_by` keys, and unknown detail keys.
pub fn check_fields(fields: &[String], known: impl Fn(&str) -> bool) -> Result<()> {
    for field in fields {
        if field.starts_with("parent.") || field.starts_with("ancestor:") {
            bail!("{field} is a group_by key, use group_by or tiers with has_parent");
        }
        let head = head(field);
        let text = field.strip_prefix("data.").map_or(head, self::head);
        if let Some(old) = crate::body_migration::OLD_FIELDS
            .iter()
            .find(|f| **f == text)
        {
            bail!(crate::body_migration::refusal(old));
        }
        if DETAIL_FIELDS.contains(&head) && !LIST_FIELDS.contains(&head) && !known(head) {
            bail!("unknown field {field}");
        }
    }
    Ok(())
}

/// The value at a dotted path, or null.
pub(crate) fn path(value: &Value, path: &str) -> Value {
    path.split('.')
        .try_fold(value, |v, key| v.get(key))
        .cloned()
        .unwrap_or(Value::Null)
}

/// The value of one path: a list field of `item`, a key of `detail`, or a path in `data`.
pub fn value(item: &Value, detail: Option<&Value>, field: &str) -> Value {
    if let Some(value) = super::derived::derived(item, field) {
        return value;
    }
    let head = head(field);
    match detail {
        // `status` is the tone, as in a plain list item; `note_status` names the Inbox state.
        _ if field == "status" => item["signal"]["tone"].clone(),
        _ if field == "current_revision" || field == "historical" => path(item, field),
        _ if field == "data" && crate::contract_revision::current() >= 2 => {
            let mut d = item["data"].clone();
            crate::read_compact::strip_empty_v2(&mut d);
            if d.is_object() { d } else { json!({}) }
        }
        Some(detail) if field == "relations" => match path(detail, field) {
            Value::Null => json!({}),
            value => value,
        },
        Some(detail) if DETAIL_FIELDS.contains(&head) => path(detail, field),
        _ if LIST_FIELDS.contains(&head) => path(item, field),
        // A bare name reads the authored data, else the computed value.
        _ => match path(&item["data"], field) {
            Value::Null => path(&item["computed"], field),
            value => value,
        },
    }
}

/// Object read by address with `fields`: `"address"` plus each requested path.
pub fn object_fields(reply: &Value, detail: Option<&Value>, fields: &[String]) -> Value {
    let (document, data) = (&reply["document"], &reply["document"]["data"]);
    fn non_null(v: &Value) -> Option<&Value> {
        (!v.is_null()).then_some(v)
    }
    let rev = non_null(&document["revision"]).unwrap_or(&reply["current_revision"]);
    let current_rev = non_null(&reply["current_revision"]).unwrap_or(rev);
    let note_status =
        (reply["inbox"] == true).then(|| data["status"].as_str().unwrap_or("unprocessed"));
    let item = json!({"address": reply["address"], "kind": reply["kind"], "id": reply["id"],
    "revision": rev, "current_revision": current_rev,
    "historical": reply["historical"] == true,
    "parent": document["parent"], "data": data, "title": data["title"], "owner": data["owner"],
    "at": document["at"], "body": data["body"],
    "signal": reply["signal"], "present": document["present"] != false,
    "note_status": note_status, "process": super::derived::clean_process(reply),
    "status": crate::read_compact::status(reply), "children": reply["children"],
    "child_counts": reply["child_counts"],
    "parent_hash": reply["parent_hash"], "parent_hash_current": reply["parent_hash_current"],
    "parent_changed": reply["parent_changed"] == true, "contract_hash": reply["contract_hash"],
    "blocked": reply["blocked"] == true, "dependents": reply["dependents"].as_i64().unwrap_or(0),
    "computed": match &reply["computed"] {
        Value::Null => json!({}),
        computed => computed.clone(),
    }});
    let mut out = Map::new();
    out.insert("address".into(), item["address"].clone());
    for field in fields {
        out.insert(field.clone(), value(&item, detail, field));
    }
    Value::Object(out)
}

#[cfg(test)]
#[path = "read_fields_tests.rs"]
mod tests;
