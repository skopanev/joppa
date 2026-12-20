//! Narrowed SQL reads for `has_child`, `no_child`, `has_parent`, and `no_parent` when an
//! outer candidate set bounds the query. Aliases are loaded in a small query and passed as a
//! flat text array so PostgreSQL uses `objects_children` or `objects_pkey` without a subplan.
use super::super::{NodeFilter, sql};
use anyhow::Result;
use std::collections::BTreeSet;
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

/// Return candidate parents in `scope` that have at least one direct child matching `child`.
pub(super) async fn parents_in(
    client: &impl GenericClient,
    workspace: &str,
    child: &NodeFilter,
    sub_allow: bool,
    match_archived: bool,
    scope: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let aliases = super::super::has_aliases(client, workspace).await?;
    let targets: Vec<String> = scope.iter().cloned().collect();
    let mut parent_keys = targets;
    if aliases {
        let alias_rows = client
            .query(
                "SELECT address FROM joppa.object_aliases WHERE workspace = $1 AND target = ANY($2::text[])",
                &[&workspace, &parent_keys],
            )
            .await?;
        parent_keys.extend(alias_rows.iter().map(|r| r.get::<_, String>(0)));
    }
    let present = if match_archived { "TRUE" } else { "o.present" };
    let bound = match needs_child_scope(child) {
        true => {
            let child_ids =
                direct_children(client, workspace, present, &parent_keys, &child.kinds).await?;
            if child_ids.is_empty() {
                return Ok(BTreeSet::new());
            }
            Box::pin(sql::plain_within(
                client,
                workspace,
                child,
                false,
                sub_allow,
                Some(&child_ids),
            ))
            .await?
        }
        false => Box::pin(sql::plain(client, workspace, child, false, sub_allow)).await?,
    };
    if bound.is_empty() {
        return Ok(BTreeSet::new());
    }
    let (sel, join) = parent_alias_parts(aliases, "o");
    let query = format!(
        "SELECT DISTINCT {sel} FROM joppa.objects o {join}
         WHERE o.workspace = $1 AND {present} AND o.parent = ANY($10::text[]) AND {}",
        bound.clause(2)
    );
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    params.extend(bound.params());
    params.push(&parent_keys);
    let rows = client.query(&query, &params).await?;
    Ok(rows
        .iter()
        .map(|r| r.get::<_, String>(0))
        .filter(|parent| scope.contains(parent))
        .collect())
}

/// Return candidate nodes in `scope` whose resolved direct parent matches `parent`.
pub(super) async fn kids_in(
    client: &impl GenericClient,
    workspace: &str,
    parent: &NodeFilter,
    allow_archived: bool,
    sub_allow: bool,
    match_archived: bool,
    scope: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let aliases = super::super::has_aliases(client, workspace).await?;
    let ids: Vec<String> = scope.iter().cloned().collect();
    let child_present = if allow_archived { "TRUE" } else { "c.present" };
    let (sel, join) = parent_alias_parts(aliases, "c");
    let map_sql = format!(
        "SELECT c.address, {sel} FROM joppa.objects c {join}
         WHERE c.workspace = $1 AND {child_present} AND c.parent IS NOT NULL AND c.address = ANY($2::text[])"
    );
    let rows = client.query(&map_sql, &[&workspace, &ids]).await?;
    let mut pairs: Vec<(String, String)> = Vec::with_capacity(rows.len());
    let mut parent_ids = BTreeSet::new();
    for row in &rows {
        let kid: String = row.get(0);
        let par: String = row.get(1);
        parent_ids.insert(par.clone());
        pairs.push((kid, par));
    }
    if parent_ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let bound = Box::pin(sql::plain_within(
        client,
        workspace,
        parent,
        false,
        sub_allow,
        Some(&parent_ids),
    ))
    .await?;
    if bound.is_empty() {
        return Ok(BTreeSet::new());
    }
    let present = if match_archived { "TRUE" } else { "o.present" };
    let parent_vec: Vec<String> = parent_ids.into_iter().collect();
    let query = format!(
        "SELECT o.address FROM joppa.objects o
         WHERE o.workspace = $1 AND {present} AND o.address = ANY($10::text[]) AND {}",
        bound.clause(2)
    );
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    params.extend(bound.params());
    params.push(&parent_vec);
    let matched: BTreeSet<String> = client
        .query(&query, &params)
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    Ok(pairs
        .into_iter()
        .filter_map(|(kid, par)| matched.contains(&par).then_some(kid))
        .collect())
}

