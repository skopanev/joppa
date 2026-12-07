//! Part of `reports`: the rows of joppa.test_results that can still decide a status. A large
//! workspace has hundreds of thousands of results, so the rows stream, newest first, and each
//! keeps only what decides a status: the report, the test, the status, the status name and
//! the `keys` of its fields (the dimensions).
//!
//! Without dimensions, the rows of the 32 newest reports come first, with every report of
//! their commits. A test whose best counted row in each boundary is at least as new as the
//! 32nd report is decided: an older report has an older commit, so none of its rows can
//! decide (reports_prune.rs). Only the other tests read their whole history.
use super::*;
use crate::ac_tests::{Boundary, Listed, Report, TestResult};
use std::collections::HashSet;

/// The newest reports that the first read takes.
const NEWEST: usize = 32;

/// The kept rows of `tests`: (report, result).
pub(super) async fn rows(
    client: &impl GenericClient,
    workspace: &str,
    reports: &[Report],
    criteria: &[(String, Option<Listed>, Boundary)],
    tests: &[String],
    keys: &[String],
    reset: bool,
) -> Result<Vec<(i64, TestResult)>> {
    let mut prune = super::super::reports_prune::Prune::new(reports, criteria, reset);
    if !keys.is_empty() || reports.len() <= NEWEST {
        return read(client, workspace, tests, keys, None, &mut prune).await;
    }
    let key = |r: &Report| (r.order, r.received_us);
    let mut order: Vec<(i64, i64)> = reports.iter().map(key).collect();
    order.sort_unstable_by(|a, b| b.cmp(a));
    let threshold = order[NEWEST - 1];
    let newest: HashSet<&str> = reports
        .iter()
        .filter(|r| key(r) >= threshold && !r.commit.is_empty())
        .map(|r| r.commit.as_str())
        .collect();
    let first: Vec<i64> = reports
        .iter()
        .filter(|r| key(r) >= threshold || newest.contains(r.commit.as_str()))
        .map(|r| r.id)
        .collect();
    let mut kept = read(client, workspace, tests, keys, Some(&first), &mut prune).await?;
    let open: HashSet<&String> = tests
        .iter()
        .filter(|t| !prune.decided(t, threshold))
        .collect();
    if open.is_empty() {
        return Ok(kept);
    }
    kept.retain(|(_, r)| !open.contains(&r.address));
    let open: Vec<String> = open.into_iter().cloned().collect();
    let mut fresh = super::super::reports_prune::Prune::new(reports, criteria, reset);
    kept.extend(read(client, workspace, &open, keys, None, &mut fresh).await?);
    Ok(kept)
}

/// Stream the rows of `tests`, of the reports `only` or of every report, newest report first,
/// and keep the rows that `prune` keeps.
async fn read(
    client: &impl GenericClient,
    workspace: &str,
    tests: &[String],
    keys: &[String],
    only: Option<&[i64]>,
    prune: &mut super::super::reports_prune::Prune<'_>,
) -> Result<Vec<(i64, TestResult)>> {
    // One dimension reads its field directly, with no jsonb_each for each row. The text is
    // the same as the aggregate of that one key.
    let dims = match keys.len() {
        0 => "CASE WHEN cardinality($3::text[])>0 THEN NULL END",
        1 => {
            "CASE WHEN t.fields ? ($3::text[])[1] THEN jsonb_build_object(($3::text[])[1],t.fields->($3::text[])[1])::text END"
        }
        _ => {
            "(SELECT jsonb_object_agg(key,value) FROM jsonb_each(t.fields) WHERE key=ANY($3))::text"
        }
    };
    let sql = format!(
        "SELECT t.report_id,t.address,t.status,t.status_name,{dims} FROM joppa.test_results t JOIN joppa.test_reports r ON r.id=t.report_id WHERE r.workspace=$1 AND r.default_branch AND NOT r.dirty AND t.address=ANY($2) AND ($4::bigint[] IS NULL OR t.report_id=ANY($4)) ORDER BY t.report_id DESC, t.ctid"
    );
    let params: [&(dyn tokio_postgres::types::ToSql + Sync); 4] =
        [&workspace, &tests, &keys, &only];
    let rows = client.query_raw(&sql, params).await?;
    futures_util::pin_mut!(rows);
    let mut results = vec![];
    while let Some(r) = futures_util::TryStreamExt::try_next(&mut rows).await? {
        let fields = r.get::<_, Option<String>>(4);
        let (report, address, status): (i64, &str, &str) = (r.get(0), r.get(1), r.get(2));
        if !prune.keep(report, address, fields.as_deref(), status) {
            continue;
        }
        let result = TestResult {
            address: r.get(1),
            status: r.get(2),
            duration_ms: None,
            message: None,
            status_name: r.get(3),
            fields: fields.and_then(|f| serde_json::from_str(&f).ok()),
        };
        results.push((r.get(0), result));
    }
    Ok(results)
}
