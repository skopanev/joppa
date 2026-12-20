//! Cached SQL reads for `changed`, `empty`, and `filled` filters.
//! Reuses the shared snapshot memo (`node_filter_memo.rs`), emits literal `o.present` and
//! optional `o.kind=ANY(...)` so generic plans keep partial indexes, and uses
//! `objects_data_assignee` for `assignee` presence checks.
use super::super::memo;
use super::{Changed, Kept, NONE};
use anyhow::Result;
use std::collections::BTreeSet;
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

const SCOPE_LIMIT: usize = 8_000;

/// Cached `changed` address lookup via `joppa.field_changes`.
pub(super) async fn changed(
    client: &impl GenericClient,
    workspace: &str,
    archived: bool,
    kinds: &Option<Vec<String>>,
    changed: &Changed,
    within: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let key = format!("changed {workspace} {archived} {kinds:?} {changed:?}");
    let full = async {
        let present = if archived { "TRUE" } else { "o.present" };
        let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace, &changed.field];
        let mut sql = format!(
            "SELECT f.address FROM joppa.field_changes f JOIN joppa.objects o ON o.workspace=f.workspace AND o.address=f.address WHERE o.workspace=$1 AND {present} AND f.workspace=$1 AND f.field=$2"
        );
        push_kinds(&mut sql, &mut params, kinds);
        for (operator, time) in &changed.bounds {
            params.push(time);
            sql.push_str(&format!(
                " AND f.at{operator}${}::text::timestamptz",
                params.len()
            ));
        }
        let rows = client.query(&sql, &params).await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    };
    let set = memo::cached(key, full).await?;
    Ok(match within {
        Some(scope) => set.into_iter().filter(|a| scope.contains(a)).collect(),
        None => set,
    })
}

/// Cached `empty` and `filled` narrowing, with an index fast path for `assignee`.
pub(super) async fn empty_filled(
    client: &impl GenericClient,
    workspace: &str,
    archived: bool,
    kinds: &Option<Vec<String>>,
    tests: &[(&Vec<String>, bool)],
    mut kept: Kept,
    outer_within: Option<&BTreeSet<String>>,
) -> Result<Kept> {
    let mut rest: Vec<(&Vec<String>, bool)> = tests.to_vec();
    if !archived && !assignee_computed(client, workspace).await? {
        let is_assignee = |p: &Vec<String>| p.len() == 1 && p[0] == "assignee";
        let want_empty = rest.iter().any(|(p, empty)| is_assignee(p) && *empty);
        let want_filled = rest.iter().any(|(p, empty)| is_assignee(p) && !*empty);
        if want_empty && want_filled {
            return Ok(kept.keep(BTreeSet::new()));
        }
        if want_empty || want_filled {
            let filled =
                filled_assignee(client, workspace, kinds, kept.only().or(outer_within)).await?;
            kept = if want_filled {
                kept.keep(filled)
            } else {
                kept.skip(filled)
            };
            rest.retain(|(p, _)| !is_assignee(p));
            if rest.is_empty() || kept.only().is_some_and(BTreeSet::is_empty) {
                return Ok(kept);
            }
        }
    }
    let scope = kept.only().or(outer_within);
    if scope.is_some_and(BTreeSet::is_empty) {
        return Ok(kept.keep(BTreeSet::new()));
    }
    let key = format!("ef {workspace} {archived} {kinds:?} {rest:?}");
    let full = query_ef(client, workspace, archived, kinds, &rest, None);
    let narrow = query_ef(client, workspace, archived, kinds, &rest, scope);
    let set = memo::cached_within(key, scope, SCOPE_LIMIT, full, narrow).await?;
    Ok(kept.keep(set))
}

async fn assignee_computed(client: &impl GenericClient, workspace: &str) -> Result<bool> {
    let key = format!("computed_fields {workspace}");
    let fields: Vec<String> = memo::kept(key, async {
        let sql = "SELECT COALESCE(first_view->'computed_fields','[]'::jsonb)::text FROM joppa.board_cache WHERE workspace=$1";
        let row = client.query_opt(sql, &[&workspace]).await?;
        let text = row.and_then(|r| r.get::<_, Option<String>>(0));
        Ok(serde_json::from_str(text.as_deref().unwrap_or("[]"))?)
    })
    .await?;
    Ok(fields.iter().any(|f| f == "assignee"))
}

/// Index-backed lookup of present nodes with a non-empty `assignee` via `objects_data_assignee`.
async fn filled_assignee(
    client: &impl GenericClient,
    workspace: &str,
    kinds: &Option<Vec<String>>,
    within: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let key = format!("filled_assignee {workspace} {kinds:?}");
    let read = async {
        let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
        let mut sql = format!(
            "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND {}>'' AND NOT COALESCE(o.document->'data'->'assignee','null'::jsonb) IN ({NONE})",
            crate::node_filter::ASSIGNEE
        );
        push_kinds(&mut sql, &mut params, kinds);
        let rows = client.query(&sql, &params).await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    };
    let set = memo::cached(key, read).await?;
    Ok(match within {
        Some(scope) => set.into_iter().filter(|a| scope.contains(a)).collect(),
        None => set,
    })
}

async fn query_ef(
    client: &impl GenericClient,
    workspace: &str,
    archived: bool,
    kinds: &Option<Vec<String>>,
    tests: &[(&Vec<String>, bool)],
    within: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let present = if archived { "TRUE" } else { "o.present" };
    let rel_present = if archived { "TRUE" } else { "t.present" };
    let ids: Option<Vec<&String>> = within.map(|set| set.iter().collect());
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    let mut sql =
        format!("SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND {present}");
    push_kinds(&mut sql, &mut params, kinds);
    if let Some(ref ids) = ids {
        params.push(ids);
        sql.push_str(&format!(" AND o.address=ANY(${}::text[])", params.len()));
    }
    for (path, empty) in tests {
        if path.len() == 2 && path[0] == "relations" {
            params.push(&path[1]);
            let not = if *empty { "NOT " } else { "" };
            sql.push_str(&format!(
                " AND {not}EXISTS (SELECT 1 FROM joppa.object_links l LEFT JOIN joppa.object_aliases a ON a.workspace=l.workspace AND a.address=l.target JOIN joppa.objects t ON t.workspace=l.workspace AND t.address=COALESCE(a.target,l.target) WHERE l.workspace=o.workspace AND l.relation=${}::text AND l.source=o.address AND {rel_present})",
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
    Ok(rows.iter().map(|r| r.get(0)).collect())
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
