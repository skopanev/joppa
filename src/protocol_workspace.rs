//! The workspace of an MCP call that omits it: the workspace of a write key, the workspace of
//! a public item ID, else the one workspace that the caller reads. A caller with more
//! workspaces gets their IDs to choose from.
use deadpool_postgres::Pool;
use joppa::store;
use serde_json::{Value, json};

/// The tools that read or write one workspace.
const TOOLS: [&str; 11] = [
    "joppa_objects",
    "joppa_search",
    "joppa_tree",
    "joppa_attach",
    "joppa_attachments",
    "joppa_record_results",
    "joppa_history",
    "joppa_history_mark",
    "joppa_command",
    "joppa_batch",
    "joppa_help",
];

/// The keys that can hold a public item ID, which names its own workspace.
const ID_KEYS: [&str; 7] = [
    "address",
    "similar_to",
    "parent",
    "target",
    "related_to",
    "relations_of",
    "under",
];

/// Extract public item IDs from string, comma-separated string, array, or `tiers[*].parent`.
pub(super) fn collect_item_ids(a: &Value, keys: &[&str]) -> Vec<String> {
    let mut ids = Vec::new();
    let push = |v: &Value, out: &mut Vec<String>| match v {
        Value::String(s) => {
            for part in s.split(',').map(str::trim) {
                if !part.is_empty() && !part.contains(':') && part != "*" {
                    out.push(part.to_owned());
                }
            }
        }
        Value::Array(arr) => {
            for s in arr.iter().filter_map(Value::as_str) {
                for part in s.split(',').map(str::trim) {
                    if !part.is_empty() && !part.contains(':') && part != "*" {
                        out.push(part.to_owned());
                    }
                }
            }
        }
        _ => {}
    };
    for key in keys {
        push(&a[*key], &mut ids);
    }
    if keys.contains(&"parent") {
        for tier in a["tiers"].as_array().into_iter().flatten() {
            push(&tier["parent"], &mut ids);
            for branch in tier["any_of"].as_array().into_iter().flatten() {
                push(&branch["parent"], &mut ids);
            }
            for clause in tier["all_of"].as_array().into_iter().flatten() {
                push(&clause["parent"], &mut ids);
                for branch in clause["any_of"].as_array().into_iter().flatten() {
                    push(&branch["parent"], &mut ids);
                }
            }
        }
    }
    ids
}

/// Resolve public item IDs inside one `Value` (`String` or `Array` of strings).
pub(super) async fn resolve_value(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    key: &str,
    value: &mut Value,
) -> anyhow::Result<()> {
    match value {
        Value::String(text) => {
            let parts: Vec<String> = text.split(',').map(|k| k.trim().to_owned()).collect();
            if parts
                .iter()
                .all(|k| k.is_empty() || k.contains(':') || k == "*")
            {
                return Ok(());
            }
            let resolved = match key {
                "address" => store::resolve_or_keep(pool, workspace, actor, &parts).await?,
                _ => store::resolve_item_ids(pool, workspace, actor, &parts).await?,
            };
            *value = json!(resolved.join(","));
        }
        Value::Array(items) => {
            let Some(parts) = items
                .iter()
                .map(|v| v.as_str().map(|s| s.trim().to_owned()))
                .collect::<Option<Vec<_>>>()
            else {
                return Ok(());
            };
            if parts
                .iter()
                .all(|k| k.is_empty() || k.contains(':') || k == "*")
            {
                return Ok(());
            }
            let resolved = store::resolve_item_ids(pool, workspace, actor, &parts).await?;
            *value = json!(resolved);
        }
        _ => {}
    }
    Ok(())
}

/// The arguments with a workspace, or None when the call has one or needs none.
pub(super) async fn with_workspace(
    pool: &Pool,
    actor: &str,
    name: &str,
    a: &Value,
) -> anyhow::Result<Option<Value>> {
    let sent = a["workspace"].as_str().is_some_and(|w| !w.is_empty());
    let none_needed = name == "joppa_help" && a["section"] != "examples";
    if sent || none_needed || !TOOLS.contains(&name) {
        return Ok(None);
    }
    let mut out = a.clone();
    if let Some(ws) = joppa::write_key::current() {
        out["workspace"] = json!(ws);
        return Ok(Some(out));
    }
    if name == "joppa_help" {
        return Ok(None);
    }
    let ids = collect_item_ids(a, &ID_KEYS);
    // A search of every workspace starts from the first of them. A similar_to search starts
    // from the workspace of its node, so it never takes the first workspace by chance.
    let all = name == "joppa_search"
        && a["all_workspaces"] == true
        && a.get("similar_to").is_none_or(Value::is_null);
    out["workspace"] = match (ids.is_empty(), all) {
        (false, _) => json!(store::item_workspace(pool, actor, &ids).await?),
        (true, all) => json!(only_workspace(pool, actor, all).await?),
    };
    Ok(Some(out))
}

/// The one workspace that `actor` reads, else a refusal that names the choices. With `first`,
/// the first of the sorted workspaces.
async fn only_workspace(pool: &Pool, actor: &str, first: bool) -> anyhow::Result<String> {
    let listed = store::list(pool, actor).await?;
    let mut ids: Vec<String> = listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w["id"].as_str().map(str::to_owned))
        .collect();
    ids.sort();
    match ids.len() {
        0 => anyhow::bail!("missing workspace"),
        _ if first => Ok(ids.remove(0)),
        1 => Ok(ids.remove(0)),
        _ => anyhow::bail!("missing workspace: choose one of {}", ids.join(", ")),
    }
}
