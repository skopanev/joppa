//! Scoped Postgres neighborhood loader for `objects_computed::update`.
//! Builds `computed_fields::Graph::scoped` from only the reached nodes, their direct children,
//! and (when a `from: links` rule exists) their counted links instead of scanning `state.objects`.
use super::ancestors;
use super::*;
use crate::computed_fields::Graph;
use crate::objects::resolve_address;
use std::collections::{BTreeMap, BTreeSet};

/// Compute the reached set and build a scoped `Graph` using indexed Postgres lookups.
pub(super) async fn load<'a>(
    client: &impl GenericClient,
    workspace: &str,
    state: &'a Workspace,
    previous: &Workspace,
    seed: &BTreeSet<String>,
    flags: (bool, bool, bool),
) -> Result<(BTreeSet<String>, Graph<'a>)> {
    let (has_links, downward, cascade_above) = flags;
    let mut reached = seed.clone();
    if has_links {
        expand_links(client, workspace, state, previous, seed, &mut reached).await?;
    }
    if downward && !cascade_above {
        walk_down(client, workspace, state, &mut reached).await?;
    }
    let mut above = BTreeSet::new();
    for address in &reached {
        for w in [state, previous] {
            above.extend(ancestors(w, address));
        }
    }
    reached.extend(above);
    if downward && cascade_above {
        walk_down(client, workspace, state, &mut reached).await?;
    }
    let keys = with_aliases(client, workspace, &reached).await?;
    let mut children: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    let sql = "SELECT parent,address FROM joppa.objects WHERE workspace=$1 AND present AND parent=ANY($2)";
    for row in client.query(sql, &[&workspace, &keys]).await? {
        let (p, c): (String, String) = (row.get(0), row.get(1));
        let p = resolve_address(state, &p);
        if let (Some((pk, _)), Some((ck, _))) = (
            state.objects.get_key_value(p),
            state.objects.get_key_value(&c),
        ) {
            children.entry(pk.as_str()).or_default().push(ck.as_str());
        }
    }
    let mut linked: BTreeMap<&'a str, BTreeSet<&'a str>> = BTreeMap::new();
    if has_links {
        let lsql = "SELECT source,target FROM joppa.object_links WHERE workspace=$1 AND relation IN ('depends_on','related') AND (source=ANY($2) OR target=ANY($2))";
        for row in client.query(lsql, &[&workspace, &keys]).await? {
            let (s, t): (String, String) = (row.get(0), row.get(1));
            let (s, t) = (resolve_address(state, &s), resolve_address(state, &t));
            if s != t
                && let (Some((sk, so)), Some((tk, to))) = (
                    state.objects.get_key_value(s),
                    state.objects.get_key_value(t),
                )
                && so.current().present
                && to.current().present
            {
                linked.entry(sk.as_str()).or_default().insert(tk.as_str());
                linked.entry(tk.as_str()).or_default().insert(sk.as_str());
            }
        }
    }
    Ok((
        reached,
        Graph::scoped(state, children, linked, Default::default()),
    ))
}

async fn with_aliases(
    client: &impl GenericClient,
    workspace: &str,
    set: &BTreeSet<String>,
) -> Result<Vec<String>> {
    if set.is_empty() {
        return Ok(vec![]);
    }
    let targets: Vec<&str> = set.iter().map(String::as_str).collect();
    let mut keys: Vec<String> = set.iter().cloned().collect();
    let sql = "SELECT address FROM joppa.object_aliases WHERE workspace=$1 AND target=ANY($2)";
    for row in client.query(sql, &[&workspace, &targets]).await? {
        keys.push(row.get(0));
    }
    Ok(keys)
}

async fn expand_links(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    previous: &Workspace,
    seed: &BTreeSet<String>,
    set: &mut BTreeSet<String>,
) -> Result<()> {
    let keys = with_aliases(client, workspace, seed).await?;
    let sql = "SELECT source,target FROM joppa.object_links WHERE workspace=$1 AND relation IN ('depends_on','related') AND (source=ANY($2) OR target=ANY($2))";
    for row in client.query(sql, &[&workspace, &keys]).await? {
        let (s, t): (String, String) = (row.get(0), row.get(1));
        set.insert(resolve_address(state, &s).to_owned());
        set.insert(resolve_address(state, &t).to_owned());
    }
    for address in seed {
        if let Some(o) = previous.objects.get(address) {
            let targets = o.current().counted();
            set.extend(targets.map(|e| resolve_address(previous, &e.to).to_owned()));
        }
    }
    Ok(())
}

async fn walk_down(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    set: &mut BTreeSet<String>,
) -> Result<()> {
    let mut frontier = set.clone();
    while !frontier.is_empty() {
        let keys = with_aliases(client, workspace, &frontier).await?;
        let sql =
            "SELECT address FROM joppa.objects WHERE workspace=$1 AND present AND parent=ANY($2)";
        let mut next = BTreeSet::new();
        for row in client.query(sql, &[&workspace, &keys]).await? {
            let addr: String = row.get(0);
            let canon = resolve_address(state, &addr).to_owned();
            if set.insert(canon.clone()) {
                next.insert(canon);
            }
        }
        frontier = next;
    }
    Ok(())
}
