//! Memoized direct-clause lookups (`data`, `status`, `owner`, `assignee`) for node filters.
//! Pre-narrows filters before expensive secondary queries (`has_tests`, `comment_prefix`,
//! `empty`/`filled`, `children`, `sets`, `not_data`) and shares direct tier matches across the
//! workspace snapshot memo.
use super::{Bound, envelope};
use crate::node_filter::{ASSIGNEE, Kept, NodeFilter, TONE, memo};
use anyhow::Result;
use std::collections::{BTreeSet, HashSet};
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

/// Candidate set limit for narrowing direct lookups by primary key before using workspace memo.
const DIRECT_SCOPE_LIMIT: usize = 200;

/// Rebuild `envelope::Data` from the stored fields of `bound`.
pub(super) fn env(bound: &Bound) -> envelope::Data {
    envelope::Data {
        text: bound.data.clone(),
        key: bound.combination.clone(),
        envelope: bound.envelope,
        computed: bound.computed,
    }
}

/// Narrow a tier or branch filter to `outer_kinds`. Returns `None` when kinds are disjoint.
pub(super) fn inherit_kinds(
    filter: &NodeFilter,
    outer_kinds: Option<&[String]>,
) -> Option<NodeFilter> {
    let Some(outer) = outer_kinds else {
        return Some(filter.clone());
    };
    let mut eff = filter.clone();
    eff.kinds = match &filter.kinds {
        None => Some(outer.to_vec()),
        Some(inner) => {
            let kept: Vec<String> = inner
                .iter()
                .filter(|k| outer.iter().any(|o| o == *k))
                .cloned()
                .collect();
            if kept.is_empty() {
                return None;
            }
            Some(kept)
        }
    };
    Some(eff)
}

/// The nodes of `remaining` that the address set and kinds of `bound` keep.
pub(super) fn taken(bound: &Bound, remaining: &BTreeSet<String>) -> Vec<String> {
    let own: Option<HashSet<&String>> = bound.descendants.as_ref().map(|d| d.iter().collect());
    let kinds = bound.filter.kinds.as_deref();
    remaining
        .iter()
        .filter(|a| own.as_ref().is_none_or(|s| s.contains(*a) != bound.exclude))
        .filter(|a| {
            kinds.is_none_or(|ks| {
                a.split_once(':')
                    .is_some_and(|(k, _)| ks.iter().any(|w| w == k))
            })
        })
        .cloned()
        .collect()
}

/// True when the remaining SQL clause of `bound` adds nothing beyond `outer` and `taken`.
pub(super) fn set_only(bound: &Bound, outer: &Bound) -> bool {
    let (f, o) = (&bound.filter, &outer.filter);
    let tones = f.statuses == o.statuses && bound.combination == outer.combination;
    let assignee = f.assignee.as_deref().is_none_or(str::is_empty) || f.assignee == o.assignee;
    !bound.roots
        && (f.statuses.is_none() || tones)
        && (f.owner.is_none() || f.owner == o.owner)
        && assignee
        && (bound.data.is_none() || bound.data == outer.data)
}

/// Return `outer`'s address set directly when `walk()` or `direct::pre_narrow` already
/// enforced presence, kinds, and all SQL clauses.
pub(super) fn exact_set(outer: &Bound) -> Option<Vec<String>> {
    if outer.exclude || outer.roots {
        return None;
    }
    if outer.direct_applied {
        return outer.descendants.clone();
    }
    let f = &outer.filter;
    let walked =
        f.parent.as_deref().is_some_and(|p| p != "*") || f.parents.is_some() || f.depth.is_some();
    let ready = walked
        && f.statuses.is_none()
        && f.owner.is_none()
        && f.assignee.as_deref().is_none_or(str::is_empty)
        && outer.data.is_none();
    ready.then(|| outer.descendants.clone()).flatten()
}

/// True when `filter` sets a direct column or JSONB clause (`data`, `status`, `owner`, or
/// non-empty `assignee`).
pub(super) fn has_direct(f: &NodeFilter) -> bool {
    f.data.is_some()
        || f.statuses.is_some()
        || f.owner.is_some()
        || f.assignee.as_deref().is_some_and(|a| !a.is_empty())
}

/// True when `filter` runs any secondary set query in `node_filter_keep`.
pub(super) fn has_secondary(f: &NodeFilter) -> bool {
    f.keeps()
        || f.sets.is_set()
        || f.changed.is_some()
        || f.range.is_some()
        || f.empty.is_some()
        || f.filled.is_some()
        || !f.children.is_empty()
        || f.blocked.is_some()
}

