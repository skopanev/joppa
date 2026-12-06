//! The lean MCP replies (requirement:read-contract and requirement:pzmhl4nq): no echo of the
//! request, no workspace, no snapshot position, no default values, and at most 8192 bytes.
pub use crate::mcp_budget::REPLY_MAX;
use crate::mcp_budget::{REFUSAL, compact_batch, pack_array, page_record, wire_fits};
use serde_json::{Map, Value, json};

/// The tools whose replies give no workspace, no position and no echo of the address.
const READS: [&str; 6] = [
    "joppa_objects",
    "joppa_search",
    "joppa_history",
    "joppa_tree",
    "joppa_attach",
    "joppa_attachments",
];

fn object(value: &mut Value) -> Option<&mut Map<String, Value>> {
    value.as_object_mut()
}

/// Remove each of `keys` whose value is `same`.
fn drop_value(value: &mut Value, keys: &[&str], same: &Value) {
    if let Some(map) = object(value) {
        map.retain(|key, v| !(keys.contains(&key.as_str()) && v == same));
    }
}

fn drop_keys(value: &mut Value, keys: &[&str]) {
    if let Some(map) = object(value) {
        map.retain(|key, _| !keys.contains(&key.as_str()));
    }
}

/// Each item of the list at `key`.
fn each(value: &mut Value, key: &str, mut f: impl FnMut(&mut Value)) {
    if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
        items.iter_mut().for_each(&mut f);
    }
}

/// The text of a tool reply. Every MCP tool reply above REPLY_MAX (8192 bytes) is refused.
pub fn text(reply: &Value) -> anyhow::Result<String> {
    let text = reply.to_string();
    anyhow::ensure!(text.len() <= REPLY_MAX, "{REFUSAL}");
    Ok(text)
}

/// The lean reply of `tool` for the request `args`.
pub fn lean(tool: &str, args: &Value, mut reply: Value) -> Value {
    if READS.contains(&tool) {
        drop_keys(&mut reply, &["workspace", "position"]);
        for key in ["address", "relations_of", "ac", "task"] {
            drop_value(&mut reply, &["address"], &args[key]);
        }
        drop_value(&mut reply, &["target"], &args["target"]);
    }
    match tool {
        "joppa_search" => {
            search(&mut reply, args);
            let offset = args["cursor"]
                .as_str()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            reply = pack_array(reply, "items", |i| (offset + i + 1).to_string());
        }
        "joppa_history" => {
            let positions: Vec<i64> = reply["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| i["position"].as_i64().unwrap_or(0))
                .collect();
            reply = pack_array(reply, "items", |i| format!("h{}", positions[i]));
        }
        "joppa_attachments" => {
            let ids: Vec<String> = reply["files"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| f["id"].as_str().unwrap_or_default().to_owned())
                .collect();
            reply = pack_array(reply, "files", |i| ids[i].clone());
        }
        "joppa_list" => {
            let start = args["cursor"]
                .as_str()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            reply = pack_array(reply, "items", |i| (start + i + 1).to_string());
        }
        "joppa_tree" => tree(&mut reply, args),
        "joppa_command" | "joppa_batch" => {
            match reply.get_mut("results").and_then(Value::as_array_mut) {
                Some(results) => results.iter_mut().for_each(write),
                None => write(&mut reply),
            }
            drop_value(&mut reply, &["replayed"], &json!(false));
            if tool == "joppa_batch" && !wire_fits(&reply) {
                compact_batch(&mut reply);
            }
        }
        "joppa_attach" => drop_value(&mut reply, &["replayed"], &json!(false)),
        "joppa_record_results" => {
            drop_value(&mut reply, &["replayed"], &json!(false));
            match reply["dry_run"] == true {
                true => drop_keys(&mut reply, &["actor"]),
                false => drop_keys(&mut reply, &["commit", "actor"]),
            }
            let offset = args["cursor"]
                .as_str()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            page_record(&mut reply, offset);
        }
        "joppa_history_mark" => drop_keys(&mut reply, &["reason"]),
        _ => {}
    }
    reply
}

/// The keys that a search hit gives for `fields`. The address always comes.
pub const SEARCH_FIELDS: [&str; 4] = ["title", "excerpt", "revision", "status"];

/// Refuse a search `fields` entry outside SEARCH_FIELDS, before the search runs.
pub fn search_fields(args: &Value) -> anyhow::Result<Option<Vec<String>>> {
    let Some(fields) = crate::read_shapes::fields_argument(&args["fields"])? else {
        return Ok(None);
    };
    if let Some(field) = fields.iter().find(|f| !SEARCH_FIELDS.contains(&f.as_str())) {
        anyhow::bail!(
            "unknown search field {field}; search takes title, excerpt, revision and status"
        );
    }
    Ok(Some(fields))
}

fn search(reply: &mut Value, args: &Value) {
    drop_keys(reply, &["embedded", "indexed", "mode", "semantic_status"]);
    let fields = search_fields(args).ok().flatten();
    each(reply, "items", |item| {
        if let (Some(kind), Some(id)) = (item["kind"].as_str(), item["id"].as_str()) {
            item["address"] = json!(format!("{kind}:{id}"));
        }
        drop_keys(item, &["kind", "id", "score"]);
        drop_value(item, &["archived", "historical", "exact_id"], &json!(false));
        match &fields {
            Some(fields) => {
                if let Some(map) = object(item) {
                    map.retain(|key, _| {
                        ["address", "workspace"].contains(&key.as_str()) || fields.contains(key)
                    });
                }
            }
            None => drop_keys(item, &["status"]),
        }
    });
}

fn tree(reply: &mut Value, args: &Value) {
    drop_keys(reply, &["current_revision"]);
    drop_value(reply, &["workspace_key"], &args["workspace"]);
    let Some(schema) = reply.get_mut("schema") else {
        return;
    };
    drop_keys(
        schema,
        &["actor", "at", "position", "reason", "status_rules"],
    );
    drop_keys(schema, &["status_colors", "statuses"]);
    if let Some(map) = object(schema)
        && let Some(levels) = map.remove("priority_levels")
    {
        map.insert("priorities".into(), levels);
    }
    let default_title = json!(crate::objects::TITLE_LENGTH_DEFAULT);
    if let Some(types) = schema.get_mut("types").and_then(Value::as_object_mut) {
        for kind in types.values_mut() {
            drop_value(kind, &["inbox", "root"], &json!(false));
            drop_keys(kind, &crate::schema_nodes::UI_FIELDS);
            let fields = kind.get_mut("fields").and_then(Value::as_object_mut);
            fields
                .into_iter()
                .flatten()
                .for_each(|(_, f)| drop_keys(f, &["board"]));
            let title = ["title_max_length", "title_preview_length"];
            drop_value(kind, &title, &default_title);
        }
    }
}

fn write(result: &mut Value) {
    let saved = &result["object"];
    if saved["address"].is_string() && saved["revision"].is_number() {
        result["command"] = json!({"op": result["command"]["op"]});
    }
    drop_value(result, &["replayed"], &json!(false));
}

#[cfg(test)]
#[path = "mcp_lean_tests.rs"]
mod reply_ceiling;