fn needs_child_scope(child: &NodeFilter) -> bool {
    child.keeps()
        || child.sets.is_set()
        || child.changed.is_some()
        || child.range.is_some()
        || child.empty.is_some()
        || child.filled.is_some()
        || !child.children.is_empty()
}

async fn direct_children(
    client: &impl GenericClient,
    workspace: &str,
    present: &str,
    parent_keys: &[String],
    kinds: &Option<Vec<String>>,
) -> Result<BTreeSet<String>> {
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace, &parent_keys];
    let mut query = format!(
        "SELECT o.address FROM joppa.objects o
         WHERE o.workspace = $1 AND {present} AND o.parent = ANY($2::text[])"
    );
    if let Some(kinds) = kinds {
        params.push(kinds);
        query.push_str(" AND o.kind = ANY($3::text[])");
    }
    let rows = client.query(&query, &params).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Workspace-wide direct-parent lookup for `has_parent` and `no_parent`. Materializes matching
/// parents first so children resolve via `objects_children (workspace, parent)`.
pub(super) async fn kids_all(
    client: &impl GenericClient,
    workspace: &str,
    parent: &NodeFilter,
    allow_archived: bool,
    sub_allow: bool,
    match_archived: bool,
) -> Result<BTreeSet<String>> {
    let bound = Box::pin(sql::plain(client, workspace, parent, false, sub_allow)).await?;
    if bound.is_empty() {
        return Ok(BTreeSet::new());
    }
    let aliases = super::super::has_aliases(client, workspace).await?;
    let child = if allow_archived { "TRUE" } else { "c.present" };
    let present = if match_archived { "TRUE" } else { "o.present" };
    let query = if aliases {
        format!(
            "WITH p AS MATERIALIZED (
                SELECT o.address FROM joppa.objects o
                WHERE o.workspace = $1 AND {present} AND {}
             ), keys(key) AS (
                SELECT p.address FROM p
                UNION
                SELECT a.address FROM p
                JOIN joppa.object_aliases a ON a.workspace = $1 AND a.target = p.address
             )
             SELECT c.address FROM joppa.objects c
             JOIN keys k ON c.parent = k.key
             WHERE c.workspace = $1 AND {child}",
            bound.clause(2)
        )
    } else {
        format!(
            "WITH p AS MATERIALIZED (
                SELECT o.address FROM joppa.objects o
                WHERE o.workspace = $1 AND {present} AND {}
             )
             SELECT c.address FROM joppa.objects c
             JOIN p ON c.parent = p.address
             WHERE c.workspace = $1 AND {child}",
            bound.clause(2)
        )
    };
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    params.extend(bound.params());
    let rows = client.query(&query, &params).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Workspace-wide direct-child lookup for `has_child` and `no_child`.
pub(super) async fn parents_all(
    client: &impl GenericClient,
    workspace: &str,
    child: &NodeFilter,
    sub_allow: bool,
    match_archived: bool,
) -> Result<BTreeSet<String>> {
    let bound = Box::pin(sql::plain(client, workspace, child, false, sub_allow)).await?;
    let aliases = super::super::has_aliases(client, workspace).await?;
    let present = if match_archived { "TRUE" } else { "o.present" };
    let (sel, join) = parent_alias_parts(aliases, "o");
    let query = format!(
        "SELECT DISTINCT {sel} FROM joppa.objects o {join}
         WHERE o.workspace = $1 AND {present} AND o.parent IS NOT NULL AND {}",
        bound.clause(2)
    );
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![&workspace];
    params.extend(bound.params());
    let rows = client.query(&query, &params).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

fn parent_alias_parts(aliases: bool, alias: &str) -> (String, String) {
    if aliases {
        (
            format!("COALESCE(a.target, {alias}.parent)"),
            format!(
                "LEFT JOIN joppa.object_aliases a ON a.workspace = {alias}.workspace AND a.address = {alias}.parent"
            ),
        )
    } else {
        (format!("{alias}.parent"), String::new())
    }
}
