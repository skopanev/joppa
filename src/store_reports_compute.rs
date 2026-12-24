//! Part of `reports`: compute criterion statuses from loaded reports and results.
use super::*;
use crate::ac_tests::{Boundary, Listed, Report, TestResult};
use std::collections::{BTreeMap, HashMap, HashSet};

/// The status of each criterion from loaded reports and results. The manual checks decide a
/// criterion without test nodes (manual_checks.rs).
pub(in crate::store) fn compute<'a>(
    criteria: Vec<(String, Option<Listed>, Boundary)>,
    reports: &[Report],
    results: impl IntoIterator<Item = &'a (i64, TestResult)>,
    rules: &crate::result_shape::ResultShape,
    checks: &crate::manual_checks::Checks,
) -> Result<BTreeMap<String, Value>> {
    let (empty_ids, empty_addrs) = (HashSet::new(), HashSet::new());
    let (statuses, _) = compute_with_orders(
        criteria,
        reports,
        results,
        rules,
        checks,
        (&empty_ids, &empty_addrs),
    )?;
    Ok(statuses)
}

#[allow(clippy::type_complexity)]
pub(super) fn compute_with_orders<'a>(
    criteria: Vec<(String, Option<Listed>, Boundary)>,
    reports: &[Report],
    results: impl IntoIterator<Item = &'a (i64, TestResult)>,
    rules: &crate::result_shape::ResultShape,
    checks: &crate::manual_checks::Checks,
    (inline_ids, non_inline): (&HashSet<i64>, &HashSet<String>),
) -> Result<(BTreeMap<String, Value>, BTreeMap<String, Option<i64>>)> {
    // Each criterion reads only the results of its own tests.
    let mut by_test: HashMap<&str, Vec<(i64, &TestResult)>> = HashMap::new();
    for (id, result) in results {
        by_test
            .entry(result.address.as_str())
            .or_default()
            .push((*id, result));
    }
    let index = crate::ac_tests::ReportIndex::new(reports);
    let mut statuses = BTreeMap::new();
    let mut orders = BTreeMap::new();
    for (address, saved, boundary) in criteria {
        let current = saved.as_ref();
        let tests = current.map(|r| r.tests.as_slice()).unwrap_or_default();
        let draft = current.is_some_and(|r| r.draft);
        let keys = current.map(|r| r.keys.as_slice()).unwrap_or_default();
        let status = match current.and_then(|r| r.boundaries.as_ref()) {
            Some(boundaries) => crate::test_nodes::combine(
                tests
                    .iter()
                    .zip(boundaries)
                    .zip(keys)
                    .map(|((test, b), keys)| {
                        let own: Vec<(i64, TestResult)> = keys
                            .iter()
                            .flat_map(|key| by_test.get(key.as_str()).into_iter().flatten())
                            .map(|(id, row)| {
                                (
                                    *id,
                                    TestResult {
                                        address: test.clone(),
                                        ..(*row).clone()
                                    },
                                )
                            })
                            .collect();
                        crate::ac_tests::criterion_status_indexed(
                            std::slice::from_ref(test),
                            false,
                            *b,
                            &index,
                            &own,
                            rules,
                        )
                    })
                    .collect(),
            ),
            None => {
                let own: Vec<(i64, TestResult)> = tests
                    .iter()
                    .flat_map(|test| by_test.get(test.as_str()).into_iter().flatten())
                    .map(|(id, row)| (*id, (*row).clone()))
                    .collect();
                crate::ac_tests::criterion_status_indexed(
                    tests, draft, boundary, &index, &own, rules,
                )
            }
        };
        let manual = tests
            .is_empty()
            .then(|| checks.decide(&address, boundary, rules.reset_on_change));
        let (status, manual) = match manual.flatten() {
            Some((manual, expires)) => (manual, Some(expires)),
            None => (status, None),
        };
        orders.insert(address.clone(), status.oldest_order);
        let names: Vec<Vec<String>> = match current.and_then(|r| r.boundaries.as_ref()) {
            Some(_) => keys.to_vec(),
            None => tests.iter().map(|t| vec![t.clone()]).collect(),
        };
        let rows: Vec<Option<i64>> = status.tests.iter().map(|t| t.row).collect();
        let mut status = serde_json::to_value(status)?;
        let each = status["tests"].as_array_mut().into_iter().flatten();
        for ((test, row), names) in each.zip(rows).zip(names) {
            if let Some(report) = row
                && (!inline_ids.contains(&report) || names.iter().any(|n| non_inline.contains(n)))
            {
                test["row"] = json!({"report": report, "names": names});
            }
        }
        if let Some(expires) = manual {
            status["manual"] = json!(true);
            if let Some(day) = expires {
                status["valid_until"] = json!(day.to_string());
            }
        }
        status["address"] = json!(address);
        status["tests_revision"] = json!(current.map(|r| r.revision));
        status["tests_saved_by"] = json!(current.map(|r| &r.actor));
        statuses.insert(address, status);
    }
    Ok((statuses, orders))
}
