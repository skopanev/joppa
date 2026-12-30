//! Part of `store_write`: the test results of the archive gate (`objects_archive_gate.rs`).
//! Reuses `store_reports::results_of` and `store_reports::compute` (`ac_tests::criterion_status`)
//! so `same_commit` (`fail_wins`), trailing `skip` runs, and `green_if_all` follow one path.
use super::*;
use crate::ac_tests::{Boundary, Listed};

/// Refuse an archive whose gate is closed while its subtree holds done work or passing tests.
pub(super) async fn check(
    client: &impl GenericClient,
    workspace: &str,
    state: &crate::model::Workspace,
    actor: &str,
    command: &Command,
) -> Result<()> {
    if !matches!(command, Command::ArchiveObject { .. }) || state.replaying {
        return Ok(());
    }
    let target = crate::objects::archive_gate::precheck(state, actor, command)?;
    let types = crate::objects::schema(state).types;
    if crate::objects::archive_gate::closed(state, &types, &target).is_none() {
        return Ok(());
    }
    let criteria = test_criteria(state, &target);
    let mut tested = false;
    if !criteria.is_empty() {
        let rules = crate::test_rules::rules(state)?;
        let checks = crate::manual_checks::Checks::of(state, &[]);
        let (reports, results) =
            super::reports::results_of(client, workspace, &criteria, &[], &[], false).await?;
        let statuses = super::reports::compute(criteria, &reports, &results, &rules, &checks)?;
        tested = statuses.values().any(|s| s["status"] == "green");
    }
    crate::objects::archive_gate::check(state, &target, tested)
}

/// Build one boundary-free criterion entry per live or archived test node in `target`'s subtree.
fn test_criteria(
    state: &crate::model::Workspace,
    target: &str,
) -> Vec<(String, Option<Listed>, Boundary)> {
    crate::objects::archive_gate::subtree(state, target)
        .into_iter()
        .filter(|address| crate::test_nodes::is_test(state, address))
        .map(|address| {
            let r = state.objects[&address].current();
            let mut keys = vec![address.clone()];
            if let Some(title) = r.data["title"].as_str()
                && !keys.iter().any(|k| k == title)
            {
                keys.push(title.to_owned());
            }
            for old in state.former_test_titles.get(&address).into_iter().flatten() {
                if !keys.contains(old) {
                    keys.push(old.clone());
                }
            }
            let listed = Listed {
                tests: vec![address.clone()],
                revision: r.revision,
                actor: r.actor.clone(),
                draft: false,
                boundaries: Some(vec![Boundary::None]),
                keys: vec![keys],
            };
            (address, Some(listed), Boundary::None)
        })
        .collect()
}
