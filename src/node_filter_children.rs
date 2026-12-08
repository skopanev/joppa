//! Part of the node filter: `has_child`, `no_child`, `has_parent` and `no_parent`. Each takes
//! one filter object or a list of 1 to 10 filter objects. `has_child` keeps nodes that have at
//! least one direct child for each filter. `no_child` drops nodes that have a direct child for
//! any filter. `has_parent` keeps nodes whose direct parent matches each filter, so a root never
//! matches. `no_parent` drops nodes whose direct parent matches any filter, so a root stays.
//! A parent named by an older alias resolves through object_aliases. The filters nest at most
//! 2 levels together.
use super::{Kept, NodeFilter, sql};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

const MAX_LEVELS: usize = 2;

/// The direct-child and direct-parent filters of one node filter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Children {
    pub has: Option<Vec<NodeFilter>>,
    pub no: Option<Vec<NodeFilter>>,
    pub has_parent: Option<Vec<NodeFilter>>,
    pub no_parent: Option<Vec<NodeFilter>>,
}

impl Children {
    pub fn parse(a: &Value) -> Result<Self> {
        Ok(Self {
            has: items(a, "has_child")?,
            no: items(a, "no_child")?,
            has_parent: items(a, "has_parent")?,
            no_parent: items(a, "no_parent")?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.all().next().is_none()
    }

    /// Every nested filter object.
    fn all(&self) -> impl Iterator<Item = &NodeFilter> {
        let lists = [&self.has, &self.no, &self.has_parent, &self.no_parent];
        lists.into_iter().flatten().flatten()
    }
}

fn depth(f: &NodeFilter) -> usize {
    f.children.all().map(depth).max().map_or(0, |d| 1 + d)
}

fn any_archived(f: &NodeFilter) -> bool {
    f.archived() || f.children.all().any(any_archived)
}

fn items(a: &Value, name: &str) -> Result<Option<Vec<NodeFilter>>> {
    let rule = format!("{name} takes a filter object or 1 to 10 filter objects");
    let parsed: Value;
    let raw = match a.get(name) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s))
            if matches!(s.trim_start().as_bytes().first(), Some(b'{' | b'[')) =>
        {
            parsed = serde_json::from_str(s).with_context(|| rule.clone())?;
            &parsed
        }
        Some(v) => v,
    };
    let slice = match raw {
        Value::Object(_) => std::slice::from_ref(raw),
        Value::Array(list) if (1..=10).contains(&list.len()) => list.as_slice(),
        _ => bail!(rule),
    };
    let mut out = Vec::with_capacity(slice.len());
    for item in slice {
        ensure!(item.is_object(), "each {name} item must be a filter object");
        let child = NodeFilter::parse(item)?;
        ensure!(
            child.parent.is_none() && child.parents.is_none(),
            "{name} cannot set parent"
        );
        ensure!(child.depth.is_none(), "{name} cannot set depth");
        ensure!(child.tiers.is_none(), "{name} cannot set tiers");
        let nest = match name.ends_with("child") {
            true => "child filters nest at most 2 levels",
            false => "parent filters nest at most 2 levels",
        };
        ensure!(depth(&child) < MAX_LEVELS, nest);
        out.push(child);
    }
    Ok(Some(out))
}

/// Keep or drop addresses according to `has_child`, `no_child`, `has_parent` and `no_parent`.
pub(super) async fn narrow(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    allow_archived: bool,
    mut kept: Kept,
) -> Result<Kept> {
    for child in filter.children.has.iter().flatten() {
        kept = kept.keep(parents(client, workspace, child, allow_archived).await?);
    }
    for child in filter.children.no.iter().flatten() {
        kept = kept.skip(parents(client, workspace, child, allow_archived).await?);
    }
    for parent in filter.children.has_parent.iter().flatten() {
        kept = kept.keep(kids(client, workspace, parent, allow_archived).await?);
    }
    for parent in filter.children.no_parent.iter().flatten() {
        kept = kept.skip(kids(client, workspace, parent, allow_archived).await?);
    }
    Ok(kept)
}

/// The nodes whose direct parent matches `parent`, one time for each read.
async fn kids(
    client: &impl GenericClient,
    workspace: &str,
    parent: &NodeFilter,
    allow_archived: bool,
) -> Result<BTreeSet<String>> {
    ensure!(
        allow_archived || !any_archived(parent),
        sql::ARCHIVED_REFUSAL
    );
    let sub_allow = allow_archived && any_archived(parent);
    let match_archived = allow_archived && parent.archived();
    let key =
        format!("parent {workspace} {allow_archived} {sub_allow} {match_archived} {parent:?}");
    let read = async {
        let bound = Box::pin(sql::plain(client, workspace, parent, false, sub_allow)).await?;
        let child = if allow_archived { "TRUE" } else { "c.present" };
        let present = if match_archived { "TRUE" } else { "o.present" };
        let query = format!(
            "SELECT c.address FROM joppa.objects c
             LEFT JOIN joppa.object_aliases a ON a.workspace = c.workspace AND a.address = c.parent
             JOIN joppa.objects o ON o.workspace = c.workspace AND o.address = COALESCE(a.target, c.parent)
             WHERE c.workspace = $1 AND {child} AND {present} AND {}",
            bound.clause(2)
        );
        let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
        params.extend(bound.params());
        let rows = client.query(&query, &params).await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    };
    super::memo::cached(key, read).await
}

async fn parents(
    client: &impl GenericClient,
    workspace: &str,
    child: &NodeFilter,
    allow_archived: bool,
) -> Result<BTreeSet<String>> {
    ensure!(
        allow_archived || !any_archived(child),
        sql::ARCHIVED_REFUSAL
    );
    let sub_allow = allow_archived && any_archived(child);
    let match_archived = allow_archived && child.archived();
    let key = format!("child {workspace} {sub_allow} {match_archived} {child:?}");
    let read = read(client, workspace, child, sub_allow, match_archived);
    super::memo::cached(key, read).await
}

/// The parents of the direct children that match `child`. Without `match_archived` the SQL
/// names `o.present`, so each plan reads the partial indexes of the present nodes.
async fn read(
    client: &impl GenericClient,
    workspace: &str,
    child: &NodeFilter,
    sub_allow: bool,
    match_archived: bool,
) -> Result<BTreeSet<String>> {
    let bound = Box::pin(sql::plain(client, workspace, child, false, sub_allow)).await?;
    let present = if match_archived { "TRUE" } else { "o.present" };
    let query = format!(
        "SELECT DISTINCT COALESCE(a.target, o.parent)
         FROM joppa.objects o
         LEFT JOIN joppa.object_aliases a ON a.workspace = o.workspace AND a.address = o.parent
         WHERE o.workspace = $1 AND {present} AND o.parent IS NOT NULL AND {}",
        bound.clause(2)
    );
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    params.extend(bound.params());
    let rows = client.query(&query, &params).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}
