//! Cached secondary SQL reads for `node_filter_keep`: inverted GIN lookup for `not_data`,
//! and memoized reads for `has_tests`, `comment_prefix`, `owners`, and `assignees`.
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
    if let Some(kinds) = kinds {
        params.push(kinds);
        sql.push_str(&format!(" AND o.kind=ANY(${}::text[])", params.len()));
    }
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
    let present = if archived { "TRUE" } else { "o.present" };
    let sql_base = keeps_sql(present);
    let key = format!(
        "keeps {workspace} {archived} {:?} {:?} {:?} {:?} {:?}",
        filter.kinds, filter.has_tests, filter.comment_prefix, filter.owners, filter.assignees,
    );
    let full = query_keeps(client, workspace, filter, &sql_base, None);
    let narrow = query_keeps(client, workspace, filter, &sql_base, scope);
    memo::cached_within(key, scope, 2_000, full, narrow).await
}

async fn query_keeps(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    sql_base: &str,
    ids: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let id_vec: Option<Vec<&String>> = ids.map(|s| s.iter().collect());
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![
        &workspace,
        &filter.kinds,
        &filter.has_tests,
        &filter.comment_prefix,
        &filter.owners,
        &filter.assignees,
    ];
    let mut sql = sql_base.to_owned();
    if let Some(ref v) = id_vec {
        params.push(v);
        sql.push_str(" AND o.address=ANY($7::text[])");
    }
    let rows = client.query(&sql, &params).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// The addresses of types $2 kept by has_tests ($3), comment_prefix ($4), owners ($5),
/// and assignees ($6). Uses `b.workspace=$1` so Postgres plans the test-kind subquery once.
fn keeps_sql(present: &str) -> String {
    format!(
        "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND {present}
        AND ($2::text[] IS NULL OR o.kind=ANY($2::text[]))
        AND ($3::boolean IS NULL OR $3=EXISTS(SELECT 1 FROM joppa.objects t WHERE t.workspace=o.workspace AND t.parent=o.address AND t.present AND t.kind IN (SELECT k.key FROM joppa.board_cache b CROSS JOIN LATERAL jsonb_each(b.first_view->'object_types') k WHERE b.workspace=$1 AND k.value->>'role'='test')))
        AND ($4::text IS NULL OR EXISTS(SELECT 1 FROM joppa.state_entries n CROSS JOIN LATERAL jsonb_each(n.value->'comments') c WHERE n.workspace=o.workspace AND n.section='notes' AND n.key=o.address AND left(c.key,length($4))=$4 AND NOT COALESCE((c.value->>'withdrawn')::boolean,false)))
        AND ($5::text[] IS NULL OR o.owner=ANY($5::text[]))
        AND ($6::text[] IS NULL OR COALESCE(NULLIF(o.document->'data'->>'assignee',''),'')=ANY($6::text[]))"
    )
}
