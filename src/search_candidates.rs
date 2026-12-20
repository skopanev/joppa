//! The candidate queries of a search: the counts of the index, the word and exact matches,
//! and the 100 nearest vectors. Each query keeps only the objects that the node filters keep
//! (src/node_filter.rs), so `total` and the cursor count the same results.
use crate::embeddings::PROFILE;
use crate::node_filter::Bound;
use anyhow::Result;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Row, Transaction};

#[path = "search_titles.rs"]
mod title_match;
pub(super) use title_match::title_boost;
use title_match::title_patterns;

/// A revision row that the current document already covers is not a candidate. The join reads
/// the primary keys of both tables, so the nearest query checks only the rows that it orders.
const COVERED: &str = "EXISTS(SELECT 1 FROM joppa.objects o JOIN joppa.search_documents c ON c.workspace=o.workspace AND c.kind=o.kind AND c.local_id=o.local_id WHERE o.workspace=r.workspace AND o.address=r.address AND o.revision=r.revision)";

/// An embedded row of the current profile ($2).
const EMBEDDED: &str = "embedding IS NOT NULL AND embedding_profile=$2";

/// The filter of the rows of one table alias: `$flag` is true when a filter can drop a row,
/// and the clause of the node filters starts at `$first`.
pub(super) fn keep(alias: &str, flag: usize, bound: &Bound, first: usize) -> String {
    format!(
        "(NOT ${flag}::boolean OR EXISTS(SELECT 1 FROM joppa.objects o WHERE o.workspace={alias}.workspace AND o.address={alias}.kind||':'||{alias}.local_id AND {}))",
        bound.clause(first)
    )
}

/// The filter of the revision rows: the object of a revision has the address of the row.
fn keep_rev(flag: usize, bound: &Bound, first: usize) -> String {
    keep("r", flag, bound, first)
        .replace("o.address=r.kind||':'||r.local_id", "o.address=r.address")
}

fn params<'a>(
    head: Vec<&'a (dyn ToSql + Sync)>,
    narrows: &'a bool,
    bound: &'a Bound,
) -> Vec<&'a (dyn ToSql + Sync)> {
    let mut all = head;
    all.push(narrows);
    all.extend(bound.params());
    all
}

/// The number of indexed and of embedded current documents that the filters keep.
/// Historical revisions serve full-text search only and hold no vectors.
pub(super) async fn counts(
    tx: &Transaction<'_>,
    scope: &[String],
    bound: &Bound,
) -> Result<(i64, i64)> {
    let d = keep("d", 3, bound, 4);
    let row = tx
        .query_one(
            &format!(
                "SELECT count(*) AS n,count(*) FILTER (WHERE {EMBEDDED}) AS e FROM joppa.search_documents d WHERE workspace=ANY($1) AND {d}"
            ),
            &params(vec![&scope, &PROFILE], &bound.narrows(), bound),
        )
        .await?;
    Ok((row.get(0), row.get(1)))
}

