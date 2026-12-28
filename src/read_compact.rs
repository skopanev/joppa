//! The compact shape of MCP read replies. A list page gives at most PAGE short items, or
//! FIELDS_PAGE items with `fields`. A detail read keeps the stored document byte for byte and
//! counts its comments and files, and empty keys go away everywhere outside the authored
//! document. MCP replies carry no `item_id`: an agent names objects by address, and
//! joppa_search resolves a copied ID.
use anyhow::Result;
use serde_json::{Map, Value, json};

pub use crate::read_detail::{
    detail, detail_for, detail_keys, detail_keys_sized, headers, list_detail, revision,
};
#[path = "read_fields.rs"]
mod fields;
pub use fields::{
    DETAIL_FIELDS, LIST_DETAIL_FIELDS, LIST_FIELDS, card_needs, card_needs_for, check_fields, head,
    list_needs, needs_data, object_fields,
};
#[path = "read_derived.rs"]
mod derived;
pub use derived::{DERIVED, derived, parent_hash_facts, unknown_object};

/// The page size of object lists, comments and edges.
pub const PAGE: usize = 25;

/// The page size of a joppa_objects list with `fields`.
pub const FIELDS_PAGE: usize = 100;

/// Keys whose values stay as stored in `contract_revision: 1`.
const AUTHORED_V1: [&str; 5] = ["document", "data", "command", "remote_links", "relations"];

/// Keys whose values stay as stored in `contract_revision: 2` (`data` strips null and empty keys).
const AUTHORED_V2: [&str; 3] = ["document", "remote_links", "relations"];

/// The status of an object: the label and the tone of its signal.
pub(crate) fn status(item: &Value) -> Option<Value> {
    let signal = &item["signal"];
    let mut out = Map::new();
    for key in ["label", "tone"] {
        if let Some(text) = signal[key].as_str().filter(|t| !t.is_empty()) {
            out.insert(key.into(), json!(text));
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// One list item: address, title, the status tone and the assignee when the node has one. With
/// `fields`, the address and each named path, also when the value is empty.
pub fn list_item(item: &Value, fields: Option<&[String]>) -> Value {
    let mut out = Map::new();
    out.insert("address".into(), item["address"].clone());
    match fields {
        Some(fields) => {
            let detail = fields
                .iter()
                .any(|f| LIST_DETAIL_FIELDS.contains(&head(f)))
                .then(|| list_detail(item));
            for field in fields {
                let d = LIST_DETAIL_FIELDS
                    .contains(&head(field))
                    .then_some(detail.as_ref())
                    .flatten();
                out.insert(field.clone(), fields::value(item, d, field));
            }
        }
        None => {
            if let Some(title) = item["title"].as_str() {
                out.insert("title".into(), json!(title));
            }
            // The tone alone keeps 10 items under 1 KB; the detail read gives the label.
            if let Some(tone) = item["signal"]["tone"].as_str().filter(|t| !t.is_empty()) {
                out.insert("status".into(), json!(tone));
            }
            // Who holds the work shows in the list, so a lane needs no detail read.
            if let Some(assignee) = item["assignee"].as_str() {
                out.insert("assignee".into(), json!(assignee));
            }
            if item["present"] == false {
                out.insert("present".into(), json!(false));
            }
        }
    }
    Value::Object(out)
}

/// A list reply with compact items. Empty envelope keys go; `items` stays.
pub fn list(mut reply: Value, fields: Option<&[String]>) -> Value {
    let items: Vec<Value> = reply["items"]
        .as_array()
        .map(|items| items.iter().map(|i| list_item(i, fields)).collect())
        .unwrap_or_default();
    reply["items"] = Value::Array(vec![]);
    strip_empty(&mut reply);
    reply["items"] = Value::Array(items);
    reply
}

/// One page of `entries` from the offset in `cursor`: items, next_cursor and total.
pub fn page(entries: Vec<Value>, cursor: Option<&str>) -> Result<Value> {
    page_of(entries, cursor, PAGE)
}

/// `page` with `size` entries in a page, such as the `limit` of a comment page.
pub fn page_of(entries: Vec<Value>, cursor: Option<&str>, size: usize) -> Result<Value> {
    let start = match cursor {
        Some(c) => c
            .parse::<usize>()
            .map_err(|_| anyhow::anyhow!("invalid cursor"))?,
        None => 0,
    };
    let total = entries.len();
    let items: Vec<Value> = entries.into_iter().skip(start).take(size).collect();
    let mut out = json!({"items": items, "total": total});
    if start + size < total {
        out["next_cursor"] = json!((start + size).to_string());
    }
    Ok(out)
}

fn empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

fn strip_with(value: &mut Value, authored: &[&str]) {
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                if !authored.contains(&key.as_str()) {
                    strip_with(v, authored);
                }
            }
            map.retain(|key, v| {
                authored.contains(&key.as_str()) || (key != "item_id" && !empty(v))
            });
        }
        Value::Array(items) => items.iter_mut().for_each(|v| strip_with(v, authored)),
        _ => {}
    }
}

/// Remove empty keys outside `AUTHORED_V1` (preserving authored `data` and `command` for v1).
pub fn strip_empty(value: &mut Value) {
    strip_with(value, &AUTHORED_V1);
}

/// Remove empty keys including inside `data` (`contract_revision: 2`).
pub fn strip_empty_v2(value: &mut Value) {
    strip_with(value, &AUTHORED_V2);
}

/// Agents see the title limit of a type as `title_max_length`; the stored name stays.
pub fn rename_title_length(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(length) = map.remove("title_preview_length") {
                map.insert("title_max_length".into(), length);
            }
            map.values_mut().for_each(rename_title_length);
        }
        Value::Array(items) => items.iter_mut().for_each(rename_title_length),
        _ => {}
    }
}

/// A non-list reply without empty keys; a top-level `items` list stays even when empty.
pub fn strip_reply(mut reply: Value) -> Value {
    let items = reply.get("items").cloned();
    strip_empty(&mut reply);
    if let Some(Value::Array(items)) = items
        && items.is_empty()
    {
        reply["items"] = json!([]);
    }
    reply
}
