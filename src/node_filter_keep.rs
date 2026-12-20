//! Part of the node filter SQL: the filters that keep a set of addresses, as a parent does.
//! not_data, has_tests and comment_prefix read the kept addresses, data_any, data_all and
//! data_none read the GIN indexes (node_filter_sets.rs), and blocked reads the blocked nodes
//! (dependency_sql.rs).
use crate::node_filter::{DataSets, NodeFilter, sets};
use anyhow::Result;
use std::collections::BTreeSet;
use tokio_postgres::GenericClient;

#[path = "node_filter_keep_sql.rs"]
mod sql;

/// Candidate set limit for narrowing `data_any`, `data_all`, and `data_none` by primary key.
const SETS_SCOPE_LIMIT: usize = 250;

/// The nodes that the filters keep: every node without a set, else the nodes of the set, or
/// with `exclude` every node outside it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kept {
    pub set: Option<BTreeSet<String>>,
    pub exclude: bool,
}

impl Kept {
    /// Keep also only the nodes of `set`.
    pub fn keep(self, set: BTreeSet<String>) -> Self {
        let set = match (self.set, self.exclude) {
            (None, _) => set,
            (Some(mut own), false) => {
                own.retain(|a| set.contains(a));
                own
            }
            (Some(own), true) => set.into_iter().filter(|a| !own.contains(a)).collect(),
        };
        Kept {
            set: Some(set),
            exclude: false,
        }
    }

    /// Drop also the nodes of `set`.
    pub fn skip(self, set: BTreeSet<String>) -> Self {
        let (set, exclude) = match (self.set, self.exclude) {
            (None, _) => (set, true),
            (Some(mut own), false) => {
                own.retain(|a| !set.contains(a));
                (own, false)
            }
            (Some(mut own), true) => {
                own.extend(set);
                (own, true)
            }
        };
        Kept {
            set: Some(set),
            exclude,
        }
    }

    /// True when the filters keep the node.
    pub fn contains(&self, address: &str) -> bool {
        (self.set.as_ref()).is_none_or(|set| set.contains(address) != self.exclude)
    }

    /// The set of the kept nodes, when the filters keep only a set.
    pub(crate) fn only(&self) -> Option<&BTreeSet<String>> {
        self.set.as_ref().filter(|_| !self.exclude)
    }
}

/// The nodes that the filters keep within `kept` (and optional outer candidate set `within`).
pub(super) async fn narrow(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    archived: bool,
    mut kept: Kept,
    within: Option<&BTreeSet<String>>,
) -> Result<Kept> {
    crate::node_filter::children::check_archived(filter, archived)?;
    if let (Some(own), Some(outer)) = (kept.set.as_mut().filter(|_| !kept.exclude), within) {
        own.retain(|a| outer.contains(a));
    }
    if kept.only().is_some_and(BTreeSet::is_empty) || within.is_some_and(BTreeSet::is_empty) {
        return Ok(Kept {
            set: Some(BTreeSet::new()),
            exclude: false,
        });
    }
    let present = if archived { "TRUE" } else { "o.present" };
    if let Some(not_data) = filter.not_data.as_deref() {
        kept = Box::pin(sql::not_data_skip(
            client,
            workspace,
            archived,
            &filter.kinds,
            not_data,
            kept,
            within,
        ))
        .await?;
        if kept.only().is_some_and(BTreeSet::is_empty) {
            return Ok(kept);
        }
    }
    if filter.has_tests.is_some()
        || filter.comment_prefix.is_some()
        || filter.owners.is_some()
        || filter.assignees.is_some()
    {
        let scope = kept.only().or(within);
        let set = Box::pin(sql::keeps_cached(
            client, workspace, filter, archived, scope,
        ))
        .await?;
        kept = kept.keep(set);
        if kept.only().is_some_and(BTreeSet::is_empty) {
            return Ok(kept);
        }
    }
    if filter.assignee.as_deref() == Some("") {
        // A node with an assignee of 1 or more characters is assigned. The index of the
        // assignee finds these few nodes, and the read drops them.
        let key = format!("assigned {workspace} {archived}");
        let sql = format!(
            "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND {present} AND {}>''",
            crate::node_filter::ASSIGNEE
        );
        let read = async {
            let rows = client.query(&sql, &[&workspace]).await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        };
        kept = kept.skip(crate::node_filter::memo::cached(key, read).await?);
    }
    let kinds = filter.kinds.as_deref();
    kept = by_sets(
        client,
        workspace,
        &filter.sets,
        kinds,
        archived,
        kept,
        within,
    )
    .await?;
    if kept.only().is_some_and(BTreeSet::is_empty) {
        return Ok(kept);
    }
    kept = Box::pin(crate::node_filter::fields::narrow(
        client, workspace, filter, archived, kept, within,
    ))
    .await?;
    if kept.only().is_some_and(BTreeSet::is_empty) {
        return Ok(kept);
    }
    kept = Box::pin(crate::node_filter::children::narrow(
        client, workspace, filter, archived, kept, within,
    ))
    .await?;
    if kept.only().is_some_and(BTreeSet::is_empty) {
        return Ok(kept);
    }
    let Some(wanted) = filter.blocked else {
        return Ok(kept);
    };
    let blocked = crate::dependency_sql::facts(client, workspace, archived)
        .await?
        .blocked;
    Ok(match wanted {
        true => kept.keep(blocked),
        false => kept.skip(blocked),
    })
}

