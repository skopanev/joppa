//! The reports of each workspace in memory. A record only adds reports and receipts, so the
//! number of reports, the newest report, the newest receipt, and the dimension summary count
//! name one list of reports. A status read reloads the list only when this key changes.
use super::reports_dims::{ReportDimsMap, parse};
use super::*;
use crate::ac_tests::Report;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

/// The number of reports, the newest report, the newest receipt, and the summary count.
type Key = (i64, i64, Option<i64>, i64);

/// Cached reports and their per-report field summaries.
pub(super) type Cached = (Arc<Vec<Report>>, Arc<ReportDimsMap>);

/// The kept list of each workspace with its key.
type Kept = HashMap<String, (Key, Cached)>;

static REPORTS: LazyLock<Mutex<Kept>> = LazyLock::new(Default::default);

/// The reports of `workspace` on the default branch that are not dirty, plus field summaries.
pub(super) async fn reports(client: &impl GenericClient, workspace: &str) -> Result<Cached> {
    let sql = "SELECT count(*),COALESCE(max(r.id),0),(SELECT (extract(epoch FROM max(c.received_at))*1000000)::bigint FROM joppa.test_report_receipts c JOIN joppa.test_reports x ON x.id=c.report_id WHERE x.workspace=$1),(SELECT count(*) FROM joppa.test_report_dims d JOIN joppa.test_reports x ON x.id=d.report_id WHERE x.workspace=$1 AND x.default_branch AND NOT x.dirty) FROM joppa.test_reports r WHERE r.workspace=$1 AND r.default_branch AND NOT r.dirty";
    let row = client.query_one(sql, &[&workspace]).await?;
    let key: Key = (row.get(0), row.get(1), row.get(2), row.get(3));
    if let Some((kept, cached)) = REPORTS.lock().unwrap().get(workspace)
        && *kept == key
    {
        return Ok(cached.clone());
    }
    // The receipts aggregate once, and LEFT JOIN reads any stored per-report field summary.
    let sql = "SELECT r.id,r.commit_sha,r.commit_order,(extract(epoch FROM r.received_at)*1000000)::bigint,(extract(epoch FROM greatest(r.received_at,c.last))*1000000)::bigint,r.recorded,d.total_rows,d.fields::text FROM joppa.test_reports r LEFT JOIN (SELECT c.report_id,max(c.received_at) AS last FROM joppa.test_report_receipts c JOIN joppa.test_reports x ON x.id=c.report_id WHERE x.workspace=$1 GROUP BY c.report_id) c ON c.report_id=r.id LEFT JOIN joppa.test_report_dims d ON d.report_id=r.id WHERE r.workspace=$1 AND r.default_branch AND NOT r.dirty";
    let rows = client.query(sql, &[&workspace]).await?;
    let mut list = Vec::with_capacity(rows.len());
    let mut dims = ReportDimsMap::new();
    for r in &rows {
        let id: i64 = r.get(0);
        list.push(Report {
            id,
            commit: r.get(1),
            order: r.get(2),
            received_us: r.get(3),
            receipt_us: r.get(4),
            recorded: r.get(5),
        });
        if let (Some(total), Some(text)) = (r.get::<_, Option<i32>>(6), r.get::<_, Option<&str>>(7))
        {
            dims.insert(id, parse(i64::from(total), text)?);
        }
    }
    let cached = (Arc::new(list), Arc::new(dims));
    let mut kept = REPORTS.lock().unwrap();
    kept.insert(workspace.to_owned(), (key, cached.clone()));
    Ok(cached)
}
