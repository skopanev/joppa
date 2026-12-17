//! Multi-value parsing for `parent`, `owner`, and `assignee`, and the walk below the parents.
use super::NodeFilter;
use super::sets::MOST;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

/// The nodes within depth `$3` below any parent in `$2::text[]`, or below the top when `$2`
/// is null. `$4` also walks below archived nodes. A child names its parent by its address or
/// by an old alias of it, and a node without an alias adds no null key to the join.
/// `$5` names the types that the walk expands (null: each type), and `$6` the types that it
/// gives (null: each type).
pub(super) const WALK: &str = "WITH RECURSIVE node(address) AS (
        SELECT COALESCE(t.target,p) FROM unnest($2::text[]) p
            LEFT JOIN joppa.object_aliases t ON t.workspace=$1 AND t.address=p
    ), sub(address,kind,depth) AS (
        SELECT c.address,c.kind,1 FROM joppa.objects c
            WHERE $2::text[] IS NULL AND c.workspace=$1 AND c.parent IS NULL AND (c.present OR $4)
        UNION
        SELECT c.address,c.kind,1 FROM node n
            LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=n.address
            CROSS JOIN LATERAL (VALUES (n.address),(a.address)) k(key)
            JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND (c.present OR $4)
            WHERE k.key IS NOT NULL
        UNION
        SELECT c.address,c.kind,s.depth+1 FROM sub s
            LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=s.address
            CROSS JOIN LATERAL (VALUES (s.address),(a.address)) k(key)
            JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND (c.present OR $4)
            WHERE k.key IS NOT NULL AND ($3::int IS NULL OR s.depth<$3)
                AND ($5::text[] IS NULL OR s.kind=ANY($5::text[]))
    ) SELECT DISTINCT address FROM sub WHERE $6::text[] IS NULL OR kind=ANY($6::text[])";

/// The nodes of the walk of `filter`, one time for each read, or None when the filter
/// names no parent and no depth. With `kind`, the walk gives only the nodes of those types,
/// and expands only the types that can be an ancestor of them (`expand`).
pub(super) async fn walk(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    archived: bool,
) -> Result<Option<BTreeSet<String>>> {
    let roots: Option<Vec<String>> = match (filter.parent.as_deref(), &filter.parents) {
        (_, Some(list)) => Some(list.clone()),
        (Some("*") | None, None) if filter.depth.is_none() => return Ok(None),
        (Some("*") | None, None) => None,
        (Some(parent), None) => Some(vec![parent.to_owned()]),
    };
    let kinds = &filter.kinds;
    let expand = expand(client, workspace, kinds.as_deref(), archived).await?;
    let depth = filter.depth;
    let key = format!("walk {workspace} {roots:?} {depth:?} {archived} {expand:?} {kinds:?}");
    let read = async {
        let params: [&(dyn ToSql + Sync); 6] =
            [&workspace, &roots, &depth, &archived, &expand, kinds];
        let rows = client.query(WALK, &params).await?;
        Ok(rows.iter().map(|row| row.get(0)).collect())
    };
    super::memo::cached(key, read).await.map(Some)
}

/// The types that a walk expands to reach the types `kinds`: each type that the parents
/// rules of the tree schema let be an ancestor of one of them. None expands each type: a
/// read without kinds, a read that also walks below archived nodes, a type outside the
/// schema, or a parents rule `*` on the way. A present node always obeys the parents rules
/// of its type, as set_tree_schema checks.
async fn expand(
    client: &impl GenericClient,
    workspace: &str,
    kinds: Option<&[String]>,
    archived: bool,
) -> Result<Option<Vec<String>>> {
    let Some(kinds) = kinds.filter(|_| !archived) else {
        return Ok(None);
    };
    let key = format!("types {workspace}");
    let types: Option<BTreeMap<String, Value>> = super::memo::kept(key, async {
        let sql =
            "SELECT (first_view->'object_types')::text FROM joppa.board_cache WHERE workspace=$1";
        let Some(row) = client.query_opt(sql, &[&workspace]).await? else {
            return Ok(None);
        };
        let text: Option<String> = row.get(0);
        Ok(Some(serde_json::from_str(text.as_deref().unwrap_or("{}"))?))
    })
    .await?;
    Ok(types.and_then(|t| ancestors(&t, kinds)))
}

/// Each type that the parents rules of `types` let be an ancestor of one of `kinds`, or None
/// for a type outside `types` or a parents rule `*` on the way.
pub(super) fn ancestors(types: &BTreeMap<String, Value>, kinds: &[String]) -> Option<Vec<String>> {
    let mut found = BTreeSet::new();
    let mut next: Vec<&str> = kinds.iter().map(String::as_str).collect();
    while let Some(kind) = next.pop() {
        for parent in types.get(kind)?["parents"].as_array().into_iter().flatten() {
            match parent.as_str() {
                Some("*") | None => return None,
                Some(p) if found.insert(p.to_owned()) => next.push(p),
                Some(_) => {}
            }
        }
    }
    Some(found.into_iter().collect())
}

fn items(
    a: &Value,
    name: &str,
    allow_empty: bool,
    split_commas: bool,
) -> Result<Option<Vec<String>>> {
    let refusal = || format!("{name} must be a string or a list of strings");
    let raw = match a.get(name) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if split_commas && s.contains(',') => {
            s.split(',').map(str::to_owned).collect()
        }
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .with_context(refusal)?,
        Some(_) => bail!(refusal()),
    };
    ensure!(
        !raw.is_empty()
            && raw.len() <= MOST
            && raw
                .iter()
                .all(|v| (allow_empty || !v.is_empty()) && v.len() <= 200),
        refusal()
    );
    Ok(Some(raw))
}

/// Parse `parent` into single `parent` (including `*`) or 2+ `parents`.
pub(super) fn parents(a: &Value) -> Result<(Option<String>, Option<Vec<String>>)> {
    let Some(mut values) = items(a, "parent", false, true)? else {
        return Ok((None, None));
    };
    if values.iter().any(|v| v == "*") {
        return Ok((Some("*".to_owned()), None));
    }
    if values.len() == 1 {
        return Ok((values.pop(), None));
    }
    Ok((None, Some(values)))
}

/// Parse `owner` into single `owner` or 2+ `owners`.
pub(super) fn owners(a: &Value) -> Result<(Option<String>, Option<Vec<String>>)> {
    let Some(mut values) = items(a, "owner", false, false)? else {
        return Ok((None, None));
    };
    if values.len() == 1 {
        return Ok((values.pop(), None));
    }
    Ok((None, Some(values)))
}

/// Parse `assignee` into single `assignee` (`""` = unassigned) or 2+ `assignees`.
pub(super) fn assignees(a: &Value) -> Result<(Option<String>, Option<Vec<String>>)> {
    let Some(mut values) = items(a, "assignee", true, false)? else {
        return Ok((None, None));
    };
    if values.len() == 1 {
        return Ok((values.pop(), None));
    }
    Ok((None, Some(values)))
}

#[cfg(test)]
#[path = "node_filter_lists_tests.rs"]
mod tests;
