//! The compact MCP read of joppa_objects (requirement:read-contract).
use anyhow::Context;
use deadpool_postgres::Pool;
use joppa::{read_compact as rc, read_shapes, store};
use serde_json::{Value, json};

pub async fn compact(pool: &Pool, actor: &str, _name: &str, a: &Value) -> anyhow::Result<Value> {
    let keys = ["address", "parent", "related_to", "relations_of"];
    let resolved = with_addresses(pool, actor, a, &keys).await?;
    let mut reply = objects(pool, actor, &resolved).await?;
    // A read of one object by its public item ID names the address that it resolved.
    let address = &resolved["address"];
    if a["address"] != *address && reply.get("items").is_none() && reply.is_object() {
        reply["address"] = address.clone();
    }
    Ok(reply)
}

/// The request with each public item ID in `keys`, also in a list separated by commas,
/// replaced by the address of its object. A request without a workspace reads the workspace
/// of its public item IDs.
pub(super) async fn with_addresses(
    pool: &Pool,
    actor: &str,
    a: &Value,
    keys: &[&str],
) -> anyhow::Result<Value> {
    let mut a = a.clone();
    if a["workspace"].as_str().is_none_or(str::is_empty) {
        if let Some(ws) = joppa::write_key::current() {
            a["workspace"] = json!(ws);
        } else {
            let ids = super::workspace::collect_item_ids(&a, keys);
            anyhow::ensure!(!ids.is_empty(), "missing workspace");
            a["workspace"] = json!(store::item_workspace(pool, actor, &ids).await?);
        }
    }
    let workspace = a["workspace"]
        .as_str()
        .context("missing workspace")?
        .to_owned();
    let workspace = workspace.as_str();
    for key in keys {
        if let Some(val) = a.get_mut(*key) {
            super::workspace::resolve_value(pool, workspace, actor, key, val).await?;
        }
    }
    if keys.contains(&"parent")
        && let Some(tiers) = a.get_mut("tiers").and_then(Value::as_array_mut)
    {
        for tier in tiers {
            resolve_tier_parents(pool, workspace, actor, tier).await?;
        }
    }
    Ok(a)
}

async fn resolve_tier_parents(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    node: &mut Value,
) -> anyhow::Result<()> {
    if let Some(val) = node.get_mut("parent") {
        super::workspace::resolve_value(pool, workspace, actor, "parent", val).await?;
    }
    for key in ["any_of", "all_of"] {
        if let Some(items) = node.get_mut(key).and_then(Value::as_array_mut) {
            for item in items {
                Box::pin(resolve_tier_parents(pool, workspace, actor, item)).await?;
            }
        }
    }
    Ok(())
}

fn number(a: &Value, key: &str) -> anyhow::Result<Option<u64>> {
    a.get(key)
        .map(|v| v.as_u64().with_context(|| format!("invalid {key}")))
        .transpose()
}

fn flag(a: &Value, key: &str) -> anyhow::Result<bool> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => anyhow::bail!("{key} must be a boolean"),
    }
}