/// The nodes of the workspace that data_any, data_all and data_none keep (node_filter_sets.rs).
pub async fn kept_by_sets(
    client: &impl GenericClient,
    workspace: &str,
    filters: &DataSets,
) -> Result<Kept> {
    by_sets(
        client,
        workspace,
        filters,
        None,
        false,
        Kept::default(),
        None,
    )
    .await
}

/// The nodes that data_any, data_all and data_none keep within `kept` and the types `kinds`.
pub(super) async fn by_sets(
    client: &impl GenericClient,
    workspace: &str,
    filters: &DataSets,
    kinds: Option<&[String]>,
    archived: bool,
    mut kept: Kept,
    outer_within: Option<&BTreeSet<String>>,
) -> Result<Kept> {
    if filters
        .any
        .as_ref()
        .is_some_and(|e| e.iter().any(|(_, v)| v.is_empty()))
    {
        return Ok(Kept {
            set: Some(BTreeSet::new()),
            exclude: false,
        });
    }
    let (keep, skip) = filters.groups();
    if !keep.is_empty() {
        let within = kept.only().or(outer_within);
        let set = addresses(client, workspace, archived, kinds, within, &keep, " AND ").await?;
        kept = kept.keep(set);
    }
    if !skip.is_empty() {
        if kept.only().is_some_and(BTreeSet::is_empty) {
            return Ok(kept);
        }
        let within = kept.only().or(outer_within);
        let set = addresses(client, workspace, archived, kinds, within, &skip, " OR ").await?;
        kept = kept.skip(set);
    }
    Ok(kept)
}

/// The addresses of sets::addresses. Small candidate sets use primary-key reads and larger
/// sets reuse the workspace snapshot memo.
async fn addresses(
    client: &impl GenericClient,
    workspace: &str,
    archived: bool,
    kinds: Option<&[String]>,
    within: Option<&BTreeSet<String>>,
    groups: &[Vec<String>],
    join: &str,
) -> Result<BTreeSet<String>> {
    let key = format!("sets {workspace} {archived} {kinds:?} {join} {groups:?}");
    let full = sets::addresses(client, workspace, archived, kinds, None, groups, join);
    let narrow = sets::addresses(client, workspace, archived, kinds, within, groups, join);
    crate::node_filter::memo::cached_within(key, within, SETS_SCOPE_LIMIT, full, narrow).await
}

#[cfg(test)]
#[path = "node_filter_keep_tests.rs"]
mod tests;
