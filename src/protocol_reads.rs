//! The compact MCP read of joppa_objects (requirement:read-contract and requirement:pzmhl4nq).
use anyhow::Context;
use deadpool_postgres::Pool;
use joppa::{mcp_budget::pack_array, read_compact as rc, read_shapes, store};
use serde_json::{Value, json};

pub(super) use super::workspace::with_addresses;

pub async fn compact(pool: &Pool, actor: &str, _name: &str, a: &Value) -> anyhow::Result<Value> {
    let keys = ["address", "parent", "related_to", "relations_of"];
    let resolved = with_addresses(pool, actor, a, &keys).await?;
    let mut reply = objects(pool, actor, &resolved).await?;
    let address = &resolved["address"];
    if a["address"] != *address && reply.get("items").is_none() && reply.is_object() {
        reply["address"] = address.clone();
    }
    Ok(reply)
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

fn drop_envelope(reply: &mut Value) {
    if let Some(map) = reply.as_object_mut() {
        map.remove("workspace");
        map.remove("position");
    }
}

async fn objects(pool: &Pool, actor: &str, a: &Value) -> anyhow::Result<Value> {
    let workspace = a["workspace"].as_str().context("missing workspace")?;
    let all_versions = flag(a, "all_versions")?;
    let order = joppa::dependency_order::from_args(a)?;
    let sent = a.as_object().into_iter().flatten();
    let sent = sent.filter(|(_, v)| !v.is_null()).map(|(k, _)| k.as_str());
    if let Some(aggregate) = joppa::node_counts::Aggregate::parse(a, sent)? {
        anyhow::ensure!(a["work_filter"].is_null(), joppa::removed_ops::WORK_FILTER);
        let filter = joppa::node_filter::NodeFilter::parse(a)?;
        return store::count_objects(pool, workspace, actor, &filter, &aggregate, all_versions)
            .await;
    }
    let fields = read_shapes::fields_argument(&a["fields"])?;
    let revision = number(a, "revision")?
        .map(u32::try_from)
        .transpose()
        .context("invalid object revision")?;
    let asked = number(a, "limit")?.map(|n| n as usize);
    let limit = asked.map_or(rc::PAGE, |n| n.min(rc::PAGE));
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
        let filter = |name: &str| match a.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_str()
                .map(Some)
                .with_context(|| format!("{name} must be a string")),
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
        let raw_cursors: Vec<String> = reply["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| {
                format!(
                    "{}/{}/{}",
                    i["direction"].as_str().unwrap_or(""),
                    i["relation"].as_str().unwrap_or(""),
                    i["address"].as_str().unwrap_or("")
                )
            })
            .collect();
        let mut reply = rc::strip_reply(joppa::mcp_shapes::links(reply, a));
        drop_envelope(&mut reply);
        if reply["address"] == json!(address) {
            reply.as_object_mut().map(|m| m.remove("address"));
        }
        return Ok(pack_array(reply, "items", |i| raw_cursors[i].clone()));
    }
    anyhow::ensure!(a["work_filter"].is_null(), joppa::removed_ops::WORK_FILTER);
    let filter = joppa::node_filter::NodeFilter::parse(a)?;
    let inbox =
        a["address"].is_null() && inbox_kind(pool, workspace, actor, filter.one_kind()).await?;
    let plain = a["address"].is_null()
        && fields.is_none()
        && ["related_to", "note_status"]
            .iter()
            .all(|k| a[*k].is_null())
        && !inbox
        && order.is_none()
        && filter.tiers.is_none();
    if plain {
        let mut reply = store::compact_list(
            pool,
            workspace,
            actor,
            &filter,
            limit,
            a["cursor"].as_str(),
            all_versions,
        )
        .await?;
        drop_envelope(&mut reply);
        let addresses: Vec<String> = reply["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| i["address"].as_str().unwrap_or_default().to_owned())
            .collect();
        return Ok(pack_array(reply, "items", |i| addresses[i].clone()));
    }
    let history = flag(a, "history")?;
    let scope = |address| store::ObjectScope {
        address,
        filter: filter.clone(),
        revision,
        history,
        limit: list_limit,
        cursor: a["cursor"]
            .as_str()
            .filter(|_| !history && address.is_none()),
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
    let position = reply["position"].as_i64().unwrap_or(0);
    let ordered = order.is_some() || filter.tiers.is_some();
    let offset = a["cursor"]
        .as_str()
        .and_then(|c| c.split_once(":@"))
        .and_then(|(_, off)| off.parse::<usize>().ok())
        .unwrap_or(0);
    let meta: Vec<(String, bool)> = reply["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            (
                i["address"].as_str().unwrap_or_default().to_owned(),
                i["note_status"] == "processed",
            )
        })
        .collect();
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
    let mut out = rc::list(reply, fields.as_deref());
    if fields.is_some()
        && let Some(items) = out["items"].as_array_mut()
    {
        items
            .iter_mut()
            .for_each(|i| *i = address::trim_list_item(std::mem::take(i)));
    }
    drop_envelope(&mut out);
    Ok(pack_array(out, "items", |i| {
        if ordered {
            joppa::dependency_order::next_cursor(position, offset, i + 1)
        } else if inbox {
            format!("{position}:{}:{}", u8::from(meta[i].1), meta[i].0)
        } else {
            meta[i].0.clone()
        }
    }))
}

#[path = "protocol_reads_address.rs"]
mod address;
#[path = "protocol_reads_members.rs"]
mod members;

fn check(fields: &[String], detail: bool, data: &[&Value]) -> anyhow::Result<()> {
    rc::check_fields(fields, |head| {
        (detail && rc::DETAIL_FIELDS.contains(&head))
            || rc::LIST_DETAIL_FIELDS.contains(&head)
            || data.iter().any(|d| d.get(head).is_some())
    })
}

async fn inbox_kind(
    pool: &Pool,
    ws: &str,
    actor: &str,
    kind: Option<&str>,
) -> anyhow::Result<bool> {
    match kind {
        Some(k) => store::inbox_type(pool, ws, actor, k).await,
        None => Ok(false),
    }
}
