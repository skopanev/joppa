//! Multi-value parsing for `parent`, `owner`, and `assignee`, and the walk below the parents.
use super::NodeFilter;
use super::sets::MOST;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

/// True when `workspace` holds at least one alias row, cached once per read snapshot.
pub(crate) async fn has_aliases(client: &impl GenericClient, workspace: &str) -> Result<bool> {
    let key = format!("has_aliases {workspace}");
    super::memo::kept(key, async {
        let sql = "SELECT EXISTS(SELECT 1 FROM joppa.object_aliases WHERE workspace=$1)";
        Ok(client.query_one(sql, &[&workspace]).await?.get(0))
    })
    .await
}

/// Build the subtree walk SQL with literal `c.present` (for `Index Only Scan` on
/// `objects_children`) or all versions (`objects_all_children`), skipping the alias join
/// when the workspace has no aliases.
fn walk_sql(archived: bool, has_roots: bool, aliases: bool) -> String {
    let live = if archived { "" } else { " AND c.present" };
    let (head, anchor, d, exp, k) = match (has_roots, aliases) {
        (true, true) => (
            "node(address) AS (SELECT COALESCE(t.target,p) FROM unnest($2::text[]) p LEFT JOIN joppa.object_aliases t ON t.workspace=$1 AND t.address=p), ",
            format!(
                "SELECT c.address,1 FROM node n LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=n.address CROSS JOIN LATERAL (VALUES (n.address),(a.address)) k(key) JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key{live} WHERE k.key IS NOT NULL"
            ),
            "$3",
            "$4",
            "$5",
        ),
        (true, false) => (
            "",
            format!(
                "SELECT c.address,1 FROM joppa.objects c WHERE c.workspace=$1 AND c.parent=ANY($2::text[]){live}"
            ),
            "$3",
            "$4",
            "$5",
        ),
        (false, _) => (
            "",
            format!(
                "SELECT c.address,1 FROM joppa.objects c WHERE c.workspace=$1 AND c.parent IS NULL{live}"
            ),
            "$2",
            "$3",
            "$4",
        ),
    };
    let step = if aliases {
        format!(
            "SELECT c.address,s.depth+1 FROM sub s LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=s.address CROSS JOIN LATERAL (VALUES (s.address),(a.address)) k(key) JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key{live} WHERE k.key IS NOT NULL AND ({d}::int IS NULL OR s.depth<{d}) AND ({exp}::text[] IS NULL OR split_part(s.address,':',1)=ANY({exp}::text[]))"
        )
    } else {
        format!(
            "SELECT c.address,s.depth+1 FROM sub s JOIN joppa.objects c ON c.workspace=$1 AND c.parent=s.address{live} WHERE ({d}::int IS NULL OR s.depth<{d}) AND ({exp}::text[] IS NULL OR split_part(s.address,':',1)=ANY({exp}::text[]))"
        )
    };
    format!(
        "WITH RECURSIVE {head}sub(address,depth) AS ({anchor} UNION {step}) SELECT DISTINCT address FROM sub WHERE {k}::text[] IS NULL OR split_part(address,':',1)=ANY({k}::text[])"
    )
}

/// Union of `kinds` across all tiers when every tier narrows `kinds`.
pub(super) fn tier_kinds(tiers: Option<&[NodeFilter]>) -> Option<Vec<String>> {
    let tiers = tiers?;
    let mut out = BTreeSet::new();
    for tier in tiers {
        out.extend(clause_kinds(tier)?);
    }
    (!out.is_empty()).then(|| out.into_iter().collect())
}

fn clause_kinds(f: &NodeFilter) -> Option<BTreeSet<String>> {
    if let Some(kinds) = &f.kinds {
        return Some(kinds.iter().cloned().collect());
    }
    if let Some(branches) = &f.any_of {
        let mut union = BTreeSet::new();
        for branch in branches {
            union.extend(clause_kinds(branch)?);
        }
        return Some(union);
    }
    let clauses = f.all_of.as_ref()?;
    let mut inter: Option<BTreeSet<String>> = None;
    for clause in clauses {
        if let Some(k) = clause_kinds(clause) {
            inter = Some(match inter {
                None => k,
                Some(prev) => prev.intersection(&k).cloned().collect(),
            });
        }
    }
    inter
}

/// The nodes of the walk of `filter`, one time for each read, or None when the filter
/// names no parent and no depth. With `kind` (or inferred tier kinds), the walk gives only
/// those types and expands only their schema ancestors (`expand`).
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
    let kinds = filter
        .kinds
        .clone()
        .or_else(|| tier_kinds(filter.tiers.as_deref()));
    let expand = expand(client, workspace, kinds.as_deref(), archived).await?;
    let aliases = has_aliases(client, workspace).await?;
    let depth = filter.depth;
    let key = format!("walk {workspace} {roots:?} {depth:?} {archived} {expand:?} {kinds:?}");
    let read = async {
        let sql = walk_sql(archived, roots.is_some(), aliases);
        let rows = match &roots {
            Some(roots) => {
                let params: [&(dyn ToSql + Sync); 5] = [&workspace, roots, &depth, &expand, &kinds];
                client.query(&sql, &params).await?
            }
            None => {
                let params: [&(dyn ToSql + Sync); 4] = [&workspace, &depth, &expand, &kinds];
                client.query(&sql, &params).await?
            }
        };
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

fn one_or_many(mut values: Vec<String>) -> (Option<String>, Option<Vec<String>>) {
    match values.len() {
        1 => (values.pop(), None),
        _ => (None, Some(values)),
    }
}

/// Parse `parent` into single `parent` (including `*`) or 2+ `parents`.
pub(super) fn parents(a: &Value) -> Result<(Option<String>, Option<Vec<String>>)> {
    let Some(values) = items(a, "parent", false, true)? else {
        return Ok((None, None));
    };
    if values.iter().any(|v| v == "*") {
        return Ok((Some("*".to_owned()), None));
    }
    Ok(one_or_many(values))
}

/// Parse `owner` into single `owner` or 2+ `owners`.
pub(super) fn owners(a: &Value) -> Result<(Option<String>, Option<Vec<String>>)> {
    Ok(items(a, "owner", false, false)?.map_or((None, None), one_or_many))
}

/// Parse `assignee` into single `assignee` (`""` = unassigned) or 2+ `assignees`.
pub(super) fn assignees(a: &Value) -> Result<(Option<String>, Option<Vec<String>>)> {
    Ok(items(a, "assignee", true, false)?.map_or((None, None), one_or_many))
}

#[cfg(test)]
#[path = "node_filter_lists_tests.rs"]
mod tests;
