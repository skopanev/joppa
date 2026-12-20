//! Candidate query and Rust-side dedup and ordering for `all_versions=true` word search.
//! Reads GIN indexes on `search_revisions`, joins `objects` and `search_documents` once per
//! distinct address, and avoids a wide PostgreSQL sort on large historical result sets.
use super::title_match::exact_sql;
use super::{WordHit, keep, keep_rev, params};
use crate::node_filter::Bound;
use anyhow::Result;
use std::collections::HashMap;
use tokio_postgres::Transaction;

const TERMS: &str = "(websearch_to_tsquery('simple',$2) || websearch_to_tsquery('english',$2) || websearch_to_tsquery('russian',$2))";

struct Merged {
    workspace: String,
    kind: String,
    local_id: String,
    rev: i32,
    exact: bool,
    item: bool,
    title: String,
    rank: f32,
    live: bool,
    present: bool,
}

fn title_clause(alias: &str, patterns: &[String], pat_start: usize) -> String {
    patterns
        .iter()
        .enumerate()
        .map(|(i, _)| format!("lower({alias}.title) LIKE ${}::text", pat_start + i))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Run the `all_versions=true` candidate query and return word hits ordered by exact, rank,
/// live-first, workspace, kind, local ID, and revision.
pub(super) async fn words(
    tx: &Transaction<'_>,
    scope: &[String],
    query: &str,
    bound: &Bound,
    patterns: &[String],
) -> Result<Vec<WordHit>> {
    let (d, r) = (keep("d", 3, bound, 4), keep_rev(3, bound, 4));
    let pat_start = 12;
    let doc_titles = if patterns.is_empty() {
        String::new()
    } else {
        format!(
            "UNION ALL
      SELECT d.workspace,d.kind,d.local_id,-1,false,false,0::real,d.title FROM joppa.search_documents d
      WHERE (d.workspace||'')=ANY($1) AND {d} AND ({})",
            title_clause("d", patterns, pat_start)
        )
    };
    let rev_titles = if patterns.is_empty() {
        String::new()
    } else {
        format!(
            "UNION ALL
      SELECT r.workspace,r.kind,r.local_id,r.address,r.revision,r.title,0::real AS rank FROM joppa.search_revisions r
      WHERE (r.workspace||'')=ANY($1) AND {r} AND ({})",
            title_clause("r", patterns, pat_start)
        )
    };
    let exact_branches = exact_sql(query, &d);
    let sql = format!(
        "WITH rev_fts AS MATERIALIZED (
      SELECT r.workspace,r.kind,r.local_id,r.address,r.revision,r.title FROM joppa.search_revisions r
      WHERE (r.workspace||'')=ANY($1) AND {r} AND r.terms @@ {TERMS}
    ), rev_fts_count AS (
      SELECT count(*) AS n FROM rev_fts
    ), rev_all AS MATERIALIZED (
      SELECT x.workspace,x.kind,x.local_id,x.address,x.revision,x.title,
        CASE WHEN (SELECT n FROM rev_fts_count)<=250
          THEN ts_rank_cd((SELECT r.terms FROM joppa.search_revisions r WHERE r.workspace=x.workspace AND r.address=x.address AND r.revision=x.revision),{TERMS})
          WHEN trim(lower($2))<>'' AND position(trim(lower($2)) in lower(x.title))>0 THEN 0.01::real
          ELSE 0.001::real
        END AS rank
      FROM rev_fts x
      {rev_titles}
    ), rev_meta AS MATERIALIZED (
      SELECT a.workspace,a.address,o.revision AS live_rev,o.present IS NOT FALSE AS present,(d.workspace IS NOT NULL) AS has_doc
      FROM (SELECT DISTINCT workspace,address,kind,local_id FROM rev_all) a
      LEFT JOIN joppa.objects o ON o.workspace=a.workspace AND o.address=a.address
      LEFT JOIN joppa.search_documents d ON d.workspace=a.workspace AND d.kind=a.kind AND d.local_id=a.local_id
    ), doc_matches AS (
      SELECT d.workspace,d.kind,d.local_id,-1 AS rev,bool_or(d.exact) AS exact,bool_or(d.item) AS item,max(d.rank) AS rank,COALESCE(max(d.title),'') AS title
      FROM (
        SELECT d.workspace,d.kind,d.local_id,-1 AS rev,false AS exact,false AS item,ts_rank_cd(d.terms,{TERMS}) AS rank,d.title AS title
        FROM joppa.search_documents d
        WHERE (d.workspace||'')=ANY($1) AND {d} AND d.terms @@ {TERMS}
        {doc_titles}
        {exact_branches}
      ) d
      GROUP BY d.workspace,d.kind,d.local_id
    )
    SELECT d.workspace,d.kind,d.local_id,d.rev,d.exact,d.item,d.title,d.rank,true AS live,COALESCE(o.present,true) AS present
    FROM doc_matches d
    LEFT JOIN joppa.objects o ON o.workspace=d.workspace AND o.address=d.kind||':'||d.local_id
    UNION ALL
    SELECT r.workspace,r.kind,r.local_id,r.revision,false,false,COALESCE(r.title,''),r.rank,m.has_doc,m.present
    FROM rev_all r
    JOIN rev_meta m ON m.workspace=r.workspace AND m.address=r.address
    WHERE NOT COALESCE(m.has_doc AND m.live_rev=r.revision,false)"
    );
    tx.batch_execute(
        "SET LOCAL enable_seqscan = off; SET LOCAL jit = off; SET LOCAL work_mem = '32MB'",
    )
    .await?;
    let narrows = bound.narrows();
    let mut args = params(vec![&scope, &query], &narrows, bound);
    for pat in patterns {
        args.push(pat);
    }
    let rows = tx.query(&sql, &args).await;
    let _ = tx
        .batch_execute("SET LOCAL enable_seqscan = on; SET LOCAL jit = on")
        .await;
    let rows = rows?;
    let mut merged: HashMap<(String, String, String, i32), Merged> =
        HashMap::with_capacity(rows.len());
    for row in rows {
        let workspace: String = row.get(0);
        let kind: String = row.get(1);
        let local_id: String = row.get(2);
        let rev: i32 = row.get(3);
        let exact: bool = row.get(4);
        let item: bool = row.get(5);
        let title: String = row.get(6);
        let rank: f32 = row.get(7);
        let live: bool = row.get(8);
        let present: bool = row.get(9);
        let key = (workspace.clone(), kind.clone(), local_id.clone(), rev);
        merged
            .entry(key)
            .and_modify(|e| {
                e.exact |= exact;
                e.item |= item;
                if title > e.title {
                    e.title = title.clone();
                }
                if rank > e.rank {
                    e.rank = rank;
                }
                e.live |= live;
                e.present &= present;
            })
            .or_insert(Merged {
                workspace,
                kind,
                local_id,
                rev,
                exact,
                item,
                title,
                rank,
                live,
                present,
            });
    }
    let mut list: Vec<Merged> = merged.into_values().collect();
    list.sort_unstable_by(|a, b| {
        b.exact
            .cmp(&a.exact)
            .then_with(|| b.rank.total_cmp(&a.rank))
            .then_with(|| b.live.cmp(&a.live))
            .then_with(|| a.workspace.cmp(&b.workspace))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.local_id.cmp(&b.local_id))
            .then_with(|| a.rev.cmp(&b.rev))
    });
    Ok(list
        .into_iter()
        .map(|m| WordHit {
            workspace: m.workspace,
            kind: m.kind,
            local_id: m.local_id,
            rev: m.rev,
            exact: m.exact,
            item: m.item,
            title: m.title,
            present: Some(m.present),
        })
        .collect())
}
