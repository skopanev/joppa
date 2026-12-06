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

/// joppa_search: one page of the ranked results, 10 by default. A hit gives no public ID,
/// no `req` on a requirement, and its `workspace` only when the search reads several.
pub async fn search(
    pool: &Pool,
    actor: &str,
    a: &Value,
    embedder: Option<&joppa::embeddings::Embedder>,
) -> anyhow::Result<Value> {
    let resolved;
    let a = if a["workspace"].as_str().is_some_and(|w| !w.is_empty()) {
        resolved = super::reads::with_addresses(pool, actor, a, &["parent"]).await?;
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
        limit(a, 5)? as i64,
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

/// The largest page of a History read.
const HISTORY_MAX: usize = 100;

/// joppa_history: the History read with a clamped page size, 25 by default and 100 at most.
pub fn history_args(a: &Value) -> anyhow::Result<Value> {
    let mut args = a.clone();
    args["limit"] = json!(limit_to(a, rc::PAGE, HISTORY_MAX)?);
    Ok(args)
}

const RECORD_CURSOR_ERR: &str = "invalid record cursor, start again without cursor";

/// joppa_record_results: when `cursor` is sent, bind in read-only mode so later pages of
/// `unbound` add no duplicate report or journal entry.
pub async fn record_results(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    a: &Value,
) -> anyhow::Result<Value> {
    let offset = match &a["cursor"] {
        Value::Null => None,
        v => {
            let s = v.as_str().context("cursor must be a string")?;
            let n: usize = s
                .parse()
                .ok()
                .filter(|&n| n >= 1)
                .context(RECORD_CURSOR_ERR)?;
            Some(n)
        }
    };
    let mut run_args = a.clone();
    if let Some(map) = run_args.as_object_mut() {
        map.remove("cursor");
    }
    if offset.is_some() {
        run_args["dry_run"] = json!(true);
    }
    let mut reply = store::record_results(pool, workspace, actor, &run_args).await?;
    if let Some(off) = offset {
        let total = reply["unbound"].as_array().map_or(0, Vec::len);
        ensure!(off < total, "{RECORD_CURSOR_ERR}");
        if a["dry_run"] != true
            && let Some(map) = reply.as_object_mut()
        {
            map.remove("dry_run");
            map.remove("bound");
        }
    }
    Ok(reply)
}
