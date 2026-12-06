//! The member read of joppa_objects: the nodes of one relation key (src/relation_members.rs).
use super::{check, number};
use deadpool_postgres::Pool;
use joppa::{mcp_budget::pack_array, read_compact as rc, store};
use serde_json::Value;

/// The member read of one relation (src/relation_members.rs), in pages of at most 25 items and
/// 8192 wire bytes.
pub(super) async fn read(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    a: &Value,
    key: &str,
    fields: Option<Vec<String>>,
    all_versions: bool,
) -> anyhow::Result<Value> {
    let sent = a.as_object().into_iter().flatten();
    let sent = sent.filter(|(_, v)| !v.is_null()).map(|(k, _)| k.as_str());
    joppa::relation_members::check_keys(sent)?;
    let limit = joppa::relation_members::page(number(a, "limit")?.map(|n| n as usize));
    let data = fields.as_deref().is_some_and(rc::needs_data);
    let mut needs = rc::list_needs(fields.as_deref());
    needs.all_versions = all_versions;
    let cursor = a["cursor"].as_str();
    let keys = joppa::relation_members::relation_keys(fields.as_deref().unwrap_or_default());
    let page = (limit, cursor, data, needs, keys.as_slice());
    let reply = store::relation_members_with(pool, workspace, actor, key, page).await?;
    if let Some(fields) = &fields {
        let items = reply["items"].as_array().into_iter().flatten();
        let data: Vec<&Value> = items.map(|item| &item["data"]).collect();
        check(fields, false, &data)?;
    }
    let mut reply = rc::list(reply, fields.as_deref());
    if let Some(map) = reply.as_object_mut() {
        map.remove("workspace");
        map.remove("position");
    }
    let mut addresses = Vec::new();
    if let Some(items) = reply["items"].as_array_mut() {
        for item in items {
            *item = super::address::trim_list_item(std::mem::take(item));
            joppa::relation_members::nest(item);
            addresses.push(item["address"].as_str().unwrap_or_default().to_owned());
        }
    }
    Ok(pack_array(reply, "items", |i| addresses[i].clone()))
}
