//! Candidate query and Rust-side dedup and ordering for `all_versions=true` word search.
//! Reads GIN indexes on `search_revisions`, joins `objects` and `search_documents` once per
//! distinct address, and avoids a wide PostgreSQL sort on large historical result sets.
use super::title_match::exact_sql;
use super::{WordHit, keep, keep_rev, params};
use crate::node_filter::Bound;
use anyhow::Result;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use tokio_postgres::Transaction;

const TERMS: &str = "(websearch_to_tsquery('simple',$2) || websearch_to_tsquery('english',$2) || websearch_to_tsquery('russian',$2))";

type Key = (String, String, String, i32);

struct MergedVal {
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
    // Without title patterns, doc_matches (rev=-1) and rev_fts (PK) have distinct keys.
    let mut list: Vec<(Key, MergedVal)> = if patterns.is_empty() {
        rows.into_iter()
            .map(|row| {
                let key = (row.get(0), row.get(1), row.get(2), row.get(3));
                let val = MergedVal {
                    exact: row.get(4),
                    item: row.get(5),
                    title: row.get(6),
                    rank: row.get(7),
                    live: row.get(8),
                    present: row.get(9),
                };
                (key, val)
            })
            .collect()
    } else {
        let mut merged: HashMap<Key, MergedVal> = HashMap::with_capacity(rows.len());
        for row in rows {
            let key: Key = (row.get(0), row.get(1), row.get(2), row.get(3));
            let val = MergedVal {
                exact: row.get(4),
                item: row.get(5),
                title: row.get(6),
                rank: row.get(7),
                live: row.get(8),
                present: row.get(9),
            };
            match merged.entry(key) {
                Entry::Occupied(mut slot) => {
                    let e = slot.get_mut();
                    e.exact |= val.exact;
                    e.item |= val.item;
                    if val.title > e.title {
                        e.title = val.title;
                    }
                    if val.rank > e.rank {
                        e.rank = val.rank;
                    }
                    e.live |= val.live;
                    e.present &= val.present;
                }
                Entry::Vacant(slot) => {
                    slot.insert(val);
                }
            }
        }
        merged.into_iter().collect()
    };
    list.sort_unstable_by(|(ka, va), (kb, vb)| {
        vb.exact
            .cmp(&va.exact)
            .then_with(|| vb.rank.total_cmp(&va.rank))
            .then_with(|| vb.live.cmp(&va.live))
            .then_with(|| ka.0.cmp(&kb.0))
            .then_with(|| ka.1.cmp(&kb.1))
            .then_with(|| ka.2.cmp(&kb.2))
            .then_with(|| ka.3.cmp(&kb.3))
    });
    Ok(list
        .into_iter()
        .map(|((workspace, kind, local_id, rev), v)| WordHit {
            workspace,
            kind,
            local_id,
            rev,
            exact: v.exact,
            item: v.item,
            title: v.title,
            present: Some(v.present),
        })
        .collect())
}
