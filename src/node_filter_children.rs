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

#[path = "node_filter_children_scope.rs"]
mod scope;

const MAX_LEVELS: usize = 2;
/// Candidate set limit for narrowing child and parent lookups before using workspace memo.
const SCOPE_LIMIT: usize = 200;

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

/// Refuse archived tones inside nested child or parent filters when `allow_archived` is false.
pub(super) fn check_archived(filter: &NodeFilter, allow_archived: bool) -> Result<()> {
    ensure!(
        allow_archived || !any_archived(filter),
        sql::ARCHIVED_REFUSAL
    );
    Ok(())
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
    outer_within: Option<&BTreeSet<String>>,
) -> Result<Kept> {
    check_archived(filter, allow_archived)?;
    for child in filter.children.has.iter().flatten() {
        let within = kept.only().or(outer_within);
        if within.is_some_and(BTreeSet::is_empty) {
            return Ok(kept.keep(BTreeSet::new()));
        }
        let set = parents(client, workspace, child, allow_archived, within).await?;
        kept = kept.keep(set);
    }
    for child in filter.children.no.iter().flatten() {
        let within = kept.only().or(outer_within);
        if within.is_some_and(BTreeSet::is_empty) {
            return Ok(kept);
        }
        let set = parents(client, workspace, child, allow_archived, within).await?;
        kept = kept.skip(set);
    }
    for parent in filter.children.has_parent.iter().flatten() {
        let within = kept.only().or(outer_within);
        if within.is_some_and(BTreeSet::is_empty) {
            return Ok(kept.keep(BTreeSet::new()));
        }
        let set = kids(client, workspace, parent, allow_archived, within).await?;
        kept = kept.keep(set);
    }
    for parent in filter.children.no_parent.iter().flatten() {
        let within = kept.only().or(outer_within);
        if within.is_some_and(BTreeSet::is_empty) {
            return Ok(kept);
        }
        let set = kids(client, workspace, parent, allow_archived, within).await?;
        kept = kept.skip(set);
    }
    Ok(kept)
}

/// The nodes whose direct parent matches `parent`, one time for each read.
async fn kids(
    client: &impl GenericClient,
    workspace: &str,
    parent: &NodeFilter,
    allow_archived: bool,
    within: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    ensure!(
        allow_archived || !any_archived(parent),
        sql::ARCHIVED_REFUSAL
    );
    let sub_allow = allow_archived && any_archived(parent);
    let match_archived = allow_archived && parent.archived();
    let key =
        format!("parent {workspace} {allow_archived} {sub_allow} {match_archived} {parent:?}");
    let full = Box::pin(scope::kids_all(
        client,
        workspace,
        parent,
        allow_archived,
        sub_allow,
        match_archived,
    ));
    let narrowed = Box::pin(async {
        match within {
            Some(set) => {
                scope::kids_in(
                    client,
                    workspace,
                    parent,
                    allow_archived,
                    sub_allow,
                    match_archived,
                    set,
                )
                .await
            }
            None => Ok(BTreeSet::new()),
        }
    });
    super::memo::cached_within(key, within, SCOPE_LIMIT, full, narrowed).await
}

async fn parents(
    client: &impl GenericClient,
    workspace: &str,
    child: &NodeFilter,
    allow_archived: bool,
    within: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    ensure!(
        allow_archived || !any_archived(child),
        sql::ARCHIVED_REFUSAL
    );
    let sub_allow = allow_archived && any_archived(child);
    let match_archived = allow_archived && child.archived();
    let key = format!("child {workspace} {sub_allow} {match_archived} {child:?}");
    let full = Box::pin(scope::parents_all(
        client,
        workspace,
        child,
        sub_allow,
        match_archived,
    ));
    let narrowed = Box::pin(async {
        match within {
            Some(set) => {
                scope::parents_in(client, workspace, child, sub_allow, match_archived, set).await
            }
            None => Ok(BTreeSet::new()),
        }
    });
    super::memo::cached_within(key, within, SCOPE_LIMIT, full, narrowed).await
}
