//! The filters on the change time and on the presence of data fields (ac:nj6lu2qg,
//! ac:atl6jufo, ac:msaue4cc). Each keeps a set of addresses, as a parent does.
//!
//! - `changed` {field, gt, gte, lt, lte} keeps the nodes whose field value last changed within
//!   each bound. A bound is an RFC 3339 time. joppa.field_changes keeps the time of the last
//!   change of each field from the journal (migration 084), and its index answers the read.
//! - `empty` [paths] keeps the nodes where each field is absent, null, "", [] or {}. `filled`
//!   keeps the nodes where each field has another value, so 0 and false are values. A path is
//!   a field name or a dotted path such as `a.b`. The data has the computed fields too.
//! - `range` keeps the nodes whose field value is within string or number bounds
//!   (node_filter_range.rs).
use super::Kept;
use super::sets::field_name;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

#[path = "node_filter_range.rs"]
mod range;
pub use range::{Range, ranges};

/// The bounds of `changed` and `range` with their SQL operators.
const BOUNDS: [(&str, &str); 4] = [("gt", ">"), ("gte", ">="), ("lt", "<"), ("lte", "<=")];
/// The refusal of a malformed `changed`.
const CHANGED: &str = "changed takes field and at least one of gt, gte, lt and lte with an RFC 3339 time, e.g. {\"field\":\"stage\",\"gte\":\"2026-12-01T00:00:00Z\"}";
/// The most paths of `empty` or `filled`.
const MOST: usize = 100;

/// The `changed` filter: the field and each bound with its SQL operator and its time.
#[derive(Clone, Debug, PartialEq)]
pub struct Changed {
    pub field: String,
    pub bounds: Vec<(&'static str, String)>,
}

/// The `changed` filter of MCP arguments or of JSON text. A missing or null filter is absent.
pub fn changed(a: &Value) -> Result<Option<Changed>> {
    let parsed: Value;
    let map = match a.get("changed") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(map)) => map,
        Some(Value::String(s)) if s.trim_start().starts_with('{') => {
            parsed = serde_json::from_str(s).context(CHANGED)?;
            parsed.as_object().context(CHANGED)?
        }
        Some(_) => bail!(CHANGED),
    };
    let known = |k: &String| k == "field" || BOUNDS.iter().any(|(name, _)| k == name);
    ensure!(map.keys().all(known), CHANGED);
    let field = map.get("field").and_then(Value::as_str).context(CHANGED)?;
    ensure!(field_name(field), "changed field must be a data field name");
    let mut bounds = vec![];
    for (name, operator) in BOUNDS {
        let Some(value) = map.get(name) else { continue };
        let text = value.as_str().context(CHANGED)?;
        let time = journal_time(text).context(CHANGED)?;
        bounds.push((operator, time.to_rfc3339()));
    }
    ensure!(!bounds.is_empty(), CHANGED);
    Ok(Some(Changed {
        field: field.to_owned(),
        bounds,
    }))
}

/// A time as RFC 3339 or as PostgreSQL gives `recorded_at::text`, such as
/// "2026-12-01 19:02:29.123456+00".
pub fn journal_time(text: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    (chrono::DateTime::parse_from_rfc3339(text))
        .or_else(|_| chrono::DateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f%#z"))
        .ok()
}

/// The paths of `empty` or `filled`: a list of keys, JSON text of a list, or keys separated
/// by commas. A missing or null filter is absent.
pub fn paths(a: &Value, name: &str) -> Result<Option<Vec<Vec<String>>>> {
    let refusal = || format!("{name} takes a list of 1 to {MOST} data field names or dotted paths");
    let keys: Vec<String> = match a.get(name) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s))
            if s.trim_start().starts_with('[') || s.trim_start().starts_with('{') =>
        {
            serde_json::from_str(s).with_context(refusal)?
        }
        Some(Value::String(s)) => s.split(',').map(|k| k.trim().to_owned()).collect(),
        Some(v) => serde_json::from_value(v.clone()).with_context(refusal)?,
    };
    ensure!((1..=MOST).contains(&keys.len()), refusal());
    let path = |key: &String| -> Result<Vec<String>> {
        let path: Vec<String> = key.split('.').map(str::to_owned).collect();
        ensure!(path.iter().all(|s| field_name(s)), refusal());
        ensure!(
            path[0] != "relations" || path.len() == 2,
            "relations path in {name} must be relations.<key>"
        );
        Ok(path)
    };
    keys.iter().map(path).collect::<Result<_>>().map(Some)
}

