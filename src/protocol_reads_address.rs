//! The joppa_objects reads by address (requirement:read-contract and requirement:pzmhl4nq):
//! one object, or 2 to 100 objects paged within 8192 wire bytes via `cursor`.
use anyhow::{Context, ensure};
use deadpool_postgres::Pool;
use joppa::{read_compact as rc, store};
use serde_json::{Value, json};

#[path = "protocol_reads_pack.rs"]
mod pack;
#[path = "protocol_reads_single.rs"]
mod single;

pub(super) fn trim_list_item(item: Value) -> Value {
    pack::trim_nested(item, 0)
}

const MANY: usize = 100;

pub(super) fn addresses(value: &Value) -> anyhow::Result<Option<Vec<&str>>> {
    let Some(text) = value.as_str() else {
        return Ok(None);
    };
    let list: Vec<&str> = text.split(',').map(str::trim).collect();
    ensure!(
        list.iter().all(|a| !a.is_empty()),
        "empty address in the address list"
    );
    ensure!(list.len() <= MANY, "at most {MANY} addresses in one call");
    Ok(Some(list))
}

pub(super) async fn read<'a>(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    a: &'a Value,
    addresses: &[&'a str],
    fields: Option<&[String]>,
    scope: impl Fn(Option<&'a str>) -> store::ObjectScope<'a>,
) -> anyhow::Result<Value> {
    let (history, revision) = (a["history"] == true, a["revision"].as_u64());
    let many = addresses.len() > 1;
    let comments_cursor = a["comments_cursor"].as_str();
    let page_cursor = match &a["cursor"] {
        Value::Null => None,
        v => Some(v.as_str().context("cursor must be a string")?),
    };
    let size = match many {
        true => rc::PAGE,
        false => crate::protocol::pages::limit(a, rc::PAGE)?,
    };
    ensure!(
        !many || !(history || revision.is_some() || comments_cursor.is_some()),
        "history, revision and comments_cursor read one address"
    );
    ensure!(
        fields.is_none() || !history,
        "fields reads one revision; history gives the revision headers"
    );
    if history || revision.is_some() {
        let asked = addresses[0];
        let reply = store::read_objects(pool, workspace, actor, &scope(Some(asked))).await?;
        return match fields {
            Some(fields) => {
                let item = named(
                    pool,
                    workspace,
                    actor,
                    reply,
                    asked,
                    fields,
                    (comments_cursor, size),
                )
                .await?;
                single::fields_or_revision(item, page_cursor, comments_cursor)
            }
            None if history => history_page(reply, asked, page_cursor),
            None => single::fields_or_revision(rc::revision(reply, asked), page_cursor, None),
        };
    }
    let list = scope(None);
    ensure!(
        list.filter == joppa::node_filter::NodeFilter::default()
            && list.note_status.is_none()
            && list.related_to.is_none(),
        "address cannot be combined with list filters"
    );
    let start = match (many, page_cursor) {
        (true, Some(c)) => c
            .parse::<usize>()
            .ok()
            .filter(|&n| n >= 1 && n < addresses.len())
            .context("invalid address cursor, start again without cursor")?,
        _ => 0,
    };
    let slice = &addresses[start..];
    let comments = ["comments".to_owned()];
    let fields = fields.or(comments_cursor.map(|_| &comments[..]));
    if let Some(fields) = fields {
        super::check(fields, true, &[])?;
    }
    let mut needs = rc::card_needs(fields);
    needs.all_versions = list.all_versions;
    let (found, archived, missing) =
        store::read_cards(pool, workspace, actor, slice, needs).await?;
    if !many && let Some(key) = missing.first() {
        let tree = store::tree_schema(pool, workspace, actor, None).await?;
        let types = tree["schema"]["types"].as_object().into_iter().flatten();
        let types: Vec<String> = types.map(|(k, _)| k.clone()).collect();
        anyhow::bail!(rc::unknown_object(key, &types));
    }
    if !many && let Some(key) = archived.first() {
        anyhow::bail!("archived object {key}: send all_versions true to read it");
    }
    if !many {
        let (asked, reply) = found.into_iter().next().context("missing object")?;
        let asked = asked.as_str();
        return match fields {
            Some(fields) => {
                let detail = match fields.iter().any(|f| detail_key(f)) {
                    true => Some(rc::detail_keys_sized(
                        reply.clone(),
                        asked,
                        (comments_cursor, size),
                    )?),
                    false => None,
                };
                let item = rc::object_fields(&reply, detail.as_ref(), fields);
                single::fields_or_revision(item, page_cursor, comments_cursor)
            }
            None => single::card(rc::detail(reply, asked, None)?, page_cursor),
        };
    }
    pack::pack_many(slice, start, found, archived, missing, fields, size)
}

fn detail_key(field: &str) -> bool {
    rc::DETAIL_FIELDS.contains(&rc::head(field))
}

async fn named(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    mut reply: Value,
    asked: &str,
    fields: &[String],
    comments: (Option<&str>, usize),
) -> anyhow::Result<Value> {
    let data = &reply["document"]["data"];
    super::check(fields, true, &[data])?;
    if fields.iter().any(|f| rc::head(f) == "note_status") {
        let inbox = super::inbox_kind(pool, workspace, actor, reply["kind"].as_str()).await?;
        reply["inbox"] = json!(inbox);
    }
    let detail = match fields.iter().any(|f| detail_key(f)) {
        true => Some(rc::detail_keys_sized(reply.clone(), asked, comments)?),
        false => None,
    };
    if fields.iter().any(|f| f == "children") {
        let filter = joppa::node_filter::NodeFilter {
            depth: Some(1),
            ..Default::default()
        }
        .parent(reply["address"].as_str().unwrap_or_default());
        let list = store::compact_list(pool, workspace, actor, &filter, 1, None, false).await?;
        reply["children"] = list["total"].clone();
    }
    Ok(rc::object_fields(&reply, detail.as_ref(), fields))
}

fn history_page(mut reply: Value, asked: &str, cursor: Option<&str>) -> anyhow::Result<Value> {
    let start = cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0);
    let revisions = match reply["revisions"].take() {
        Value::Array(revisions) => revisions,
        _ => vec![],
    };
    reply.as_object_mut().map(|m| m.remove("revisions"));
    let page = rc::page(revisions, cursor)?;
    let mut out = rc::headers(reply, asked);
    for key in ["items", "total", "next_cursor"] {
        if !page[key].is_null() {
            out[key] = page[key].clone();
        }
    }
    Ok(joppa::mcp_budget::pack_array(out, "items", |i| {
        (start + i + 1).to_string()
    }))
}
