//! Part of the node filter SQL: `tiers`, 1 to 10 filter objects in order. A read keeps the
//! nodes that match the other filters and at least one tier. A list gives the nodes of the
//! first tier first, then the nodes of the next tier, and so on. A tier reads every level
//! when it names no parent, so `{}` keeps every node as the last fallback.
use super::{Bound, NodeFilter, plain, plain_within};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

/// The tier of each node, for the order of a list.
#[derive(Clone, Debug, PartialEq)]
pub struct Ranks {
    /// The JSON object of the address and the tier of each node before the tier `rest`.
    pub json: String,
    /// The tier of the other nodes: the first tier that keeps every node, else the number of
    /// tiers.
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
        let key = format!("bind {workspace} {roots} {archived} {filter:?}");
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

/// The tiers of MCP arguments, or of the JSON text of an HTTP query.
pub fn tiers(a: &Value) -> Result<Option<Vec<NodeFilter>>> {
    let parsed: Value;
    let items = match a.get("tiers") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(items)) => items,
        Some(Value::String(s)) if s.trim_start().starts_with('[') => {
            parsed = serde_json::from_str(s).unwrap_or_default();
            parsed.as_array().context(COUNT)?
        }
        Some(_) => bail!(COUNT),
    };
    ensure!((1..=10).contains(&items.len()), COUNT);
    let tier = |item: &Value| {
        ensure!(item.is_object(), "each tier must be a filter object");
        ensure!(item.get("tiers").is_none(), "tiers cannot nest tiers");
        NodeFilter::parse(item)
    };
    items.iter().map(tier).collect::<Result<_>>().map(Some)
}

const COUNT: &str = "tiers takes 1 to 10 filter objects";

/// The nodes of `outer` that match a tier, and the tier of each node. The read finds the
/// nodes of `outer` one time. Each tier then checks only the nodes that no earlier tier took:
/// a tier of address sets in memory, any other tier by their addresses.
pub(super) async fn rank(
    client: &impl GenericClient,
    workspace: &str,
    tiers: &[NodeFilter],
    archived: bool,
    outer: &Bound,
) -> Result<(Vec<String>, Ranks)> {
    let present = if archived { "TRUE" } else { "o.present" };
    let all = addresses(client, workspace, present, outer).await?;
    let mut remaining: BTreeSet<String> = all.iter().cloned().collect();
    let mut ranks: BTreeMap<String, usize> = BTreeMap::new();
    let mut rest = None;
    let empty_filter = NodeFilter::default();
    for (i, tier) in tiers.iter().enumerate() {
        if remaining.is_empty() {
            break;
        }
        if tier == &empty_filter {
            rest = Some(i);
            break;
        }
        let mut bound =
            plain_within(client, workspace, tier, false, archived, Some(&remaining)).await?;
        // A tier that keeps every node ends the tiers.
        if bound.keeps_all() {
            rest = Some(i);
            break;
        }
        let mut matched = taken(&bound, &remaining);
        if !set_only(&bound, outer) && !matched.is_empty() {
            bound.descendants = Some(matched);
            bound.exclude = false;
            matched = addresses(client, workspace, present, &bound).await?;
        }
        for address in matched {
            remaining.remove(&address);
            ranks.insert(address, i);
        }
    }
    let kept = match rest {
        Some(_) => all,
        None => ranks.keys().cloned().collect(),
    };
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
    let keeps = |a: &String| {
        own.as_ref()
            .is_none_or(|set| set.contains(a) != bound.exclude)
    };
    remaining.iter().filter(|a| keeps(a)).cloned().collect()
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