async fn objects(pool: &Pool, actor: &str, a: &Value) -> anyhow::Result<Value> {
    let workspace = a["workspace"].as_str().context("missing workspace")?;
    let all_versions = flag(a, "all_versions")?;
    // The order of a list (dependency_order.rs). Any other read refuses it.
    let order = joppa::dependency_order::from_args(a)?;
    // count and group_by count the nodes of the list (src/node_counts.rs).
    let sent = a.as_object().into_iter().flatten();
    let sent = sent.filter(|(_, v)| !v.is_null()).map(|(k, _)| k.as_str());
    if let Some(aggregate) = joppa::node_counts::Aggregate::parse(a, sent)? {
        anyhow::ensure!(a["work_filter"].is_null(), joppa::removed_ops::WORK_FILTER);
        let filter = joppa::node_filter::NodeFilter::parse(a)?;
        let fut = store::count_objects(pool, workspace, actor, &filter, &aggregate, all_versions);
        return Box::pin(fut).await;
    }
    let fields = read_shapes::fields_argument(&a["fields"])?;
    let revision = number(a, "revision")?
        .map(u32::try_from)
        .transpose()
        .context("invalid object revision")?;
    let asked = number(a, "limit")?.map(|n| n as usize);
    let limit = asked.map_or(rc::PAGE, |n| n.min(rc::PAGE));
    // A list with fields takes up to 100 items; the 256 KB ceiling still holds.
    let list_limit = match fields {
        Some(_) => asked.map_or(rc::PAGE, |n| n.min(rc::FIELDS_PAGE)),
        None => limit,
    };
    anyhow::ensure!(a["links_of"].is_null(), joppa::removed_ops::LINKS_OF);
    if let Some(key) = a.get("in_relation").filter(|v| !v.is_null()) {
        let key = key.as_str().context("in_relation must be a string")?;
        return members::read(pool, workspace, actor, a, key, fields, all_versions).await;
    }
    if let Some(address) = a["relations_of"].as_str() {
        if let Some(fields) = &fields {
            joppa::mcp_shapes::link_fields(fields)?;
        }
        let filter = |name: &str| -> anyhow::Result<Option<&str>> {
            match a.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_str()
                    .map(Some)
                    .with_context(|| format!("{name} must be a string")),
            }
        };
        let reply = store::link_page_with(
            pool,
            workspace,
            actor,
            address,
            filter("direction")?,
            filter("relation")?,
            filter("kind")?,
            limit,
            a["cursor"].as_str(),
            all_versions,
        )
        .await?;
        let reply = joppa::mcp_shapes::links(reply, a);
        return Ok(rc::strip_reply(reply));
    }
    anyhow::ensure!(a["work_filter"].is_null(), joppa::removed_ops::WORK_FILTER);
    // The node filters: parent with depth, kind, status, owner, assignee and data.
    let filter = joppa::node_filter::NodeFilter::parse(a)?;
    let inbox =
        a["address"].is_null() && inbox_kind(pool, workspace, actor, filter.one_kind()).await?;
    let plain = a["address"].is_null()
        && fields.is_none()
        && a["related_to"].is_null()
        && a["note_status"].is_null()
        && !inbox
        && order.is_none()
        && filter.tiers.is_none();
    if plain {
        let cur = a["cursor"].as_str();
        let fut = store::compact_list(pool, workspace, actor, &filter, limit, cur, all_versions);
        return Box::pin(fut).await;
    }
    let history = flag(a, "history")?;
    let scope = |address| store::ObjectScope {
        address,
        filter: filter.clone(),
        revision,
        history,
        limit: list_limit,
        // The cursor of a history read pages the revision headers here.
        cursor: a["cursor"].as_str().filter(|_| !history),
        note_status: a["note_status"].as_str(),
        related_to: a["related_to"].as_str(),
        data: fields.as_deref().is_some_and(rc::needs_data),
        all_versions,
        order: order.clone(),
    };
    if let Some(addresses) = address::addresses(&a["address"])? {
        return address::read(
            pool,
            workspace,
            actor,
            a,
            &addresses,
            fields.as_deref(),
            scope,
        )
        .await;
    }
    let needs = rc::list_needs(fields.as_deref());
    let mut reply = store::read_objects_with(pool, workspace, actor, &scope(None), needs).await?;
    // A list in address order gives the bare address of its last item as the cursor,
    // as a plain list does, so one sweep may mix plain pages and pages with fields.
    if !inbox
        && let Some((p, address)) = reply["next_cursor"]
            .as_str()
            .and_then(|c| c.split_once(':'))
        && p.parse::<i64>().is_ok()
        && !address.starts_with('@')
    {
        reply["next_cursor"] = json!(address);
    }
    if let Some(fields) = &fields {
        let items = reply["items"].as_array().into_iter().flatten();
        let data: Vec<&Value> = items.map(|item| &item["data"]).collect();
        check(fields, false, &data)?;
    }
    Ok(rc::list(reply, fields.as_deref()))
}

#[path = "protocol_reads_address.rs"]
mod address;
#[path = "protocol_reads_members.rs"]
mod members;

/// Refuse an older text field, and a detail key on a list read that no returned document holds.
/// A read by address (`detail`) takes the detail keys. Each other bare name reads its data field.
fn check(fields: &[String], detail: bool, data: &[&Value]) -> anyhow::Result<()> {
    rc::check_fields(fields, |head| {
        (detail && rc::DETAIL_FIELDS.contains(&head))
            || rc::LIST_DETAIL_FIELDS.contains(&head)
            || data.iter().any(|d| d.get(head).is_some())
    })
}

/// An Inbox type lists unprocessed inputs first, so its list keeps the order of read_objects.
async fn inbox_kind(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    kind: Option<&str>,
) -> anyhow::Result<bool> {
    let Some(kind) = kind else {
        return Ok(false);
    };
    // The board projection gives the type, so a list read touches no tree schema revision.
    store::inbox_type(pool, workspace, actor, kind).await
}
