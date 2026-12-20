//! Part of `reports`: the rows of joppa.test_results that can still decide a status. A large
//! workspace has hundreds of thousands of results, so the rows stream, newest first, and each
//! keeps only what decides a status: the report, the test, the status, the status name and
//! the `keys` of its fields (the dimensions).
//!
//! Pass 1 reads only the newest reports (and newest per dimension tag when dimensions are active),
//! expanded to complete commits. Any test already decided for every older report's possible
//! dimension tags skips Pass 2. Only undecided tests read the older reports they still need.
use super::super::reports_dims::{
    DimTag, ReportDimsMap, expand_commits, possible_dims, tag_from_fields,
};
use super::super::reports_prune::{Key, Prune};
use super::*;
use crate::ac_tests::{Boundary, Listed, Report, TestResult};
use std::collections::{HashMap, HashSet};

/// The newest reports that the first read takes.
const NEWEST: usize = 32;
/// Newest reports per extra dimension tag in Pass 1.
const PER_TAG: usize = 16;
/// Upper bound on Pass 1 reports before commit-group expansion.
const MAX_FIRST: usize = 128;

/// The kept rows of `tests`: (report, result).
#[allow(clippy::too_many_arguments)]
pub(super) async fn rows(
    client: &impl GenericClient,
    workspace: &str,
    reports: &[Report],
    report_dims: &ReportDimsMap,
    criteria: &[(String, Option<Listed>, Boundary)],
    tests: &[String],
    keys: &[String],
    reset: bool,
) -> Result<Vec<(i64, TestResult)>> {
    let mut prune = Prune::new(reports, criteria, reset);
    if reports.len() <= NEWEST {
        return read(client, workspace, tests, keys, None, false, &mut prune).await;
    }
    if !keys.is_empty() {
        return rows_with_dims(
            client,
            workspace,
            reports,
            report_dims,
            criteria,
            tests,
            keys,
            reset,
            &mut prune,
        )
        .await;
    }
    let key = |r: &Report| (r.order, r.received_us);
    let mut order: Vec<Key> = reports.iter().map(key).collect();
    order.sort_unstable_by(|a, b| b.cmp(a));
    let threshold = order[NEWEST - 1];
    let first = expand_commits(
        reports,
        reports.iter().filter(|r| key(r) >= threshold).map(|r| r.id),
    );
    let mut kept = read(
        client,
        workspace,
        tests,
        keys,
        Some(&first),
        false,
        &mut prune,
    )
    .await?;
    let open: HashSet<&String> = tests
        .iter()
        .filter(|t| !prune.decided(t, threshold))
        .collect();
    if open.is_empty() {
        return Ok(kept);
    }
    kept.retain(|(_, r)| !open.contains(&r.address));
    let open: Vec<String> = open.into_iter().cloned().collect();
    let mut fresh = Prune::new(reports, criteria, reset);
    kept.extend(read(client, workspace, &open, keys, None, false, &mut fresh).await?);
    Ok(kept)
}

#[allow(clippy::too_many_arguments)]
async fn rows_with_dims(
    client: &impl GenericClient,
    workspace: &str,
    reports: &[Report],
    report_dims: &ReportDimsMap,
    criteria: &[(String, Option<Listed>, Boundary)],
    tests: &[String],
    keys: &[String],
    reset: bool,
    prune: &mut Prune<'_>,
) -> Result<Vec<(i64, TestResult)>> {
    let possible: HashMap<i64, Option<Vec<DimTag>>> = reports
        .iter()
        .map(|r| (r.id, possible_dims(report_dims.get(&r.id), keys)))
        .collect();
    let mut sorted: Vec<&Report> = reports.iter().collect();
    sorted.sort_unstable_by_key(|b| std::cmp::Reverse((b.order, b.received_us)));
    let mut seed: HashSet<i64> = sorted.iter().take(NEWEST).map(|r| r.id).collect();
    let mut seen_per_tag: HashMap<&DimTag, usize> = HashMap::new();
    for r in &sorted {
        let Some(Some(tags)) = possible.get(&r.id) else {
            continue;
        };
        for tag in tags {
            let count = seen_per_tag.entry(tag).or_insert(0);
            if *count < PER_TAG && seed.len() < MAX_FIRST {
                seed.insert(r.id);
                *count += 1;
            }
        }
    }
    let first = expand_commits(reports, seed.into_iter());
    if first.len() >= reports.len() {
        return read(client, workspace, tests, keys, None, false, prune).await;
    }
    let mut kept = read(client, workspace, tests, keys, Some(&first), true, prune).await?;
    let first_set: HashSet<i64> = first.iter().copied().collect();
    let mut unknown_older: Vec<i64> = vec![];
    let mut by_tag: HashMap<&DimTag, (Key, Vec<i64>)> = HashMap::new();
    for r in reports.iter().filter(|r| !first_set.contains(&r.id)) {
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
    let all_none: DimTag = vec![None; keys.len()];
    let mut open: HashSet<&String> = HashSet::new();
    let mut needed: HashSet<i64> = HashSet::new();
    if !unknown_older.is_empty() {
        open.extend(tests.iter());
        needed.extend(unknown_older);
    }
    let mut added_tags: HashSet<&DimTag> = HashSet::new();
    for test in tests {
        for (tag, (max_top, ids)) in &by_tag {
            if !prune.decided_for_tag(test, *max_top, tag, &all_none) {
                open.insert(test);
                if added_tags.insert(*tag) {
                    needed.extend(ids.iter().copied());
                }
            }
        }
    }
    if open.is_empty() {
        return Ok(kept);
    }
    kept.retain(|(_, r)| !open.contains(&r.address));
    let open: Vec<String> = open.into_iter().cloned().collect();
    needed.extend(first_set);
    let subset = expand_commits(reports, needed.into_iter());
    let only = (subset.len() < reports.len()).then_some(subset.as_slice());
    let mut fresh = Prune::new(reports, criteria, reset);
    kept.extend(read(client, workspace, &open, keys, only, false, &mut fresh).await?);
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
