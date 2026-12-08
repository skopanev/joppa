//! Compact parameter schemas for MCP read tools. Detailed filter and field guidance lives in
//! `joppa_help` (`section: "objects"` and `section: "search"`).
use serde_json::{Value, json};

pub(super) fn str_type() -> Value {
    json!({"type":"string"})
}

pub(super) fn int_type() -> Value {
    json!({"type":"integer"})
}

pub(super) fn bool_type() -> Value {
    json!({"type":"boolean"})
}

pub(super) fn arr_type() -> Value {
    json!({"type":"array"})
}

pub(super) fn obj_type() -> Value {
    json!({"type":"object"})
}

fn str_or_arr() -> Value {
    json!({"type":["string","array"]})
}

fn obj_or_arr() -> Value {
    json!({"type":["object","array"]})
}

/// Shared node filters accepted by `joppa_objects` and `joppa_search` (`src/node_filter.rs`).
fn node_filters(mut schema: Value, with_status_tones: bool) -> Value {
    let status = if with_status_tones {
        json!({"type":["string","array"],"description":"red|purple|yellow|orange|blue|green"})
    } else {
        str_or_arr()
    };
    let filters = json!({
        "parent": str_or_arr(),
        "depth": int_type(),
        "kind": str_or_arr(),
        "status": status,
        "owner": str_or_arr(),
        "assignee": str_or_arr(),
        "data": obj_type(),
        "data_any": obj_type(),
        "data_all": obj_type(),
        "data_none": obj_type(),
        "changed": obj_type(),
        "empty": arr_type(),
        "filled": arr_type(),
        "has_child": obj_or_arr(),
        "no_child": obj_or_arr(),
        "has_parent": obj_or_arr(),
        "no_parent": obj_or_arr(),
    });
    for (name, value) in filters.as_object().into_iter().flatten() {
        schema[name] = value.clone();
    }
    schema
}

/// Parameters of `joppa_objects` (kept under 1600 JSON chars total).
pub(super) fn objects() -> Value {
    node_filters(
        json!({
            "workspace": str_type(),
            "address": str_type(),
            "fields": {"type":"array","description":"title,revision,body,status"},
            "limit": int_type(),
            "cursor": str_type(),
            "revision": int_type(),
            "history": bool_type(),
            "comments_cursor": str_type(),
            "note_status": {"type":"string","enum":["unprocessed","processed"]},
            "related_to": str_type(),
            "relations_of": str_type(),
            "direction": {"type":"string","enum":["outgoing","incoming"]},
            "relation": str_type(),
            "in_relation": str_type(),
            "count": bool_type(),
            "group_by": arr_type(),
            "not_data": obj_type(),
            "has_tests": bool_type(),
            "comment_prefix": str_type(),
            "blocked": bool_type(),
            "order": str_or_arr(),
            "tiers": arr_type(),
            "all_versions": bool_type(),
        }),
        false,
    )
}

/// Parameters of `joppa_search`.
pub(super) fn search() -> Value {
    node_filters(
        json!({
            "workspace": str_type(),
            "query": str_type(),
            "similar_to": str_type(),
            "min_score": {"type":"number","minimum":0,"maximum":1},
            "limit": {"type":"integer","minimum":1,"maximum":25},
            "cursor": str_type(),
            "all_versions": bool_type(),
            "all_workspaces": bool_type(),
            "fields": {"type":"array","description":"title,excerpt,revision,status"},
        }),
        true,
    )
}

/// Refuse an argument outside `inputSchema.properties` of `name`. Known removed or server-owned
/// keys pass through so their dedicated error messages stay intact.
pub(super) fn check_arguments(name: &str, a: &Value) -> anyhow::Result<()> {
    let Some(tool) = super::tools::list()
        .into_iter()
        .find(|t| t["name"].as_str() == Some(name))
    else {
        return Ok(());
    };
    let map = match a {
        Value::Null => return Ok(()),
        Value::Object(map) => map,
        _ => anyhow::bail!("arguments must be a JSON object"),
    };
    let props = tool["inputSchema"]["properties"].as_object();
    for key in map.keys() {
        let custom = matches!(key.as_str(), "actor" | "at")
            || matches!(
                (name, key.as_str()),
                ("joppa_objects", "work_filter" | "links_of" | "ready") | ("joppa_search", "ready")
            );
        if !custom && !props.is_some_and(|p| p.contains_key(key)) {
            anyhow::bail!("unknown argument `{key}`");
        }
    }
    Ok(())
}
