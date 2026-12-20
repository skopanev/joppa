//! The MCP reply shapes (requirement:read-contract): one copy of each fact, and no echo of
//! the request arguments. The HTTP routes keep their own shapes.
use serde_json::{Value, json};

fn remove(value: &mut Value, keys: &[&str]) {
    if let Some(map) = value.as_object_mut() {
        for key in keys {
            map.remove(*key);
        }
    }
}

/// joppa_command and joppa_batch under the active `contract_revision`.
pub fn write(reply: Value) -> Value {
    write_for(reply, crate::contract_revision::current())
}

/// joppa_command and joppa_batch at `rev` (`1` = legacy receipt, `2` = flat thin receipt).
pub fn write_for(mut reply: Value, rev: u32) -> Value {
    remove(&mut reply, &["summary", "system_ids"]);
    match reply.get_mut("results").and_then(Value::as_array_mut) {
        Some(results) => results.iter_mut().for_each(|r| operation(r, rev)),
        None => operation(&mut reply, rev),
    }
    reply
}

fn operation(result: &mut Value, rev: u32) {
    remove(result, &["system_ids"]);
    if rev == 1 {
        remove(result, &["v2_object", "v2_address"]);
        let command = &result["command"];
        match command["op"].as_str() {
            Some("set_tree_schema") => {
                if let Some(revision) = command["revision"].as_u64() {
                    result["command"] = json!({"op":"set_tree_schema","revision":revision});
                    result["schema_revision"] = json!(revision + 1);
                }
            }
            Some("note") => {
                result["command"] =
                    json!({"op":"note","target":command["target"],"id":command["id"]});
            }
            Some("set_remote_links") => remove(&mut result["command"], &["links"]),
            _ => {}
        }
        return;
    }
    let mut out = serde_json::Map::new();
    if !result["position"].is_null() {
        out.insert("position".into(), result["position"].clone());
    }
    if result["replayed"] == true {
        out.insert("replayed".into(), json!(true));
    }
    let command = &result["command"];
    if result["object"]["address"].is_string() && result["object"]["revision"].is_number() {
        out.insert("address".into(), result["object"]["address"].clone());
        out.insert("revision".into(), result["object"]["revision"].clone());
        if let Some(reset) = result["object"].get("reset").filter(|v| !v.is_null()) {
            out.insert("reset".into(), reset.clone());
        }
    } else if result["v2_object"]["address"].is_string() {
        out.insert("address".into(), result["v2_object"]["address"].clone());
        out.insert("revision".into(), result["v2_object"]["revision"].clone());
    } else if matches!(
        command["op"].as_str(),
        Some("archive_object" | "restore_object")
    ) {
        if let (Some(target), Some(r)) = (command["target"].as_str(), command["revision"].as_u64())
        {
            out.insert("address".into(), json!(target));
            out.insert("revision".into(), json!(r + 1));
        }
    } else if command["op"] == "set_tree_schema" || result["schema_revision"].is_number() {
        let srev = result["schema_revision"]
            .as_u64()
            .or_else(|| command["revision"].as_u64().map(|r| r + 1));
        if let Some(srev) = srev {
            out.insert("schema_revision".into(), json!(srev));
        }
    } else if let Some(addr) = result["v2_address"]
        .as_str()
        .or_else(|| command["target"].as_str())
    {
        out.insert("address".into(), json!(addr));
    }
    *result = Value::Object(out);
}

/// joppa_history: no echo of open, order, after and limit. An entry gives its own change;
/// the current status of an object comes from joppa_objects. An entry has no kind, no change
/// equal to its op and its times in whole seconds (ac:jkvdy2jl). Under open: true an entry
/// gives no status: each one is open.
pub fn history(mut reply: Value) -> Value {
    let open = reply["open"] == true;
    remove(&mut reply, &["open", "order", "after", "limit"]);
    for item in reply
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        remove(item, &["signal", "kind"]);
        if item["change"] == item["op"] {
            remove(item, &["change"]);
        }
        if open {
            remove(item, &["status"]);
        }
        whole_seconds(item.get_mut("at"));
        whole_seconds(item.get_mut("processed").and_then(|p| p.get_mut("at")));
    }
    reply
}

/// A time text such as `2026-11-12 10:11:12.123456+00` without its fraction of a second.
fn whole_seconds(at: Option<&mut Value>) {
    let Some(at) = at else { return };
    if let Some((head, rest)) = at.as_str().and_then(|t| t.split_once('.')) {
        let zone = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        *at = json!(format!("{head}{zone}"));
    }
}

/// joppa_search: no echo of the flags. `workspaces` shows only when the search reads all
/// workspaces of the caller.
pub fn search(mut reply: Value, all_workspaces: bool) -> Value {
    remove(&mut reply, &["all_versions", "all_workspaces"]);
    if !all_workspaces {
        remove(&mut reply, &["workspaces"]);
    }
    reply
}

/// The keys of a relations_of item that `fields` names; the address always comes.
pub const LINK_FIELDS: [&str; 7] = [
    "title",
    "kind",
    "relation",
    "direction",
    "when",
    "revision",
    "present",
];

/// Refuse a relations_of `fields` entry outside LINK_FIELDS.
pub fn link_fields(fields: &[String]) -> anyhow::Result<()> {
    if let Some(field) = fields.iter().find(|f| !LINK_FIELDS.contains(&f.as_str())) {
        anyhow::bail!(
            "unknown field {field}; relations_of takes title, kind, relation, direction, when, revision and present"
        );
    }
    Ok(())
}

/// relations_of: no echo of the filters. An item gives its direction, relation and kind only
/// when the request did not filter on them, and no `present: true` (ac:hed5l9dd). With
/// `fields` an item gives its address and the named keys.
pub fn links(mut reply: Value, args: &Value) -> Value {
    remove(&mut reply, &["direction", "relation", "kind"]);
    let filters = ["direction", "relation", "kind"];
    let fields: Option<Vec<&str>> = args["fields"]
        .as_array()
        .map(|f| f.iter().filter_map(Value::as_str).collect());
    for item in reply
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(map) = item.as_object_mut() {
            for filter in filters {
                if args.get(filter).is_some_and(Value::is_string) {
                    map.remove(filter);
                }
            }
            if map.get("present") == Some(&json!(true)) {
                map.remove("present");
            }
            if let Some(fields) = &fields {
                map.retain(|key, _| key == "address" || fields.contains(&key.as_str()));
            }
        }
    }
    reply
}

#[cfg(test)]
#[path = "mcp_shapes_tests.rs"]
mod tests;
