//! One page shape for the MCP list reads (requirement:read-contract): at most 25 items,
//! `{items, total, next_cursor}`, and `cursor` for the next page. A larger `limit` is
//! clamped to 25, never refused. The HTTP routes keep their own page sizes.
use anyhow::{Context, ensure};
use deadpool_postgres::Pool;
use joppa::{read_compact as rc, store};
use serde_json::{Value, json};

/// The page size of a list, from `limit`: `default` without it, at most rc::PAGE.
pub fn limit(a: &Value, default: usize) -> anyhow::Result<usize> {
    limit_to(a, default, rc::PAGE)
}

/// The page size of `a`: `default` without one, at most `max`.
fn limit_to(a: &Value, default: usize, max: usize) -> anyhow::Result<usize> {
    let Some(value) = a.get("limit").filter(|v| !v.is_null()) else {
        return Ok(default);
    };
    let n = value.as_u64().context("limit must be a whole number")?;
    ensure!(n >= 1, "limit must be at least 1");
    Ok((n as usize).min(max))
}

/// joppa_list: the workspaces that the actor can read, in pages of 25, as {id, title} and
/// `hidden: true` for a workspace that the actor hides (ac:ka04rg1y).
pub async fn list(pool: &Pool, actor: &str, a: &Value) -> anyhow::Result<Value> {
    let start = match a["cursor"].as_str() {
        Some(c) => c
            .parse::<usize>()
            .map_err(|_| anyhow::anyhow!("invalid cursor"))?,
        None => 0,
    };
    store::list_page(pool, actor, start, rc::PAGE).await
}

/// joppa_search: one page of the ranked results, 10 by default, or with similar_to one page
/// of the nearest live nodes, 25 by default. A hit gives no public ID,
/// no `req` on a requirement, and its `workspace` only when the search reads several.
pub async fn search(
    pool: &Pool,
    actor: &str,
    a: &Value,
    embedder: Option<&joppa::embeddings::Embedder>,
) -> anyhow::Result<Value> {
    let resolved;
    let a = if a["workspace"].as_str().is_some_and(|w| !w.is_empty()) {
        resolved = super::reads::with_addresses(pool, actor, a, &["parent", "similar_to"]).await?;
        &resolved
    } else {
        a
    };
    let text = |k: &str| a[k].as_str().with_context(|| format!("missing {k}"));
    // The node filters, in the same form as joppa_objects.
    let filter = joppa::node_filter::NodeFilter::parse(a)?;
    let flag = |name: &str| match a.get(name) {
        Some(v) => v
            .as_bool()
            .with_context(|| format!("{name} must be a boolean")),
        None => Ok(false),
    };
    let offset = match a["cursor"].as_str() {
        Some(c) => c.parse().map_err(|_| anyhow::anyhow!("invalid cursor"))?,
        None => 0,
    };
    // A fields entry outside the hit keys is refused before the search runs.
    joppa::mcp_lean::search_fields(a)?;
    if similar_mode(a)? {
        let target = text("similar_to")?;
        let min_score = match a.get("min_score").filter(|v| !v.is_null()) {
            Some(v) => v
                .as_f64()
                .context("min_score must be a number from 0 to 1")?,
            None => 0.0,
        };
        let all = flag("all_workspaces")?;
        let page = (limit(a, rc::PAGE)? as i64, offset, min_score, all);
        let workspace = text("workspace")?;
        let mut reply =
            store::search::similar(pool, actor, workspace, target, &filter, page, embedder).await?;
        // Without fields a hit gives its title. The kind and the ID become the address.
        let named = joppa::mcp_lean::search_fields(a)?.unwrap_or_else(|| vec!["title".into()]);
        for item in reply["items"].as_array_mut().into_iter().flatten() {
            if let Some(map) = item.as_object_mut() {
                map.retain(|key, _| {
                    ["kind", "id", "score"].contains(&key.as_str())
                        || (key == "workspace" && all)
                        || named.contains(key)
                });
            }
        }
        return Ok(reply);
    }
    let flags = store::search::Flags {
        all_versions: flag("all_versions")?,
        all_workspaces: flag("all_workspaces")?,
        offset,
        lean: true,
    };
    let mut reply = store::search::find_with(
        pool,
        actor,
        text("workspace")?,
        text("query")?,
        &filter,
        limit(a, 10)? as i64,
        embedder,
        flags,
    )
    .await?;
    for item in reply["items"].as_array_mut().into_iter().flatten() {
        let Some(map) = item.as_object_mut() else {
            continue;
        };
        map.remove("system_id");
        if map.get("kind").and_then(Value::as_str) == Some("requirement") {
            map.remove("req");
        }
        if !flags.all_workspaces {
            map.remove("workspace");
        }
    }
    Ok(reply)
}

/// True for a search by likeness (similar_to), false for a search by words (query). Refuse
/// both modes, neither mode, min_score without similar_to, and similar_to with all_versions.
pub fn similar_mode(a: &Value) -> anyhow::Result<bool> {
    let set = |k: &str| a.get(k).is_some_and(|v| !v.is_null());
    let (query, similar) = (set("query"), set("similar_to"));
    ensure!(!(query && similar), "send query or similar_to, not both");
    ensure!(query || similar, "send query or similar_to");
    ensure!(!set("min_score") || similar, "min_score needs similar_to");
    ensure!(
        !similar || a["all_versions"] != true,
        "similar_to reads live nodes only: remove all_versions"
    );
    Ok(similar)
}

/// The largest page of a History read.
const HISTORY_MAX: usize = 100;

/// joppa_history: the History read with a clamped page size, 25 by default and 100 at most.
pub fn history_args(a: &Value) -> anyhow::Result<Value> {
    let mut args = a.clone();
    args["limit"] = json!(limit_to(a, rc::PAGE, HISTORY_MAX)?);
    Ok(args)
}