/// The word matches, the exact item ID and the exact address or local ID, best first. Each
/// row gives workspace, kind, local ID, revision (-1 for the current document), exact, item and title.
pub(super) async fn words(
    tx: &Transaction<'_>,
    scope: &[String],
    query: &str,
    all_versions: bool,
    bound: &Bound,
) -> Result<Vec<Row>> {
    let (d, r) = (keep("d", 3, bound, 4), keep_rev(3, bound, 4));
    let patterns = title_patterns(query);
    let pat_start = 12;
    let title_clause = |alias: &str| -> String {
        patterns
            .iter()
            .enumerate()
            .map(|(i, _)| format!("lower({alias}.title) LIKE ${}::text", pat_start + i))
            .collect::<Vec<_>>()
            .join(" OR ")
    };
    let terms = "(websearch_to_tsquery('simple',$2) || websearch_to_tsquery('english',$2) || websearch_to_tsquery('russian',$2))";
    let doc_titles = if patterns.is_empty() {
        String::new()
    } else {
        format!(
            "UNION ALL
      SELECT d.workspace,d.kind,d.local_id,-1,false,false,0::real,d.title FROM joppa.search_documents d
      WHERE d.workspace=ANY($1) AND {d} AND ({})",
            title_clause("d")
        )
    };
    let rev_titles = if patterns.is_empty() {
        String::new()
    } else {
        format!(
            "UNION ALL
      SELECT r.workspace,r.kind,r.local_id,r.revision,false,false,0::real,r.title FROM joppa.search_revisions r
      WHERE r.workspace=ANY($1) AND {r} AND ({}) AND NOT {COVERED}",
            title_clause("r")
        )
    };
    let revisions = if all_versions {
        format!(
            "UNION ALL
      SELECT r.workspace,r.kind,r.local_id,r.revision,false,false,ts_rank_cd(r.terms,{terms}),r.title FROM joppa.search_revisions r
      WHERE r.workspace=ANY($1) AND {r} AND r.terms @@ {terms} AND NOT {COVERED}
      {rev_titles}"
        )
    } else {
        String::new()
    };
    let exact_branches = if !query.trim().contains(char::is_whitespace) {
        format!(
            "UNION ALL
      SELECT d.workspace,d.kind,d.local_id,-1,true,true,0::real,d.title FROM joppa.item_ids i LEFT JOIN joppa.object_aliases a ON a.workspace=i.workspace AND a.address=i.kind||':'||i.local_id JOIN joppa.search_documents d
      ON d.workspace=i.workspace AND d.kind=COALESCE(split_part(a.target,':',1),i.kind) AND d.local_id=COALESCE(split_part(a.target,':',2),i.local_id)
      WHERE i.id=joppa.short_item_id($2) AND d.workspace=ANY($1) AND {d}
      UNION ALL
      SELECT d.workspace,d.kind,d.local_id,-1,true,false,0::real,d.title FROM joppa.search_documents d
      WHERE d.workspace=ANY($1) AND {d}
        AND (d.kind||':'||d.local_id=COALESCE((SELECT target FROM joppa.object_aliases WHERE workspace=d.workspace AND address=$2),$2)
          OR ($2 ~ '^[a-z0-9]{{8}}$' AND (d.local_id=$2 OR d.kind||':'||d.local_id IN (SELECT target FROM joppa.object_aliases WHERE workspace=d.workspace AND split_part(address,':',2)=$2))))"
        )
    } else {
        String::new()
    };
    let live_first = if all_versions {
        "EXISTS(SELECT 1 FROM joppa.search_documents c WHERE c.workspace=matches.workspace AND c.kind=matches.kind AND c.local_id=matches.local_id) DESC,"
    } else {
        ""
    };
    let sql = format!(
        "WITH matches AS (
      SELECT d.workspace,d.kind,d.local_id,-1 AS rev,false AS exact,false AS item,ts_rank_cd(d.terms,{terms}) AS rank,d.title AS title FROM joppa.search_documents d
      WHERE (d.workspace||'')=ANY($1) AND {d} AND d.terms @@ {terms}
      {doc_titles}
      {revisions}
      {exact_branches})
      SELECT workspace,kind,local_id,rev,bool_or(exact),bool_or(item),COALESCE(max(title),'') FROM matches GROUP BY workspace,kind,local_id,rev
      ORDER BY bool_or(exact) DESC,max(rank) DESC,{live_first}workspace,kind,local_id,rev"
    );
    if !all_versions {
        tx.batch_execute("SET LOCAL enable_seqscan = off").await?;
    }
    let narrows = bound.narrows();
    let mut args = params(vec![&scope, &query], &narrows, bound);
    for pat in &patterns {
        args.push(pat);
    }
    let rows = tx.query(&sql, &args).await;
    if !all_versions {
        let _ = tx.batch_execute("SET LOCAL enable_seqscan = on").await;
    }
    Ok(rows?)
}

