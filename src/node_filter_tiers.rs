//! Part of the node filter SQL: `tiers`, 1 to 10 filter objects in order. A read keeps the
//! nodes that match the other filters and at least one tier. A list gives the nodes of the
//! first tier first, then the nodes of the next tier, and so on. A tier reads every level
//! when it names no parent, so `{}` keeps every node as the last fallback.
use super::{Bound, NodeFilter, plain, plain_within};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

#[path = "node_filter_tiers_parse.rs"]
mod parse;
pub use parse::tiers;

/// The tier of each node, for the order of a list.
#[derive(Clone, Debug, PartialEq)]
pub struct Ranks {
    /// Address-to-tier JSON map for nodes before `rest`.
    pub json: String,
    /// Fallback tier: the first catch-all tier, else the tier count.
    pub rest: i32,
}

/// Read the descendants of the parent, or the nodes within `depth` of the top. `roots` keeps
/// only root nodes when no filter narrows the read. `archived` also walks below archived nodes.
/// One read runs each distinct child filter and the blocked nodes one time (node_filter_memo.rs).
pub async fn bind(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    roots: bool,
    archived: bool,
) -> Result<Bound> {
    super::super::memo::scoped(Box::pin(async {
        let eff_roots =
            roots && filter.parent.is_none() && filter.parents.is_none() && !filter.narrows();
        let key = format!("bind {workspace} {eff_roots} {archived} {filter:?}");
        super::super::memo::kept(
            key,
            Box::pin(async {
                let bound = plain(client, workspace, filter, roots, archived).await?;
                let Some(each) = &filter.tiers else {
                    return Ok(bound);
                };
                // The list then reads only the kept nodes by their addresses.
                let (kept, ranks) = rank(client, workspace, each, archived, &bound).await?;
                let mut within = Bound::within(workspace, kept);
                within.combination = bound.combination;
                within.ranks = Some(ranks);
                Ok(within)
            }),
        )
        .await
    }))
    .await
}

async fn match_one(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    archived: bool,
    outer: &Bound,
    candidates: &BTreeSet<String>,
) -> Result<Option<Vec<String>>> {
    if filter == &NodeFilter::default() {
        return Ok(None);
    }
    let mut bound =
        plain_within(client, workspace, filter, false, archived, Some(candidates)).await?;
    if bound.keeps_all() {
        return Ok(None);
    }
    let mut matched = taken(&bound, candidates);
    if !set_only(&bound, outer) && !matched.is_empty() {
        let present = if archived { "TRUE" } else { "o.present" };
        bound.descendants = Some(matched);
        bound.exclude = false;
        matched = addresses(client, workspace, present, &bound).await?;
    }
    Ok(Some(matched))
}

async fn match_any_of(
    client: &impl GenericClient,
    workspace: &str,
    tier: &NodeFilter,
    archived: bool,
    outer: &Bound,
    remaining: &BTreeSet<String>,
) -> Result<Option<Vec<String>>> {
    let Some(branches) = &tier.any_of else {
        return match_one(client, workspace, tier, archived, outer, remaining).await;
    };
    let mut base = tier.clone();
    base.any_of = None;
    let narrowed = match_one(client, workspace, &base, archived, outer, remaining).await?;
    let all_in_scope = narrowed.is_none();
    let mut unchecked: BTreeSet<String> = narrowed
        .map(|hits| hits.into_iter().collect())
        .unwrap_or_else(|| remaining.clone());
    let mut union = Vec::new();
    for branch in branches {
        if unchecked.is_empty() {
            break;
        }
        match match_one(client, workspace, branch, archived, outer, &unchecked).await? {
            None if all_in_scope => return Ok(None),
            None => {
                union.extend(unchecked);
                return Ok(Some(union));
            }
            Some(hits) => union.extend(hits.into_iter().filter(|a| unchecked.remove(a))),
        }
    }
    Ok((!all_in_scope || !unchecked.is_empty()).then_some(union))
}

