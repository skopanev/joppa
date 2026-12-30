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
    let (statuses, _, loaded) =
        state_statuses_incoming(client, workspace, state, targets, keys, wanted, &[]).await?;
    Ok((statuses, loaded))
}

/// `state_statuses_wanted` with incoming report IDs for the inline hot scan, returning each
/// criterion's `oldest_order` for parent AC recombination.
#[allow(clippy::too_many_arguments)]
pub(super) async fn state_statuses_incoming(
    client: &impl GenericClient,
    workspace: &str,
    state: &crate::model::Workspace,
    targets: &[String],
    keys: &[String],
    wanted: Option<&[super::reports_dims::DimTag]>,
    incoming: &[i64],
) -> Result<(
    std::collections::BTreeMap<String, Value>,
    std::collections::BTreeMap<String, Option<i64>>,
    Loaded,
)> {
    if targets.is_empty() {
        return Ok(Default::default());
    }
    let (criteria, rules) = criteria_and_rules(state, targets)?;
    if criteria.is_empty() {
        return Ok(Default::default());
    }
    crate::probe::count(&crate::probe::STATUS);
    let checks = crate::manual_checks::Checks::of(state, targets);
    let strict: Vec<bool> = keys
        .iter()
        .map(|k| rules.fields.iter().any(|f| &f.name == k && f.strict))
        .collect();
    let (reports, results, inline_ids, non_inline) = results_of_wanted(
        client,
        workspace,
        &criteria,
        keys,
        &strict,
        rules.reset_on_change,
        wanted,
        incoming,
    )
    .await?;
    let (mut statuses, orders) = compute_with_orders(
        criteria,
        &reports,
        &results,
        &rules,
        &checks,
        (&inline_ids, &non_inline),
    )?;
    super::reports_details::fill(client, workspace, &mut statuses, &rules).await?;
    Ok((statuses, orders, (reports, results)))
}

#[path = "store_reports_combine.rs"]
mod combine;
pub(in crate::store) use combine::pure_report_statuses;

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
    strict: &[bool],
    reset: bool,
) -> Result<(std::sync::Arc<Vec<Report>>, Vec<(i64, TestResult)>)> {
    let (reports, results, _, _) =
        results_of_wanted(client, workspace, criteria, keys, strict, reset, None, &[]).await?;
    Ok((reports, results))
}

#[allow(clippy::too_many_arguments)]
async fn results_of_wanted(
    client: &impl GenericClient,
    workspace: &str,
    criteria: &[(String, Option<Listed>, Boundary)],
    keys: &[String],
    strict: &[bool],
    reset: bool,
    wanted: Option<&[super::reports_dims::DimTag]>,
    incoming: &[i64],
) -> Result<(
    std::sync::Arc<Vec<Report>>,
    Vec<(i64, TestResult)>,
    std::collections::HashSet<i64>,
    std::collections::HashSet<String>,
)> {
    let tests: std::collections::BTreeSet<String> = criteria
        .iter()
        .filter_map(|(_, saved, _)| saved.as_ref())
        .flat_map(|current| current.keys.iter().flatten().cloned())
        .collect();
    if tests.is_empty() {
        return Ok(Default::default());
    }
    let (reports, report_dims) = super::reports_cache::reports(client, workspace).await?;
    let tests: Vec<String> = tests.into_iter().collect();
    let (results, inline_ids, non_inline) = rows::rows(
        client,
        workspace,
        &reports,
        &report_dims,
        criteria,
        &tests,
        keys,
        strict,
        reset,
        wanted,
        incoming,
    )
    .await?;
    Ok((reports, results, inline_ids, non_inline))
}

#[path = "store_reports_compute.rs"]
mod compute_mod;
pub(in crate::store) use compute_mod::compute;
use compute_mod::compute_with_orders;

#[path = "store_reports_rows.rs"]
mod rows;