/// The title of each key: the current document, else the revision.
pub(super) async fn titles(
    tx: &Transaction<'_>,
    keys: &str,
    all_versions: bool,
) -> Result<Vec<Row>> {
    Ok(tx.query("SELECT k.workspace,k.kind,k.id,k.rev,COALESCE(d.title,r.title,'') FROM jsonb_to_recordset($1::text::jsonb) AS k(workspace text,kind text,id text,rev int)
      LEFT JOIN joppa.search_documents d ON k.rev<0 AND d.workspace=k.workspace AND d.kind=k.kind AND d.local_id=k.id
      LEFT JOIN joppa.search_revisions r ON $2::boolean AND k.rev>=0 AND r.workspace=k.workspace AND r.address=k.kind||':'||k.id AND r.revision=k.rev", &[&keys, &all_versions]).await?)
}

/// The 100 nearest current-document vectors by cosine distance, nearest first.
/// The query reads the HNSW index (`search_documents_embedding_hnsw`) with sequential and
/// bitmap scans disabled so narrow filters keep the index. Historical revisions hold no
/// vectors and match through full-text and title search.
pub(super) async fn nearest(
    tx: &Transaction<'_>,
    scope: &[String],
    vector: &str,
    bound: &Bound,
) -> Result<Vec<Row>> {
    // Narrow single-workspace filter sets rank directly by PK instead of walking the HNSW graph.
    if scope.len() == 1
        && let Some((ws, addrs)) = bound.narrow_addresses(500)
        && ws == scope[0]
    {
        if addrs.is_empty() {
            return Ok(vec![]);
        }
        let sql = format!(
            "SELECT d.workspace,d.kind,d.local_id,-1 AS rev
            FROM unnest($4::text[]) u(addr)
            JOIN joppa.search_documents d
              ON d.workspace=$1 AND d.kind=split_part(u.addr,':',1) AND d.local_id=substr(u.addr,strpos(u.addr,':')+1)
            WHERE d.embedding IS NOT NULL AND d.embedding_profile=$2
              AND EXISTS(SELECT 1 FROM joppa.objects o WHERE o.workspace=d.workspace AND o.address=u.addr AND {})
            ORDER BY d.embedding <=> $3::text::vector,d.workspace,d.kind,d.local_id LIMIT 100",
            bound.clause(5)
        );
        let addrs: Vec<&str> = addrs.iter().map(String::as_str).collect();
        let mut args: Vec<&(dyn ToSql + Sync)> = vec![&ws, &PROFILE, &vector, &addrs];
        args.extend(bound.params());
        return Ok(tx.query(&sql, &args).await?);
    }
    let d = keep("d", 4, bound, 5);
    tx.batch_execute(
        "SET LOCAL hnsw.ef_search = 100; SET LOCAL hnsw.iterative_scan = strict_order; SET LOCAL hnsw.max_scan_tuples = 1000000",
    )
    .await?;
    tx.batch_execute("SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off")
        .await?;
    let rows = tx.query(&format!("SELECT workspace,kind,local_id,rev FROM (
        (SELECT d.workspace,d.kind,d.local_id,-1 AS rev,d.embedding <=> $3::text::vector AS distance FROM joppa.search_documents d
        WHERE d.workspace=ANY($1) AND {d} AND d.embedding IS NOT NULL AND d.embedding_profile=$2
        ORDER BY d.embedding <=> $3::text::vector LIMIT 200)
      ) c ORDER BY distance,workspace,kind,local_id,rev LIMIT 100"),
      &params(vec![&scope, &PROFILE, &vector], &bound.narrows(), bound)).await;
    let _ = tx
        .batch_execute("SET LOCAL enable_seqscan = on; SET LOCAL enable_bitmapscan = on")
        .await;
    Ok(rows?)
}

#[cfg(test)]
#[path = "search_candidates_tests.rs"]
mod tests;
