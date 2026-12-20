//! The test status of one criterion, from the recorded test results.
use super::*;
use crate::ac_tests::{Boundary, Listed, Report, TestResult, listed};

/// The stored test status of one node: a test node, or a node with test nodes below it.
pub async fn test_status(pool: &Pool, workspace: &str, actor: &str, target: &str) -> Result<Value> {
    let conn = pool.get().await?;
    let workspace = resolve_workspace(&**conn, workspace).await?;
    access::check(&**conn, &workspace, actor, false).await?;
    super::objects::stored_statuses(&**conn, &workspace, &[target.to_owned()])
        .await?
        .remove(target)
        .with_context(|| format!("no test status for {target}"))
}

/// The stored test statuses of the requested objects, from the status projection of the
/// last write. A missing or stale projection is an error, never an old status. `optional`
/// stays for the callers: a stored status is always readable.
pub(super) async fn criterion_test_statuses(
    client: &impl GenericClient,
    workspace: &str,
    targets: &[String],
    _optional: &std::collections::BTreeSet<String>,
) -> Result<std::collections::BTreeMap<String, Value>> {
    super::objects::stored_statuses(client, workspace, targets).await
}

/// Statuses of the criteria from the current transaction's texts and test lists.
pub(super) async fn state_criterion_statuses(
    client: &impl GenericClient,
    workspace: &str,
    state: &crate::model::Workspace,
    targets: &[String],
) -> Result<std::collections::BTreeMap<String, Value>> {
    if targets.is_empty() {
        return Ok(Default::default());
    }
    let (statuses, _) = state_statuses_with(client, workspace, state, targets, &[]).await?;
    Ok(statuses)
}

/// The reports and the results that one read of joppa.test_results gives.
pub(in crate::store) type Loaded = (std::sync::Arc<Vec<Report>>, Vec<(i64, TestResult)>);

/// `state_criterion_statuses` with the fields `keys` of each result, and the loaded results
/// too, so a full rebuild reads joppa.test_results once for the statuses and the dimensions.
pub(in crate::store) async fn state_statuses_with(
    client: &impl GenericClient,
    workspace: &str,
    state: &crate::model::Workspace,
    targets: &[String],
    keys: &[String],
) -> Result<(std::collections::BTreeMap<String, Value>, Loaded)> {
    state_statuses_wanted(client, workspace, state, targets, keys, None).await
}

/// `state_statuses_with` pruned to `wanted` dimension combinations when only a subset changed.
pub(in crate::store) async fn state_statuses_wanted(
    client: &impl GenericClient,
    workspace: &str,
    state: &crate::model::Workspace,
    targets: &[String],
    keys: &[String],
    wanted: Option<&[super::reports_dims::DimTag]>,
) -> Result<(std::collections::BTreeMap<String, Value>, Loaded)> {
    if targets.is_empty() {
        return Ok(Default::default());
    }
    let (criteria, rules) = criteria_and_rules(state, targets)?;
    if criteria.is_empty() {
        return Ok(Default::default());
    }
    crate::probe::count(&crate::probe::STATUS);
    let checks = crate::manual_checks::Checks::of(state, targets);
    let (reports, results) = results_of_wanted(
        client,
        workspace,
        &criteria,
        keys,
        rules.reset_on_change,
        wanted,
    )
    .await?;
    let mut statuses = compute(criteria, &reports, &results, &rules, &checks)?;
    super::reports_details::fill(client, workspace, &mut statuses, &rules).await?;
    Ok((statuses, (reports, results)))
}

#[path = "store_reports_criteria.rs"]
mod criteria;
pub(in crate::store) use criteria::criteria_and_rules;

/// The reports of the workspace and the results of the tests of `criteria` that can still decide
/// a status (reports_prune.rs and reports_rows.rs). `reset` is the reset_on_change rule.
/// reports_details.rs reads the message and the fields of the deciding rows.
pub(super) async fn results_of(
    client: &impl GenericClient,
    workspace: &str,
    criteria: &[(String, Option<Listed>, Boundary)],
    keys: &[String],
    reset: bool,
) -> Result<(std::sync::Arc<Vec<Report>>, Vec<(i64, TestResult)>)> {
    results_of_wanted(client, workspace, criteria, keys, reset, None).await
}

