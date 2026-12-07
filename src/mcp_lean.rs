//! The lean MCP replies (requirement:read-contract): no echo of the request, no workspace,
//! no snapshot position and no default values. The HTTP routes keep their own shapes.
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

/// The compact JSON text of an MCP tool reply, with no byte ceiling and no indentation.
pub fn text(reply: &Value) -> anyhow::Result<String> {
    Ok(reply.to_string())
}

/// The lean reply of `tool` for the request `args` under the active `contract_revision`.
pub fn lean(tool: &str, args: &Value, reply: Value) -> Value {
    lean_for(tool, args, reply, crate::contract_revision::current())
}

/// The lean reply of `tool` for `args` at `rev`.
pub fn lean_for(tool: &str, args: &Value, mut reply: Value, rev: u32) -> Value {
    if READS.contains(&tool) {
        drop_keys(&mut reply, &["workspace", "position"]);
        for key in ["address", "relations_of", "ac", "task"] {
            drop_value(&mut reply, &["address"], &args[key]);
        }
        drop_value(&mut reply, &["target"], &args["target"]);
    }
    match tool {
        "joppa_search" => search(&mut reply, args, rev),
        "joppa_tree" => tree(&mut reply, args),
        "joppa_command" | "joppa_batch" => {
            match reply.get_mut("results").and_then(Value::as_array_mut) {
                Some(results) => results.iter_mut().for_each(|r| write(r, rev)),
                None => write(&mut reply, rev),
            }
            drop_value(&mut reply, &["replayed"], &json!(false));
        }
        "joppa_attach" => drop_value(&mut reply, &["replayed"], &json!(false)),
        // A record gives no commit and no actor, and `unbound` stays, also when it is empty.
        // A dry run keeps its commit, so the caller sees what the check read.
        "joppa_record_results" => {
            drop_value(&mut reply, &["replayed"], &json!(false));
            match reply["dry_run"] == true {
                true => drop_keys(&mut reply, &["actor"]),
                false => drop_keys(&mut reply, &["commit", "actor"]),
            }
        }
        // A mark keeps its alias and nodes, and gives no reason (ac:flg87alq).
        "joppa_history_mark" => drop_keys(&mut reply, &["reason"]),
        _ => {}
    }
    reply
}

/// The keys that a search hit gives for `fields`; the address always comes.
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

/// A search page: no index counters, and each hit names itself by its address. A hit of a
/// query has no score, a hit of similar_to keeps it. With `fields` a hit gives only its
/// address, its score and the named keys. Without them it gives no status.
fn search(reply: &mut Value, args: &Value, rev: u32) {
    drop_keys(reply, &["embedded", "indexed", "mode", "semantic_status"]);
    let fields = search_fields(args).ok().flatten();
    each(reply, "items", |item| {
        if let (Some(kind), Some(id)) = (item["kind"].as_str(), item["id"].as_str()) {
            item["address"] = json!(format!("{kind}:{id}"));
        }
        drop_keys(item, &["kind", "id"]);
        if args.get("similar_to").is_none_or(Value::is_null) {
            drop_keys(item, &["score"]);
        }
        drop_value(item, &["archived", "historical", "exact_id"], &json!(false));
        match &fields {
            Some(fields) => {
                if let Some(map) = object(item) {
                    map.retain(|key, _| {
                        ["address", "workspace", "score"].contains(&key.as_str())
                            || fields.contains(key)
                    });
                }
            }
            None if rev >= 2 => drop_keys(item, &["status", "revision"]),
            None => drop_keys(item, &["status"]),
        }
    });
}

/// The tree schema: one revision, no write header, no copy of the status rules of the types,
/// no colours and no false type flags (D2). `priorities` is the list that applies (D3). A type
/// gives no board field, no board flag of a typed field and no default title limit. The
/// workspace key shows only when the request named an alias.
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

/// One write result: `rev == 1` keeps `{command: {op}, object}`; `rev >= 2` stays flat.
fn write(result: &mut Value, rev: u32) {
    if rev == 1 {
        let saved = &result["object"];
        if saved["address"].is_string() && saved["revision"].is_number() {
            result["command"] = json!({"op": result["command"]["op"]});
        }
        drop_value(result, &["replayed"], &json!(false));
        return;
    }
    drop_keys(result, &["command"]);
    drop_value(result, &["object"], &Value::Null);
    drop_value(result, &["replayed"], &json!(false));
}

#[cfg(test)]
mod reply_ceiling {
    use super::*;

    #[test]
    fn large_list_and_object_replies_serialize_in_full_compact_json() {
        let big = "x".repeat(300_000);
        for reply in [json!({"items": [&big]}), json!({"data": {"body": &big}})] {
            let encoded = text(&reply).unwrap();
            assert!(encoded.len() > 300_000 && !encoded.contains('\n'));
        }
    }

    // ac:flg87alq, ac:read-mcp-echoes
    #[test]
    fn a_record_and_a_mark_reply_echo_no_commit_actor_or_reason() {
        let record = json!({"record":7,"commit":"a".repeat(40),"tests":1,"replayed":false,
            "actor":"bot","position":12,"unbound":[]});
        let reply = lean("joppa_record_results", &json!({}), record);
        let lean_record = json!({"record":7,"tests":1,"position":12,"unbound":[]});
        assert_eq!(reply, lean_record);
        let retry = json!({"record":7,"commit":"a","tests":1,"replayed":true,"actor":"bot",
            "position":13,"unbound":[]});
        let reply = lean("joppa_record_results", &json!({}), retry);
        let replayed = json!({"record":7,"tests":1,"replayed":true,"position":13,"unbound":[]});
        assert_eq!(reply, replayed);
        let mark = json!({"position":5,"status":"processed","actor":"bot","at":"t",
            "reason":"Read","nodes":["task:t"],"alias":"p5"});
        let reply = lean("joppa_history_mark", &json!({"reason":"Read"}), mark);
        let kept = json!({"position":5,"status":"processed","actor":"bot","at":"t",
            "nodes":["task:t"],"alias":"p5"});
        assert_eq!(reply, kept);
    }
}
