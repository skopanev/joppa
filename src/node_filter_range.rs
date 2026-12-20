//! The filter `range` (ac:zcbgpi5g) maps 1 to 100 field names or dotted paths to bounds, for
//! example {"due_date":{"gte":"2026-12-09","lte":"2026-12-15"}}. It keeps the nodes whose value
//! of each field is within each bound of that field. The data has the computed fields too.
//!
//! - The bounds gt, gte, lt and lte of one field are all non-empty strings or all numbers.
//! - A string bound compares the text in byte order, so a YYYY-MM-DD day or an RFC 3339 time
//!   compares as a time. A number bound compares the value as a number.
//! - A missing, null or empty value, or a value of the other type, drops the node.
use super::super::memo;
use super::{BOUNDS, Kept};
use crate::node_filter::sets::field_name;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

/// The most keys of `range`.
const MOST: usize = 100;
/// Candidate set limit for narrowing `range` by primary key before falling back to workspace memo.
const SCOPE_LIMIT: usize = 200;
/// The refusal of a malformed `range`.
const RANGE: &str = "range maps 1 to 100 data field names or dotted paths to at least one of gt, gte, lt and lte, all non-empty strings or all numbers, e.g. {\"due_date\":{\"gte\":\"2026-12-09\",\"lte\":\"2026-12-15\"}}";

/// One key of `range`: the path of the field, true for number bounds, and each bound with
/// its SQL operator and its text.
#[derive(Clone, Debug, PartialEq)]
pub struct Range {
    pub path: Vec<String>,
    pub number: bool,
    pub bounds: Vec<(&'static str, String)>,
}

/// The `range` filter of MCP arguments or of JSON text. A missing or null filter is absent.
pub fn ranges(a: &Value) -> Result<Option<Vec<Range>>> {
    let parsed: Value;
    let map = match a.get("range") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(map)) => map,
        Some(Value::String(s)) if s.trim_start().starts_with('{') => {
            parsed = serde_json::from_str(s).context(RANGE)?;
            parsed.as_object().context(RANGE)?
        }
        Some(_) => bail!(RANGE),
    };
    ensure!((1..=MOST).contains(&map.len()), RANGE);
    map.iter()
        .map(|(key, rule)| one(key, rule))
        .collect::<Result<_>>()
        .map(Some)
}

/// The path and the bounds of one key.
fn one(key: &str, rule: &Value) -> Result<Range> {
    let path: Vec<String> = key.split('.').map(str::to_owned).collect();
    ensure!(
        path.iter().all(|s| field_name(s)),
        "range key {key} must be a field name or a dotted path of field names"
    );
    let rule = rule.as_object().context(RANGE)?;
    let known = |k: &String| BOUNDS.iter().any(|(name, _)| k == name);
    ensure!(!rule.is_empty() && rule.keys().all(known), RANGE);
    let mut bounds = vec![];
    let mut kinds = BTreeSet::new();
    for (name, operator) in BOUNDS {
        let text = match rule.get(name) {
            None => continue,
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            Some(_) => bail!(RANGE),
        };
        kinds.insert(rule[name].is_number());
        bounds.push((operator, text));
    }
    ensure!(
        kinds.len() == 1,
        "range.{key} bounds must be all strings or all numbers"
    );
    Ok(Range {
        path,
        number: kinds.contains(&true),
        bounds,
    })
}

/// The nodes within `kept` (and optional `outer_within`) that `range` keeps.
pub(super) async fn narrow(
    client: &impl GenericClient,
    workspace: &str,
    filter: &crate::node_filter::NodeFilter,
    archived: bool,
    kept: Kept,
    outer_within: Option<&BTreeSet<String>>,
) -> Result<Kept> {
    let Some(ranges) = &filter.range else {
        return Ok(kept);
    };
    let scope = kept.only().or(outer_within);
    let kinds = &filter.kinds;
    let key = format!("range {workspace} {archived} {kinds:?} {ranges:?}");
    let full = rows(client, workspace, archived, kinds, ranges, None);
    let narrowed = async {
        let ids: Option<Vec<String>> = scope.map(|set| set.iter().cloned().collect());
        rows(client, workspace, archived, kinds, ranges, ids.as_deref()).await
    };
    let set = memo::cached_within(key, scope, SCOPE_LIMIT, full, narrowed).await?;
    Ok(kept.keep(set))
}

/// The SQL read of `range` on the workspace $1, of the types `kinds` within `within`. The SQL
/// names only the conditions that are set, and `o.present` without `archived`, so each plan
/// reads the partial indexes of the present nodes and the primary key, as sets.rs does.
async fn rows(
    client: &impl GenericClient,
    workspace: &str,
    archived: bool,
    kinds: &Option<Vec<String>>,
    ranges: &[Range],
    within: Option<&[String]>,
) -> Result<BTreeSet<String>> {
    let present = if archived { "TRUE" } else { "o.present" };
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    let mut sql = format!(
        "SELECT o.address FROM joppa.objects o CROSS JOIN LATERAL (SELECT {} AS d) x WHERE o.workspace=$1 AND {present}",
        crate::computed_fields::DATA_SQL
    );
    if let Some(within) = &within {
        params.push(within);
        sql.push_str(&format!(" AND o.address=ANY(${}::text[])", params.len()));
    }
    if let Some(kinds) = kinds {
        if let [one] = kinds.as_slice() {
            params.push(one);
            sql.push_str(&format!(" AND o.kind=${}", params.len()));
        } else {
            params.push(kinds);
            sql.push_str(&format!(" AND o.kind=ANY(${}::text[])", params.len()));
        }
    }
    for range in ranges {
        params.push(&range.path);
        let value = format!("(x.d #> ${}::text[])", params.len());
        let (kind, text) = match range.number {
            true => ("number", format!("({value}#>>'{{}}')::numeric")),
            false => ("string", format!("({value}#>>'{{}}') COLLATE \"C\"")),
        };
        sql.push_str(&format!(" AND jsonb_typeof({value})='{kind}'"));
        if !range.number {
            sql.push_str(&format!(" AND ({value}#>>'{{}}')<>''"));
        }
        for (operator, bound) in &range.bounds {
            params.push(bound);
            let cast = if range.number { "::numeric" } else { "" };
            sql.push_str(&format!(
                " AND {text}{operator}${}::text{cast}",
                params.len()
            ));
        }
    }
    let rows = client.query(&sql, &params).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

#[cfg(test)]
#[path = "node_filter_range_tests.rs"]
mod tests;
