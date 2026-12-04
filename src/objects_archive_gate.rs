//! Part of `objects`: the archive gate (requirement:archive-gate). A type names a typed data
//! field in `archive_gate`. A node whose subtree holds done work, live or archived, then stays
//! until that field has a value on the node or on an ancestor. Done work is a node whose data
//! matches the `done` rule of its type, a node with a passing manual check, or a test node with
//! a passing result (store_write_archive_gate.rs reads the results). The gate reads no type
//! name and no field name: the schema of the workspace gives both.
use super::*;

/// Refuse an empty gate field or a gate field that is not an own typed field of the type.
pub(super) fn check_rule(t: &TreeType) -> Result<()> {
    let Some(field) = &t.archive_gate else {
        return Ok(());
    };
    ensure!(!field.trim().is_empty(), "archive_gate must name a field");
    ensure!(
        t.fields.get(field).is_some_and(|f| f.source() == "own"),
        "archive_gate field {field} must be an own typed field of the type"
    );
    Ok(())
}

/// True when the value counts as filled: not null, not false, not blank text, not empty list/map.
pub fn filled(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(_) => true,
    }
}

/// Check member permission, non-empty reason, target existence, revision, and presence on
/// `archive_object` so callers always observe standard errors before `archive_gate` runs.
pub fn precheck(w: &Workspace, actor: &str, command: &Command) -> Result<String> {
    let Command::ArchiveObject {
        target,
        revision,
        reason,
    } = command
    else {
        bail!("archive_object required")
    };
    let target = resolve_address(w, target).to_owned();
    ensure!(may_edit_tree(w, actor), "workspace member required");
    commands::nonempty(reason)?;
    let old = w.objects.get(&target).context("unknown object")?;
    let current = old.current().revision;
    ensure!(
        current == *revision,
        "stale object revision on {target}: sent {revision}, current is {current}"
    );
    ensure!(
        old.current().present,
        "object is absent from the current tree"
    );
    Ok(target)
}

/// The gate field that holds the archive of `target`: the `archive_gate` field of `target`'s
/// own type, unless `target` or an ancestor holds a non-empty value in that field.
pub fn closed(w: &Workspace, types: &BTreeMap<String, TreeType>, target: &str) -> Option<String> {
    let root = resolve_address(w, target);
    let field = types
        .get(&w.objects.get(root)?.kind)?
        .archive_gate
        .as_ref()?
        .clone();
    let mut seen = BTreeSet::new();
    let mut at = Some(root.to_owned());
    while let Some(address) = at.take().filter(|a| seen.insert(a.clone())) {
        let Some(o) = w.objects.get(&address) else {
            break;
        };
        if filled(o.current().data.get(&field)) {
            return None;
        }
        at = o
            .current()
            .parent
            .as_deref()
            .map(|p| resolve_address(w, p).to_owned());
    }
    Some(field)
}

/// The addresses at and below `target`, live and archived.
pub fn subtree(w: &Workspace, target: &str) -> Vec<String> {
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (address, o) in w.objects.iter() {
        if let Some(parent) = o.current().parent.as_deref() {
            children
                .entry(resolve_address(w, parent))
                .or_default()
                .push(address);
        }
    }
    let target = resolve_address(w, target);
    let mut found = vec![target.to_owned()];
    let mut seen = BTreeSet::from([target]);
    let mut queue = vec![target];
    while let Some(address) = queue.pop() {
        for child in children.get(address).into_iter().flatten() {
            if seen.insert(child) {
                found.push((*child).to_owned());
                queue.push(child);
            }
        }
    }
    found
}

/// True when the node matches the done rule of its type or has a passing manual check.
fn done(w: &Workspace, types: &BTreeMap<String, TreeType>, address: &str) -> bool {
    let Some(o) = w.objects.get(address) else {
        return false;
    };
    let data = &o.current().data;
    let rule = types.get(&o.kind).and_then(|t| t.done.as_ref());
    rule.is_some_and(|rule| rule.iter().all(|(f, v)| data.get(f) == Some(v)))
        || crate::manual_checks::passed(w, address)
}

/// Refuse the archive of `target` when a gate is closed and its subtree holds done work.
/// `tested` is true when a test node of the subtree has a passing result.
pub fn check(w: &Workspace, target: &str, tested: bool) -> Result<()> {
    let types = schema(w).types;
    let Some(field) = closed(w, &types, target) else {
        return Ok(());
    };
    let target = resolve_address(w, target);
    let work = tested || subtree(w, target).iter().any(|a| done(w, &types, a));
    ensure!(
        !work,
        "{target} has done work below it: fill {field}, remove the code, then archive"
    );
    Ok(())
}

#[cfg(test)]
#[path = "objects_archive_gate_tests.rs"]
mod tests;