/// The nodes that `changed`, `range`, `empty` and `filled` keep within `kept`. `kinds`
/// narrows each read to the index of the types.
pub(super) async fn narrow(
    client: &impl GenericClient,
    workspace: &str,
    filter: &super::NodeFilter,
    archived: bool,
    mut kept: Kept,
    outer_within: Option<&BTreeSet<String>>,
) -> Result<Kept> {
    let kinds = &filter.kinds;
    if let Some(changed) = &filter.changed {
        let mut params: Vec<&(dyn ToSql + Sync)> =
            vec![&workspace, &archived, kinds, &changed.field];
        let mut sql = format!(
            "SELECT f.address FROM joppa.field_changes f JOIN joppa.objects o ON o.workspace=f.workspace AND o.address=f.address WHERE {COMMON} AND f.workspace=$1 AND f.field=$4"
        );
        for (operator, time) in &changed.bounds {
            params.push(time);
            sql.push_str(&format!(
                " AND f.at{operator}${}::text::timestamptz",
                params.len()
            ));
        }
        let rows = client.query(&sql, &params).await?;
        let set: BTreeSet<String> = rows
            .iter()
            .map(|row| row.get::<_, String>(0))
            .filter(|a| outer_within.is_none_or(|scope| scope.contains(a)))
            .collect();
        kept = kept.keep(set);
    }
    kept = range::narrow(client, workspace, filter, archived, kept, outer_within).await?;
    let (empty, filled) = (
        filter.empty.iter().flatten(),
        filter.filled.iter().flatten(),
    );
    let tests: Vec<(&Vec<String>, bool)> = (empty.map(|p| (p, true)))
        .chain(filled.map(|p| (p, false)))
        .collect();
    if tests.is_empty() {
        return Ok(kept);
    }
    check_relations(client, workspace, &tests).await?;
    let within: Option<Vec<&String>> = kept.only().or(outer_within).map(|set| set.iter().collect());
    if within.as_ref().is_some_and(Vec::is_empty) {
        return Ok(kept.keep(BTreeSet::new()));
    }
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace, &archived, kinds];
    let mut sql = format!("SELECT o.address FROM joppa.objects o WHERE {COMMON}");
    if let Some(ref ids) = within {
        params.push(ids);
        sql.push_str(&format!(" AND o.address=ANY(${}::text[])", params.len()));
    }
    for (path, empty) in &tests {
        if path.len() == 2 && path[0] == "relations" {
            params.push(&path[1]);
            let not = if *empty { "NOT " } else { "" };
            sql.push_str(&format!(
                " AND {not}EXISTS (SELECT 1 FROM joppa.object_links l LEFT JOIN joppa.object_aliases a ON a.workspace=l.workspace AND a.address=l.target JOIN joppa.objects t ON t.workspace=l.workspace AND t.address=COALESCE(a.target,l.target) WHERE l.workspace=o.workspace AND l.relation=${}::text AND l.source=o.address AND (t.present OR $2))",
                params.len()
            ));
            continue;
        }
        params.push(*path);
        let value = format!(
            "{} #> ${}::text[]",
            crate::computed_fields::DATA_SQL,
            params.len()
        );
        let not = if *empty { "" } else { "NOT " };
        sql.push_str(&format!(
            " AND {not}COALESCE({value},'null'::jsonb) IN ({NONE})"
        ));
    }
    let rows = client.query(&sql, &params).await?;
    let set: BTreeSet<String> = rows.iter().map(|row| row.get(0)).collect();
    Ok(kept.keep(set))
}

/// The conditions of each read: the workspace $1, the archived nodes with $2 and the types $3.
const COMMON: &str =
    "o.workspace=$1 AND (o.present OR $2) AND ($3::text[] IS NULL OR o.kind=ANY($3::text[]))";
/// The values of an empty field.
const NONE: &str = "'null'::jsonb,'\"\"'::jsonb,'[]'::jsonb,'{}'::jsonb";

/// Refuse any `relations.<key>` path that names a key absent from the workspace relation registry.
async fn check_relations(
    client: &impl GenericClient,
    workspace: &str,
    tests: &[(&Vec<String>, bool)],
) -> Result<()> {
    let keys: Vec<&str> = tests
        .iter()
        .filter(|(p, _)| p.len() == 2 && p[0] == "relations")
        .map(|(p, _)| p[1].as_str())
        .collect();
    if keys.is_empty() {
        return Ok(());
    }
    let memo_key = format!("rel_keys {workspace}");
    let allowed: BTreeSet<String> = super::memo::kept(memo_key, async {
        let sql = "SELECT (value->'relations')::text FROM joppa.state_revisions WHERE workspace=$1 AND section='tree_schema' AND key='' AND revision=(SELECT (state->'tree_schema'->-1->>'revision')::bigint FROM joppa.board_cache WHERE workspace=$1)";
        let row = client.query_opt(sql, &[&workspace]).await?;
        let text = row.and_then(|r| r.get::<_, Option<String>>(0));
        match text {
            Some(raw) => {
                let map: std::collections::BTreeMap<String, Value> = serde_json::from_str(&raw)?;
                Ok(map.into_keys().collect())
            }
            None => Ok(crate::relations::system().into_keys().collect()),
        }
    })
    .await?;
    for key in keys {
        ensure!(allowed.contains(key), "unknown link relation");
    }
    Ok(())
}

#[cfg(test)]
#[path = "node_filter_fields_tests.rs"]
mod tests;