async fn match_tier(
    client: &impl GenericClient,
    workspace: &str,
    tier: &NodeFilter,
    archived: bool,
    outer: &Bound,
    remaining: &BTreeSet<String>,
) -> Result<Option<Vec<String>>> {
    let Some(clauses) = &tier.all_of else {
        return match_any_of(client, workspace, tier, archived, outer, remaining).await;
    };
    let mut base = tier.clone();
    base.all_of = None;
    let mut scope: Option<BTreeSet<String>> =
        match_one(client, workspace, &base, archived, outer, remaining)
            .await?
            .map(|hits| hits.into_iter().collect());
    for clause in clauses {
        let current = scope.as_ref().unwrap_or(remaining);
        if current.is_empty() {
            return Ok(Some(vec![]));
        }
        if let Some(hits) =
            match_any_of(client, workspace, clause, archived, outer, current).await?
        {
            scope = Some(hits.into_iter().collect());
        }
    }
    Ok(scope.map(|set| set.into_iter().collect()))
}

/// The nodes of `outer` that match a tier, and the tier of each node. Each tier checks only
/// remaining nodes, and a tier with `any_of` assigns one shared rank to its branch union.
pub(super) async fn rank(
    client: &impl GenericClient,
    workspace: &str,
    tiers: &[NodeFilter],
    archived: bool,
    outer: &Bound,
) -> Result<(Vec<String>, Ranks)> {
    let present = if archived { "TRUE" } else { "o.present" };
    let all = match exact_set(outer) {
        Some(list) => list,
        None => addresses(client, workspace, present, outer).await?,
    };
    let mut remaining: BTreeSet<String> = all.iter().cloned().collect();
    let mut ranks: BTreeMap<String, usize> = BTreeMap::new();
    let mut rest = None;
    for (i, tier) in tiers.iter().enumerate() {
        if remaining.is_empty() {
            break;
        }
        match match_tier(client, workspace, tier, archived, outer, &remaining).await? {
            None => {
                rest = Some(i);
                break;
            }
            Some(matched) => {
                for address in matched {
                    remaining.remove(&address);
                    ranks.insert(address, i);
                }
            }
        }
    }
    let kept = rest.map_or_else(|| ranks.keys().cloned().collect(), |_| all);
    let json = serde_json::to_string(&ranks)?;
    let rest = rest.unwrap_or(tiers.len()) as i32;
    Ok((kept, Ranks { json, rest }))
}

/// The present nodes (all nodes with `present` TRUE) that the clause of `bound` keeps.
async fn addresses(
    client: &impl GenericClient,
    workspace: &str,
    present: &str,
    bound: &Bound,
) -> Result<Vec<String>> {
    let sql = format!(
        "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND {present} AND {}",
        bound.clause(2)
    );
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    params.extend(bound.params());
    let rows = client.query(&sql, &params).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// The nodes of `remaining` that the address set of `bound` keeps.
fn taken(bound: &Bound, remaining: &BTreeSet<String>) -> Vec<String> {
    let own: Option<HashSet<&String>> = bound.descendants.as_ref().map(|d| d.iter().collect());
    let keeps = |a: &&String| own.as_ref().is_none_or(|s| s.contains(*a) != bound.exclude);
    remaining.iter().filter(keeps).cloned().collect()
}

/// True when the clause of `bound` keeps only its address set, so a tier needs no SQL. A
/// condition that is equal to the condition of `outer` keeps every node of the outer set.
fn set_only(bound: &Bound, outer: &Bound) -> bool {
    let (f, o) = (&bound.filter, &outer.filter);
    let tones = f.statuses == o.statuses && bound.combination == outer.combination;
    let assignee = f.assignee.as_deref().is_none_or(str::is_empty) || f.assignee == o.assignee;
    !bound.roots
        && (f.kinds.is_none() || f.kinds == o.kinds)
        && (f.statuses.is_none() || tones)
        && (f.owner.is_none() || f.owner == o.owner)
        && assignee
        && (bound.data.is_none() || bound.data == outer.data)
}

/// Return `outer`'s address set directly when `walk()` already enforced presence and `kinds`
/// and no additional SQL clause (`data`, `status`, `owner`, `assignee`, `roots`) remains.
fn exact_set(outer: &Bound) -> Option<Vec<String>> {
    let f = &outer.filter;
    let walked =
        f.parent.as_deref().is_some_and(|p| p != "*") || f.parents.is_some() || f.depth.is_some();
    let ready = walked
        && !outer.exclude
        && !outer.roots
        && f.statuses.is_none()
        && f.owner.is_none()
        && f.assignee.as_deref().is_none_or(str::is_empty)
        && outer.data.is_none();
    ready.then(|| outer.descendants.clone()).flatten()
}