async fn results_of_wanted(
    client: &impl GenericClient,
    workspace: &str,
    criteria: &[(String, Option<Listed>, Boundary)],
    keys: &[String],
    reset: bool,
    wanted: Option<&[super::reports_dims::DimTag]>,
) -> Result<(std::sync::Arc<Vec<Report>>, Vec<(i64, TestResult)>)> {
    let tests: std::collections::BTreeSet<String> = criteria
        .iter()
        .filter_map(|(_, saved, _)| saved.as_ref())
        .flat_map(|current| current.keys.iter().flatten().cloned())
        .collect();
    if tests.is_empty() {
        return Ok((Default::default(), vec![]));
    }
    let (reports, report_dims) = super::reports_cache::reports(client, workspace).await?;
    let tests: Vec<String> = tests.into_iter().collect();
    let results = rows::rows(
        client,
        workspace,
        &reports,
        &report_dims,
        criteria,
        &tests,
        keys,
        reset,
        wanted,
    )
    .await?;
    Ok((reports, results))
}

#[path = "store_reports_rows.rs"]
mod rows;

/// The status of each criterion from loaded reports and results. The manual checks decide a
/// criterion without test nodes (manual_checks.rs).
pub(super) fn compute<'a>(
    criteria: Vec<(String, Option<Listed>, Boundary)>,
    reports: &[Report],
    results: impl IntoIterator<Item = &'a (i64, TestResult)>,
    rules: &crate::result_shape::ResultShape,
    checks: &crate::manual_checks::Checks,
) -> Result<std::collections::BTreeMap<String, Value>> {
    // Each criterion reads only the results of its own tests. The grouping keeps every row,
    // duplicates included, and the input order for each address, so a status costs its own
    // results and not every result of the workspace.
    let mut by_test: std::collections::BTreeMap<&str, Vec<(i64, &TestResult)>> = Default::default();
    for (id, result) in results {
        by_test
            .entry(result.address.as_str())
            .or_default()
            .push((*id, result));
    }
    let index = crate::ac_tests::ReportIndex::new(reports);
    let mut statuses = std::collections::BTreeMap::new();
    for (address, saved, boundary) in criteria {
        let current = saved.as_ref();
        let tests = current.map(|r| r.tests.as_slice()).unwrap_or_default();
        let draft = current.is_some_and(|r| r.draft);
        let own: Vec<(i64, TestResult)> = tests
            .iter()
            .flat_map(|test| by_test.get(test.as_str()).into_iter().flatten())
            .map(|(id, row)| (*id, (*row).clone()))
            .collect();
        // After migrate_test_nodes, each test counts from the reset of its own node. The rows of
        // each stored name of the node count under the name of the test.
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
                                let address = test.clone();
                                (
                                    *id,
                                    TestResult {
                                        address,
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
            None => crate::ac_tests::criterion_status_indexed(
                tests, draft, boundary, &index, &own, rules,
            ),
        };
        let manual = tests
            .is_empty()
            .then(|| checks.decide(&address, boundary, rules.reset_on_change));
        let (status, manual) = match manual.flatten() {
            Some((manual, expires)) => (manual, Some(expires)),
            None => (status, None),
        };
        // The deciding row of each test: its report and the stored names of the test, for the
        // message and the fields (reports_details.rs).
        let names: Vec<Vec<String>> = match current.and_then(|r| r.boundaries.as_ref()) {
            Some(_) => keys.to_vec(),
            None => tests.iter().map(|t| vec![t.clone()]).collect(),
        };
        let rows: Vec<Option<i64>> = status.tests.iter().map(|t| t.row).collect();
        let mut status = serde_json::to_value(status)?;
        let each = status["tests"].as_array_mut().into_iter().flatten();
        for ((test, row), names) in each.zip(rows).zip(names) {
            if let Some(report) = row {
                test["row"] = json!({"report": report, "names": names});
            }
        }
        // A manual status also gives the tone of a criterion without test nodes, and the date
        // of a deciding pass that expires: the check run finds it by this value.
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
    Ok(statuses)
}
