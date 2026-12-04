//! Part of `store_write`: the test results of the archive gate (objects_archive_gate.rs). A
//! test node at or below the target, live or archived, counts as done work when its latest
//! result of a clean run on the default branch is an outcome of `green_if_all`. A result
//! counts under the address of the node, its title and each former title.
use super::*;

/// The latest result of each test node, by the order of the commits and then of the reports.
const LATEST: &str = "SELECT DISTINCT ON (k.node) t.status FROM unnest($2::text[],$3::text[]) k(node,key) JOIN joppa.test_results t ON t.address=k.key JOIN joppa.test_reports r ON r.id=t.report_id WHERE r.workspace=$1 AND r.default_branch AND NOT r.dirty ORDER BY k.node, r.commit_order DESC, t.report_id DESC";

/// Refuse an archive whose gate is closed while its subtree holds done work.
pub(super) async fn check(
    client: &impl GenericClient,
    workspace: &str,
    state: &crate::model::Workspace,
    command: &Command,
) -> Result<()> {
    let Command::ArchiveObject { target, .. } = command else {
        return Ok(());
    };
    let types = crate::objects::schema(state).types;
    if state.replaying || crate::objects::archive_gate::closed(state, &types, target).is_none() {
        return Ok(());
    }
    let (nodes, keys) = test_keys(state, target);
    let mut tested = false;
    if !keys.is_empty() {
        let green = crate::test_rules::rules(state)
            .map(|r| r.green_if_all)
            .unwrap_or_else(|_| vec!["pass".into()]);
        let rows = client.query(LATEST, &[&workspace, &nodes, &keys]).await?;
        tested = rows.iter().any(|r| {
            let status: &str = r.get(0);
            green
                .iter()
                .any(|o| o == crate::test_rules::outcome(status))
        });
    }
    crate::objects::archive_gate::check(state, target, tested)
}

/// The pairs (test node, stored name) of the test nodes at and below `target`.
fn test_keys(state: &crate::model::Workspace, target: &str) -> (Vec<String>, Vec<String>) {
    let mut pairs = (vec![], vec![]);
    for address in crate::objects::archive_gate::subtree(state, target) {
        if !crate::test_nodes::is_test(state, &address) {
            continue;
        }
        let o = &state.objects[&address];
        let title = o.current().data["title"].as_str().map(str::to_owned);
        let former = state.former_test_titles.get(&address).into_iter().flatten();
        let names = std::iter::once(address.clone())
            .chain(title)
            .chain(former.cloned());
        for name in names {
            pairs.0.push(address.clone());
            pairs.1.push(name);
        }
    }
    pairs
}
