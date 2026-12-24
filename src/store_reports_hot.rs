//! Incoming-report hot scan (Pass 0) and dimension seed builder for `store_reports_rows`.
use super::super::super::reports_dims::{DimTag, ReportDimsMap, expand_commits, tag_matches};
use super::super::super::reports_prune::{Key, Prune};
use super::reader::{read_inline, remaining_work};
use super::{HOT, HOT_MIN_TESTS, MAX_FIRST, NEWEST, PER_TAG, RowsOut};
use crate::ac_tests::{Report, TestResult};
use crate::store::*;
use std::collections::{HashMap, HashSet};

/// Build the initial report seed for `rows_with_dims`: newest `NEWEST` reports plus up to
/// `PER_TAG` reports per wanted dimension tag, capped at `MAX_FIRST` and commit-expanded.
pub(super) fn seed_first(
    reports: &[Report],
    sorted: &[&Report],
    possible: &HashMap<i64, Option<Vec<DimTag>>>,
    wanted: Option<&[DimTag]>,
) -> Vec<i64> {
    let mut seed: HashSet<i64> = sorted.iter().take(NEWEST).map(|r| r.id).collect();
    let mut seen_per_tag: HashMap<&DimTag, usize> = HashMap::new();
    for r in sorted {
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
    expand_commits(reports, seed.into_iter())
}

/// Pick the minimal incoming/newer commit set when `incoming` sits near the top of `reports`.
fn incoming_hot(
    reports: &[Report],
    report_dims: &ReportDimsMap,
    incoming: &[i64],
    tests_len: usize,
) -> Option<(Vec<i64>, Key, bool)> {
    if incoming.is_empty() {
        return None;
    }
    let key = |r: &Report| (r.order, r.received_us);
    let mut min_key: Option<Key> = None;
    for &id in incoming {
        let k = key(reports.iter().find(|r| r.id == id)?);
        min_key = Some(min_key.map_or(k, |m| m.min(k)));
    }
    let min_key = min_key?;
    let hot = expand_commits(
        reports,
        reports.iter().filter(|r| key(r) >= min_key).map(|r| r.id),
    );
    if hot.is_empty() || hot.len() > HOT {
        return None;
    }
    let total: Option<i64> = hot
        .iter()
        .try_fold(0i64, |acc, id| Some(acc + report_dims.get(id)?.total_rows));
    let scan_all = tests_len > HOT_MIN_TESTS
        && total.is_some_and(|n| n <= (tests_len as i64).saturating_mul(4));
    Some((hot, min_key, scan_all))
}

/// Outcome of Pass 0: either all tests were decided, or residual undecided tests continue to Pass 1.
pub(super) enum PassZero {
    Done(RowsOut),
    Continue {
        decided_rows: Vec<(i64, TestResult)>,
        inline_ids: HashSet<i64>,
        non_inline: HashSet<String>,
        active_tests: Vec<String>,
    },
}

/// Run Pass 0 over incoming/newer commits with inline `message` and `fields`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    client: &impl GenericClient,
    workspace: &str,
    reports: &[Report],
    report_dims: &ReportDimsMap,
    possible: Option<&HashMap<i64, Option<Vec<DimTag>>>>,
    tests: &[String],
    keys: &[String],
    wanted: Option<&[DimTag]>,
    incoming: &[i64],
    prune: &mut Prune<'_>,
) -> Result<PassZero> {
    let Some((hot, min_key, scan_all)) = incoming_hot(reports, report_dims, incoming, tests.len())
    else {
        return Ok(PassZero::Continue {
            decided_rows: vec![],
            inline_ids: HashSet::new(),
            non_inline: HashSet::new(),
            active_tests: tests.to_vec(),
        });
    };
    let filter = (!scan_all).then_some(tests);
    let mut hot_rows = read_inline(
        client,
        workspace,
        &hot,
        filter,
        keys,
        !keys.is_empty(),
        prune,
    )
    .await?;
    let mut inline_ids: HashSet<i64> = hot.iter().copied().collect();
    if hot.len() >= reports.len() {
        return Ok(PassZero::Done((hot_rows, inline_ids, HashSet::new())));
    }
    let open: HashSet<&String> = match possible {
        Some(possible) => {
            let hot_set: HashSet<i64> = hot.iter().copied().collect();
            remaining_work(
                reports,
                possible,
                &hot_set,
                tests,
                keys.len(),
                wanted,
                prune,
            )
            .0
        }
        None => tests
            .iter()
            .filter(|t| !prune.decided(t, min_key))
            .collect(),
    };
    if open.is_empty() {
        return Ok(PassZero::Done((hot_rows, inline_ids, HashSet::new())));
    }
    let non_inline: HashSet<String> = open.iter().map(|s| (*s).clone()).collect();
    let (decided_rows, active_tests) = if open.len() < tests.len() {
        hot_rows.retain(|(_, r)| !open.contains(&r.address));
        (hot_rows, open.into_iter().cloned().collect())
    } else {
        inline_ids.clear();
        (vec![], tests.to_vec())
    };
    Ok(PassZero::Continue {
        decided_rows,
        inline_ids,
        non_inline,
        active_tests,
    })
}
