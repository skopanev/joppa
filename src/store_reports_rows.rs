//! Part of `reports`: the rows of joppa.test_results that can still decide a status.
//! Large bulk reads (`> 250` tests) start with a 4-report hot pass (expanded to complete
//! commits) before widening to `NEWEST` + per-tag reports, and dimension-scoped updates skip
//! older reports that only affect untouched combinations.
use super::super::reports_dims::{
    DimTag, ReportDimsMap, expand_commits, possible_dims, tag_matches,
};
use super::super::reports_prune::{Key, Prune};
use super::*;
use crate::ac_tests::{Boundary, Listed, Report, TestResult};
use std::collections::{HashMap, HashSet};

#[path = "store_reports_read.rs"]
mod reader;
use reader::{read, remaining_work};

const HOT: usize = 4;
const HOT_MIN_TESTS: usize = 250;
const NEWEST: usize = 32;
const PER_TAG: usize = 16;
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
    wanted: Option<&[DimTag]>,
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
            wanted,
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
async fn rows_with_dims<'a>(
    client: &impl GenericClient,
    workspace: &str,
    reports: &'a [Report],
    report_dims: &ReportDimsMap,
    criteria: &[(String, Option<Listed>, Boundary)],
    tests: &[String],
    keys: &[String],
    reset: bool,
    wanted: Option<&[DimTag]>,
    prune: &mut Prune<'a>,
) -> Result<Vec<(i64, TestResult)>> {
    let possible: HashMap<i64, Option<Vec<DimTag>>> = reports
        .iter()
        .map(|r| (r.id, possible_dims(report_dims.get(&r.id), keys)))
        .collect();
    let mut sorted: Vec<&Report> = reports.iter().collect();
    sorted.sort_unstable_by_key(|b| std::cmp::Reverse((b.order, b.received_us)));

    // Pass 1A: on bulk sets (>250 tests), check the newest 4 reports first so recently uploaded
    // tests finish without scanning 48-128 older reports.
    let mut decided_rows: Vec<(i64, TestResult)> = vec![];
    let mut active_tests: Vec<String> = tests.to_vec();
    if active_tests.len() > HOT_MIN_TESTS && sorted.len() > HOT {
        let hot = expand_commits(reports, sorted.iter().take(HOT).map(|r| r.id));
        if hot.len() < reports.len() {
            let hot_slice = Some(hot.as_slice());
            let mut hot_rows = read(
                client,
                workspace,
                &active_tests,
                keys,
                hot_slice,
                true,
                prune,
            )
            .await?;
            let hot_set: HashSet<i64> = hot.iter().copied().collect();
            let (open, _) = remaining_work(
                reports,
                &possible,
                &hot_set,
                &active_tests,
                keys.len(),
                wanted,
                prune,
            );
            if open.is_empty() {
                return Ok(hot_rows);
            }
            if open.len() < active_tests.len() {
                hot_rows.retain(|(_, r)| !open.contains(&r.address));
                decided_rows = hot_rows;
                active_tests = open.into_iter().cloned().collect();
            }
            *prune = Prune::new(reports, criteria, reset);
        }
    }

    let mut seed: HashSet<i64> = sorted.iter().take(NEWEST).map(|r| r.id).collect();
    let mut seen_per_tag: HashMap<&DimTag, usize> = HashMap::new();
    for r in &sorted {
        let Some(Some(tags)) = possible.get(&r.id) else {
            continue;
        };
        for tag in tags {
            if let Some(combos) = wanted
                && !combos.iter().any(|c| tag_matches(tag, c))
            {
                continue;
            }
            let count = seen_per_tag.entry(tag).or_insert(0);
            if *count < PER_TAG && seed.len() < MAX_FIRST {
                seed.insert(r.id);
                *count += 1;
            }
        }
    }
    let first = expand_commits(reports, seed.into_iter());
    if first.len() >= reports.len() {
        decided_rows
            .extend(read(client, workspace, &active_tests, keys, None, false, prune).await?);
        return Ok(decided_rows);
    }
    let first_slice = Some(first.as_slice());
    let mut kept = read(
        client,
        workspace,
        &active_tests,
        keys,
        first_slice,
        true,
        prune,
    )
    .await?;
    let first_set: HashSet<i64> = first.iter().copied().collect();
    let (open, mut needed) = remaining_work(
        reports,
        &possible,
        &first_set,
        &active_tests,
        keys.len(),
        wanted,
        prune,
    );
    if open.is_empty() {
        decided_rows.extend(kept);
        return Ok(decided_rows);
    }
    kept.retain(|(_, r)| !open.contains(&r.address));
    let open: Vec<String> = open.into_iter().cloned().collect();
    needed.extend(first_set);
    let subset = expand_commits(reports, needed.into_iter());
    let only = (subset.len() < reports.len()).then_some(subset.as_slice());
    let mut fresh = Prune::new(reports, criteria, reset);
    kept.extend(read(client, workspace, &open, keys, only, false, &mut fresh).await?);
    decided_rows.extend(kept);
    Ok(decided_rows)
}