/// Narrow `start` by direct clauses before secondary filters run. Returns `(kept, true)` when
/// direct clauses ran and were intersected into `kept`, or `(start, false)` when skipped.
pub(super) async fn pre_narrow(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    archived: bool,
    env: &envelope::Data,
    mut start: Kept,
    within: Option<&BTreeSet<String>>,
) -> Result<(Kept, bool)> {
    if !has_direct(filter) || !has_secondary(filter) {
        return Ok((start, false));
    }
    if let (Some(own), Some(outer)) = (start.set.as_mut().filter(|_| !start.exclude), within) {
        own.retain(|a| outer.contains(a));
    }
    let scope = start.only().or(within);
    if scope.is_some_and(BTreeSet::is_empty) {
        return Ok((
            Kept {
                set: Some(BTreeSet::new()),
                exclude: false,
            },
            true,
        ));
    }
    let hits = addresses(client, workspace, archived, filter, env, scope).await?;
    Ok((start.keep(hits), true))
}

/// Return matching addresses for the direct predicates of `filter` (and its `kinds`),
/// optionally narrowed to `scope` when small, otherwise reusing the shared snapshot memo.
pub(super) async fn addresses(
    client: &impl GenericClient,
    workspace: &str,
    archived: bool,
    filter: &NodeFilter,
    env: &envelope::Data,
    scope: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let assignee = filter.assignee.as_deref().filter(|a| !a.is_empty());
    let key = format!(
        "direct {workspace} {archived} {:?} {:?} {:?} {:?} {:?}",
        filter.kinds, filter.statuses, filter.owner, assignee, env.text,
    );
    let full = Box::pin(query(client, workspace, archived, filter, env, None));
    let narrow = Box::pin(query(client, workspace, archived, filter, env, scope));
    memo::cached_within(key, scope, DIRECT_SCOPE_LIMIT, full, narrow).await
}

/// Run the direct SQL predicate with only active conditions and single-kind equality so
/// PostgreSQL keeps `objects_kind`, `objects_data_contains`, `objects_tone`, and PK indexes.
async fn query(
    client: &impl GenericClient,
    workspace: &str,
    archived: bool,
    filter: &NodeFilter,
    env: &envelope::Data,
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
    if let Some(kinds) = &filter.kinds {
        if let [one] = kinds.as_slice() {
            params.push(one);
            sql.push_str(&format!(" AND o.kind=${}", params.len()));
        } else {
            params.push(kinds);
            sql.push_str(&format!(" AND o.kind=ANY(${}::text[])", params.len()));
        }
    }
    if let Some(ref owner) = filter.owner {
        params.push(owner);
        sql.push_str(&format!(" AND o.owner=${}::text", params.len()));
    }
    let assignee = filter.assignee.as_deref().filter(|a| !a.is_empty());
    if let Some(ref assignee) = assignee {
        params.push(assignee);
        sql.push_str(&format!(" AND {ASSIGNEE}=${}::text", params.len()));
    }
    let mut data_idx = None;
    if let Some(ref text) = env.text {
        params.push(text);
        let d = params.len();
        data_idx = Some(d);
        let d_ref = format!("${d}");
        if env.envelope {
            sql.push_str(&format!(
                " AND ({d_ref}::text::jsonb->'data' IS NULL OR o.document->'data' @> ({d_ref}::text::jsonb->'data')){} AND NOT EXISTS (SELECT 1 FROM jsonb_each_text({d_ref}::text::jsonb->'combination') c WHERE o.dims ? c.key AND NOT (o.dims->c.key) ? c.value)",
                crate::computed_fields::filter_clause(&d_ref, env.computed)
            ));
        } else {
            sql.push_str(&format!(" AND o.document->'data' @> {d_ref}::text::jsonb"));
        }
    }
    if let Some(ref statuses) = filter.statuses {
        params.push(statuses);
        let s = params.len();
        match (env.key.as_ref(), data_idx) {
            (Some(_), Some(d)) => sql.push_str(&format!(
                " AND COALESCE(o.dim_tones->>(${d}::text::jsonb->>'key'),{TONE})=ANY(${s}::text[])"
            )),
            _ => sql.push_str(&format!(" AND {TONE}=ANY(${s}::text[])")),
        }
    }
    let rows = client.query(&sql, &params).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}
