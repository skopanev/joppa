//! Part of `reports`: the rows of joppa.test_results that can still decide a status.
//! Incoming report updates start with Pass 0 (`store_reports_hot.rs`) over only the incoming
//! commits with inline details, large bulk reads (`> 250` tests) start with a 4-report hot pass
//! before widening, and dimension-scoped updates skip reports affecting untouched combinations.
use super::super::reports_dims::{DimTag, ReportDimsMap, expand_commits, possible_dims};
use super::super::reports_prune::{Key, Prune};
use super::*;
use crate::ac_tests::{Boundary, Listed, Report, TestResult};
use std::collections::{HashMap, HashSet};

#[path = "store_reports_hot.rs"]
mod hot_pass;
#[path = "store_reports_read.rs"]
mod reader;
use hot_pass::PassZero;
use reader::{read, remaining_work};

pub(super) const HOT: usize = 4;
pub(super) const HOT_MIN_TESTS: usize = 250;
pub(super) const NEWEST: usize = 32;
pub(super) const PER_TAG: usize = 16;
pub(super) const MAX_FIRST: usize = 128;

/// Loaded `(rows, inline_report_ids, non_inline_addresses)`. Rows from an `inline_report_ids`
/// report whose test keys do not intersect `non_inline_addresses` skip `reports_details::fill`.
pub(super) type RowsOut = (Vec<(i64, TestResult)>, HashSet<i64>, HashSet<String>);

/// The kept rows of `tests` plus inline-details metadata for `reports_details::fill`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn rows(
    client: &impl GenericClient,
    workspace: &str,
    reports: &[Report],
    report_dims: &ReportDimsMap,
    criteria: &[(String, Option<Listed>, Boundary)],
    tests: &[String],
    keys: &[String],
    strict: &[bool],
    reset: bool,
    wanted: Option<&[DimTag]>,
    incoming: &[i64],
) -> Result<RowsOut> {
    let mut prune = Prune::new(reports, criteria, reset);
    let possible: Option<HashMap<i64, Option<Vec<DimTag>>>> = (!keys.is_empty()).then(|| {
        reports
            .iter()
            .map(|r| (r.id, possible_dims(report_dims.get(&r.id), keys)))
            .collect()
    });
    let (mut decided_rows, inline_ids, non_inline, active_tests) = match hot_pass::run(
        client,
        workspace,
        reports,
        report_dims,
        possible.as_ref(),
        tests,
        keys,
        strict,
        wanted,
        incoming,
        &mut prune,
    )
    .await?
    {
        PassZero::Done(out) => return Ok(out),
        PassZero::Continue {
            decided_rows,
            inline_ids,
            non_inline,
            active_tests,
        } => {
            if !decided_rows.is_empty() || !non_inline.is_empty() {
                prune = Prune::new(reports, criteria, reset);
            }
            (decided_rows, inline_ids, non_inline, active_tests)
        }
    };
    if reports.len() <= NEWEST {
        decided_rows.extend(
            read(
                client,
                workspace,
                &active_tests,
                keys,
                None,
                false,
                &mut prune,
            )
            .await?,
        );
        return Ok((decided_rows, inline_ids, non_inline));
    }
    if let Some(possible) = &possible {
        let rest = rows_with_dims(
            client,
            workspace,
            reports,
            possible,
            criteria,
            &active_tests,
            keys,
            strict,
            reset,
            wanted,
            !decided_rows.is_empty(),
            &mut prune,
        )
        .await?;
        decided_rows.extend(rest);
        return Ok((decided_rows, inline_ids, non_inline));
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
        &active_tests,
        keys,
        Some(&first),
        false,
        &mut prune,
    )
    .await?;
    let open: HashSet<&String> = active_tests
        .iter()
        .filter(|t| !prune.decided(t, threshold))
        .collect();
    if open.is_empty() {
        decided_rows.extend(kept);
        return Ok((decided_rows, inline_ids, non_inline));
    }
    kept.retain(|(_, r)| !open.contains(&r.address));
    let open: Vec<String> = open.into_iter().cloned().collect();
    let mut fresh = Prune::new(reports, criteria, reset);
    kept.extend(read(client, workspace, &open, keys, None, false, &mut fresh).await?);
    decided_rows.extend(kept);
    Ok((decided_rows, inline_ids, non_inline))
}

#[allow(clippy::too_many_arguments)]
async fn rows_with_dims<'a>(
    client: &impl GenericClient,
    workspace: &str,
    reports: &'a [Report],
    possible: &HashMap<i64, Option<Vec<DimTag>>>,
    criteria: &[(String, Option<Listed>, Boundary)],
    tests: &[String],
    keys: &[String],
    strict: &[bool],
    reset: bool,
    wanted: Option<&[DimTag]>,
    ran_hot: bool,
    prune: &mut Prune<'a>,
) -> Result<Vec<(i64, TestResult)>> {
    let mut sorted: Vec<&Report> = reports.iter().collect();
    sorted.sort_unstable_by_key(|b| std::cmp::Reverse((b.order, b.received_us)));
    let mut decided_rows: Vec<(i64, TestResult)> = vec![];
    let mut active_tests: Vec<String> = tests.to_vec();
    if !ran_hot && active_tests.len() > HOT_MIN_TESTS && sorted.len() > HOT {
        let hot = expand_commits(reports, sorted.iter().take(HOT).map(|r| r.id));
        if hot.len() < reports.len() {
            let mut hot_rows = read(
                client,
                workspace,
                &active_tests,
                keys,
                Some(&hot),
                true,
                prune,
            )
            .await?;
            let hot_set: HashSet<i64> = hot.iter().copied().collect();
            let (open, _) = remaining_work(
                reports,
                possible,
                &hot_set,
                &active_tests,
                strict,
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
    let first = hot_pass::seed_first(reports, &sorted, possible, strict, wanted);
    if first.len() >= reports.len() {
        decided_rows
            .extend(read(client, workspace, &active_tests, keys, None, false, prune).await?);
        return Ok(decided_rows);
    }
    let mut kept = read(
        client,
        workspace,
        &active_tests,
        keys,
        Some(&first),
        true,
        prune,
    )
    .await?;
    let first_set: HashSet<i64> = first.iter().copied().collect();
    let (open, mut needed) = remaining_work(
        reports,
        possible,
        &first_set,
        &active_tests,
        strict,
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
