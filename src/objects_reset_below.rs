//! Part of `objects`: the boundary of each criterion and test node below a changed node.
use super::*;

/// Reset each present criterion and test node at and below `root` after a change recorded at `at`.
/// Reports received at or before `at` stop counting for it. A later boundary replaces an
/// earlier one.
pub fn reset_criteria(w: &mut Workspace, root: &str, at: &str) -> Result<()> {
    reset_below(w, &[root.to_owned()], at)
}

/// `reset_criteria` for each of `roots`. Walks upward from present criterion and test nodes
/// with memoization so a save allocates no per-parent child vectors across the workspace.
pub(crate) fn reset_below(w: &mut Workspace, roots: &[String], at: &str) -> Result<()> {
    if roots.is_empty() {
        return Ok(());
    }
    let types = schema(w).types;
    let is_counted = |kind: &str| {
        types
            .get(kind)
            .is_some_and(|t| t.role == "ac" || t.role == crate::test_nodes::ROLE)
    };
    let root_set: std::collections::HashSet<&str> =
        roots.iter().map(|r| resolve_address(w, r)).collect();
    let leaf_only = !w.replaying
        && w.schema_migrated
        && root_set.iter().all(|r| {
            w.objects
                .get(*r)
                .is_some_and(|o| !can_have_counted_descendant(&types, &o.kind))
        });
    let mut criteria = vec![];
    if leaf_only {
        for r in &root_set {
            if let Some(o) = w.objects.get(*r)
                && o.current().present
                && is_counted(&o.kind)
            {
                criteria.push((*r).to_owned());
            }
        }
    } else {
        let mut memo: std::collections::HashMap<&str, bool> =
            std::collections::HashMap::with_capacity(root_set.len() * 2);
        for &r in &root_set {
            memo.insert(r, true);
        }
        let counted_kinds: Vec<&str> = types
            .iter()
            .filter(|(_, t)| t.role == "ac" || t.role == crate::test_nodes::ROLE)
            .map(|(k, _)| k.as_str())
            .collect();
        for kind in counted_kinds {
            let (lo, hi) = (format!("{kind}:"), format!("{kind};"));
            for (key, o) in w.objects.range(lo..hi) {
                if o.current().present && under_roots(w, key.as_str(), &mut memo) {
                    criteria.push(key.clone());
                }
            }
        }
    }
    for key in criteria {
        // An earlier or equal time keeps the stored boundary.
        let later = w.criterion_boundaries.get(&key).is_some_and(|old| {
            use crate::ac_tests::Boundary;
            matches!(
                (Boundary::read(Some(old)), Boundary::read(Some(at))),
                (Boundary::After(old), Boundary::After(new)) if old >= new
            )
        });
        if !later {
            std::sync::Arc::make_mut(&mut w.criterion_boundaries).insert(key, at.into());
        }
    }
    Ok(())
}

/// True when `kind` can be an ancestor of a criterion or test node under the schema rules.
fn can_have_counted_descendant(types: &BTreeMap<String, TreeType>, kind: &str) -> bool {
    let mut ancestors = BTreeSet::new();
    let mut stack: Vec<&str> = types
        .iter()
        .filter(|(_, t)| t.role == "ac" || t.role == crate::test_nodes::ROLE)
        .map(|(k, _)| k.as_str())
        .collect();
    while let Some(cur) = stack.pop() {
        let Some(t) = types.get(cur) else { continue };
        for parent in &t.parents {
            if parent == "*" {
                return true;
            }
            if ancestors.insert(parent.as_str()) {
                stack.push(parent.as_str());
            }
        }
    }
    ancestors.contains(kind)
}

/// True when `key` or an ancestor of `key` is in `memo` as true (seeded with the roots).
fn under_roots<'a>(
    w: &'a Workspace,
    key: &'a str,
    memo: &mut std::collections::HashMap<&'a str, bool>,
) -> bool {
    if let Some(&hit) = memo.get(key) {
        return hit;
    }
    let mut path: Vec<&'a str> = Vec::with_capacity(8);
    let mut cur = Some(key);
    let mut found = false;
    while let Some(node) = cur {
        let node = resolve_address(w, node);
        if let Some(&hit) = memo.get(node) {
            found = hit;
            break;
        }
        if path.contains(&node) {
            found = false;
            break;
        }
        path.push(node);
        cur = w
            .objects
            .get(node)
            .and_then(|o| o.current().parent.as_deref());
    }
    for node in path {
        memo.insert(node, found);
    }
    found
}
