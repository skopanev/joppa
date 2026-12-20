//! Cached secondary SQL reads for `node_filter_keep`: inverted GIN lookup for `not_data`,
//! and dynamic-clause memoized reads for `has_tests`, `comment_prefix`, `owners`, and `assignees`.
use super::Kept;
use crate::node_filter::{NodeFilter, memo};
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeSet;
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

/// Inverted GIN-indexed lookup for `not_data`: finds positive matches and skips them.
pub(super) async fn not_data_skip(
    client: &impl GenericClient,
    workspace: &str,
    archived: bool,
    kinds: &Option<Vec<String>>,
    not_data: &str,
    kept: Kept,
    outer_within: Option<&BTreeSet<String>>,
) -> Result<Kept> {
    let parsed: Value = serde_json::from_str(not_data)?;
    let Some(map) = parsed.as_object() else {
        return Ok(kept);
    };
    if map.is_empty() {
        return Ok(kept.keep(BTreeSet::new()));
    }
    let pairs: Vec<String> = map
        .iter()
        .map(|(k, v)| serde_json::json!({ k: v }).to_string())
        .collect();
    let scope = kept.only().or(outer_within);
    let key = format!("not_data {workspace} {archived} {kinds:?} {not_data}");
    let full = query_not_data(client, workspace, archived, kinds, not_data, &pairs, None);
    let narrow = query_not_data(client, workspace, archived, kinds, not_data, &pairs, scope);
    let hits = memo::cached_within(key, scope, 250, full, narrow).await?;
    Ok(kept.skip(hits))
}

async fn query_not_data(
    client: &impl GenericClient,
    workspace: &str,
    archived: bool,
    kinds: &Option<Vec<String>>,
    not_data: &str,
    pairs: &[String],
    ids: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let present = if archived { "TRUE" } else { "o.present" };
    let id_vec: Option<Vec<&String>> = ids.map(|s| s.iter().collect());
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    let mut sql =
        format!("SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND {present}");
    if let Some(ref v) = id_vec {
        params.push(v);
        sql.push_str(&format!(" AND o.address=ANY(${}::text[])", params.len()));
    }
    push_kinds(&mut sql, &mut params, kinds);
    for pair in pairs {
        params.push(pair);
        let n = params.len();
        sql.push_str(&format!(
            " AND (o.computed @> ${n}::text::jsonb OR o.document->'data' @> ${n}::text::jsonb)"
        ));
    }
    params.push(&not_data);
    sql.push_str(&format!(
        " AND {} @> ${}::text::jsonb",
        crate::computed_fields::DATA_SQL,
        params.len()
    ));
    let rows = client.query(&sql, &params).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Cached read for `has_tests`, `comment_prefix`, `owners`, and `assignees`.
pub(super) async fn keeps_cached(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    archived: bool,
    scope: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let key = format!(
        "keeps {workspace} {archived} {:?} {:?} {:?} {:?} {:?}",
        filter.kinds, filter.has_tests, filter.comment_prefix, filter.owners, filter.assignees,
    );
    let full = query_keeps(client, workspace, filter, archived, None);
    let narrow = query_keeps(client, workspace, filter, archived, scope);
    memo::cached_within(key, scope, 2_000, full, narrow).await
}

/// Emit only the active clauses so generic plans keep partial `objects_kind`/`objects_owner`
/// indexes and scope `has_tests` to `t.workspace=$1` and `b.workspace=$1`.
async fn query_keeps(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    archived: bool,
    ids: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let present = if archived { "TRUE" } else { "o.present" };
    let id_vec: Option<Vec<&String>> = ids.map(|s| s.iter().collect());
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    let mut sql =
        format!("SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND {present}");
    push_kinds(&mut sql, &mut params, &filter.kinds);
    if let Some(ref has_tests) = filter.has_tests {
        params.push(has_tests);
        sql.push_str(&format!(
            " AND ${}::boolean=EXISTS(SELECT 1 FROM joppa.objects t WHERE t.workspace=$1 AND t.parent=o.address AND t.present AND t.kind IN (SELECT k.key FROM joppa.board_cache b CROSS JOIN LATERAL jsonb_each(b.first_view->'object_types') k WHERE b.workspace=$1 AND k.value->>'role'='test'))",
            params.len()
        ));
    }
    if let Some(ref prefix) = filter.comment_prefix {
        params.push(prefix);
        let n = params.len();
        sql.push_str(&format!(
            " AND EXISTS(SELECT 1 FROM joppa.state_entries n CROSS JOIN LATERAL jsonb_each(n.value->'comments') c WHERE n.workspace=o.workspace AND n.section='notes' AND n.key=o.address AND left(c.key,length(${n}))=${n} AND NOT COALESCE((c.value->>'withdrawn')::boolean,false))"
        ));
    }
    if let Some(ref owners) = filter.owners {
        params.push(owners);
        sql.push_str(&format!(" AND o.owner=ANY(${}::text[])", params.len()));
    }
    if let Some(ref assignees) = filter.assignees {
        params.push(assignees);
        sql.push_str(&format!(
            " AND COALESCE(NULLIF(o.document->'data'->>'assignee',''),'')=ANY(${}::text[])",
            params.len()
        ));
    }
    if let Some(ref v) = id_vec {
        params.push(v);
        sql.push_str(&format!(" AND o.address=ANY(${}::text[])", params.len()));
    }
    let rows = client.query(&sql, &params).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Emit `o.kind=$N` for a single kind so generic plans keep `objects_kind`, else `ANY`.
fn push_kinds<'a>(
    sql: &mut String,
    params: &mut Vec<&'a (dyn ToSql + Sync)>,
    kinds: &'a Option<Vec<String>>,
) {
    let Some(kinds) = kinds else { return };
    if let [one] = kinds.as_slice() {
        params.push(one);
        sql.push_str(&format!(" AND o.kind=${}", params.len()));
    } else {
        params.push(kinds);
        sql.push_str(&format!(" AND o.kind=ANY(${}::text[])", params.len()));
    }
}
