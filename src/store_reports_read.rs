//! Streamed Postgres reader and undecided-work partitioner for `store_reports_rows`.
use super::super::super::reports_dims::{DimTag, tag_from_fields};
use super::super::super::reports_prune::{Key, Prune};
use super::super::*;
use crate::ac_tests::{Report, TestResult};
use std::collections::{HashMap, HashSet};

/// Partition undecided tests and the older report IDs they still need outside `seen_ids`.
#[allow(clippy::too_many_arguments)]
pub(super) fn remaining_work<'a>(
    reports: &[Report],
    possible: &'a HashMap<i64, Option<Vec<DimTag>>>,
    seen_ids: &HashSet<i64>,
    tests: &'a [String],
    strict: &[bool],
    wanted: Option<&[DimTag]>,
    prune: &Prune<'_>,
) -> (HashSet<&'a String>, HashSet<i64>) {
    let mut unknown_older: Vec<i64> = vec![];
    let mut by_tag: HashMap<&DimTag, (Key, Vec<i64>)> = HashMap::new();
    for r in reports.iter().filter(|r| !seen_ids.contains(&r.id)) {
        let Some(top) = prune.top_commit(r.id) else {
            continue;
        };
        match possible.get(&r.id).and_then(Option::as_ref) {
            None => unknown_older.push(r.id),
            Some(tags) => {
                for tag in tags {
                    let entry = by_tag.entry(tag).or_insert_with(|| (top, vec![]));
                    entry.0 = entry.0.max(top);
                    entry.1.push(r.id);
                }
            }
        }
    }
    let all_none: DimTag = vec![None; strict.len()];
    let mut open: HashSet<&'a String> = HashSet::new();
    let mut needed: HashSet<i64> = HashSet::new();
    if !unknown_older.is_empty() {
        open.extend(tests.iter());
        needed.extend(unknown_older);
    }
    let mut added_tags: HashSet<&DimTag> = HashSet::new();
    for test in tests {
        for (tag, (max_top, ids)) in &by_tag {
            if !prune.decided_for_wanted(test, *max_top, tag, strict, wanted, &all_none) {
                open.insert(test);
                if added_tags.insert(*tag) {
                    needed.extend(ids.iter().copied());
                }
            }
        }
    }
    (open, needed)
}

/// Stream the rows of `tests`, of the reports `only` or of every report, newest report first,
/// and keep the rows that `prune` keeps.
pub(super) async fn read(
    client: &impl GenericClient,
    workspace: &str,
    tests: &[String],
    keys: &[String],
    only: Option<&[i64]>,
    track_tags: bool,
    prune: &mut Prune<'_>,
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
        let parsed = if track_tags {
            fields
                .as_deref()
                .and_then(|f| serde_json::from_str::<Value>(f).ok())
        } else {
            None
        };
        let tag = track_tags
            .then(|| tag_from_fields(parsed.as_ref(), keys))
            .flatten();
        let (report, address, status): (i64, &str, &str) = (r.get(0), r.get(1), r.get(2));
        if !prune.keep(report, address, fields.as_deref(), tag.as_ref(), status) {
            continue;
        }
        let fields = if track_tags {
            parsed
        } else {
            fields.and_then(|f| serde_json::from_str(&f).ok())
        };
        results.push((
            r.get(0),
            TestResult {
                address: r.get(1),
                status: r.get(2),
                duration_ms: None,
                message: None,
                status_name: r.get(3),
                fields,
            },
        ));
    }
    Ok(results)
}

/// Format only the dimension keys of `fields` so `Prune` groups rows identically to SQL `dims`.
fn dims_subset(fields: Option<&Value>, keys: &[String]) -> Option<String> {
    let map = fields?.as_object()?;
    if keys.is_empty() {
        return None;
    }
    if keys.len() == 1 {
        let k = &keys[0];
        let v = map.get(k)?;
        return Some(json!({ k: v }).to_string());
    }
    let mut sub = serde_json::Map::new();
    for k in keys {
        if let Some(v) = map.get(k) {
            sub.insert(k.clone(), v.clone());
        }
    }
    (!sub.is_empty()).then(|| Value::Object(sub).to_string())
}

/// Stream incoming hot reports with `message` and full `fields` inline so decided rows skip
/// `reports_details::fill`. When `tests` is `None`, scans by `report_id` and filters via `prune`.
pub(super) async fn read_inline(
    client: &impl GenericClient,
    workspace: &str,
    only: &[i64],
    tests: Option<&[String]>,
    keys: &[String],
    track_tags: bool,
    prune: &mut Prune<'_>,
) -> Result<Vec<(i64, TestResult)>> {
    let (sql, rows) = match tests {
        Some(tests) => {
            let sql = "SELECT t.report_id,t.address,t.status,t.status_name,t.message,t.fields::text FROM joppa.test_results t JOIN joppa.test_reports r ON r.id=t.report_id WHERE r.workspace=$1 AND r.default_branch AND NOT r.dirty AND t.report_id=ANY($2) AND t.address=ANY($3) ORDER BY t.report_id DESC, t.ctid";
            let params: [&(dyn tokio_postgres::types::ToSql + Sync); 3] =
                [&workspace, &only, &tests];
            (sql, client.query_raw(sql, params).await?)
        }
        None => {
            let sql = "SELECT t.report_id,t.address,t.status,t.status_name,t.message,t.fields::text FROM joppa.test_results t JOIN joppa.test_reports r ON r.id=t.report_id WHERE r.workspace=$1 AND r.default_branch AND NOT r.dirty AND t.report_id=ANY($2) ORDER BY t.report_id DESC, t.ctid";
            let params: [&(dyn tokio_postgres::types::ToSql + Sync); 2] = [&workspace, &only];
            (sql, client.query_raw(sql, params).await?)
        }
    };
    let _ = sql;
    futures_util::pin_mut!(rows);
    let mut results = vec![];
    while let Some(r) = futures_util::TryStreamExt::try_next(&mut rows).await? {
        let address: &str = r.get(1);
        if tests.is_none() && !prune.tracks(address) {
            continue;
        }
        let report: i64 = r.get(0);
        let status: &str = r.get(2);
        let fields_text = r.get::<_, Option<String>>(5);
        let parsed = fields_text
            .as_deref()
            .and_then(|f| serde_json::from_str::<Value>(f).ok());
        let dims = dims_subset(parsed.as_ref(), keys);
        let tag = track_tags
            .then(|| tag_from_fields(parsed.as_ref(), keys))
            .flatten();
        if !prune.keep(report, address, dims.as_deref(), tag.as_ref(), status) {
            continue;
        }
        results.push((
            report,
            TestResult {
                address: address.to_owned(),
                status: status.to_owned(),
                duration_ms: None,
                message: r.get(4),
                status_name: r.get(3),
                fields: parsed,
            },
        ));
    }
    Ok(results)
}
