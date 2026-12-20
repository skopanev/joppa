//! Part of `objects`: the contract revision that the replay and the remote pins compare, the
//! presence in the tree, the tree validation and the title length.
use super::*;

/// The revision of the contract of an object: the current revision before the last
/// revisions that change only the test list.
pub fn contract_revision(o: &Object) -> u32 {
    contract_of(o.current())
}

pub(crate) fn contract_of(r: &ObjectRevision) -> u32 {
    match r.contract {
        Some([revision, contract]) if revision == r.revision => contract,
        _ => r.revision,
    }
}

/// The revision `after` changes only the field tests of `before`.
pub fn tests_only_change(before: &ObjectRevision, after: &ObjectRevision) -> bool {
    let without = |d: &Value| {
        let mut d = d.clone();
        if let Some(map) = d.as_object_mut() {
            map.remove("tests");
        }
        d
    };
    before.data.get("tests") != after.data.get("tests")
        && before.parent == after.parent
        // A revision of an older event compares its older links, any other its relations.
        && match after.older_links.0 {
            Some(_) => before.link_form() == after.link_form(),
            None => before.relations == after.relations,
        }
        && before.present == after.present
        && without(&before.data) == without(&after.data)
}

/// The revision `after` changes only flow keys of `before`, or only the title of a key. A
/// flow and a key title are no part of the contract, so a pin of the node stays current.
/// Before relations, no revision has a flow or a key title.
pub fn flow_only_change(before: &ObjectRevision, after: &ObjectRevision) -> bool {
    let (old, new) = (&before.relations, &after.relations);
    let keys = old.keys().chain(new.keys());
    let same = |k: &str| old.get(k).map(|r| &r.edges) == new.get(k).map(|r| &r.edges);
    let mut changed = keys.filter(|k| !same(k));
    before.data == after.data
        && before.parent == after.parent
        && before.present == after.present
        && before.relations != after.relations
        && changed.all(|k| crate::relations::flow(k))
}

/// True when the node and each ancestor are present.
pub fn present_in_tree(w: &Workspace, key: &str) -> bool {
    let mut current = Some(key);
    let mut seen = BTreeSet::new();
    while let Some(key) = current {
        let key = resolve_address(w, key);
        let Some(o) = w.objects.get(key).filter(|o| o.current().present) else {
            return false;
        };
        if !seen.insert(key) {
            return false;
        }
        current = o.current().parent.as_deref();
    }
    true
}

/// New writes validate the active schema. Replay preserves earlier schema rules.
pub fn validate_tree(w: &Workspace) -> Result<()> {
    let types = schema(w).types;
    for (key, o) in w.objects.iter().filter(|(_, o)| o.current().present) {
        ensure!(
            types.contains_key(&o.kind),
            "object type is absent from the tree schema"
        );
        validate_required_fields_loaded(
            &types[&o.kind],
            &o.current().data,
            w.unloaded_objects.contains(key),
        )?;
        parent_valid(&types, w, &o.kind, o.current().parent.as_deref(), Some(key))?;
        parent_cycle(w, key, o.current().parent.as_deref())?;
    }
    Ok(())
}

/// `validate_tree` after a write from `before`: only the changed objects and the present
/// children of a changed object. A new schema or alias checks every object.
pub fn validate_changed(w: &Workspace, before: &Workspace) -> Result<()> {
    let schema_of = |w: &Workspace| w.tree_schema.last().map(|r| r.revision);
    if schema_of(w) != schema_of(before) || w.object_aliases != before.object_aliases {
        return validate_tree(w);
    }
    let pairs = crate::map_pairs::pairs(&before.objects, &w.objects);
    let changed: BTreeSet<&str> = pairs
        .filter(|p| !matches!((p.old, p.new), (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a, b)))
        .map(|p| p.key)
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    let types = schema(w).types;
    for (key, o) in w.objects.iter().filter(|(_, o)| o.current().present) {
        let parent = o.current().parent.as_deref();
        let reached = changed.contains(key.as_str())
            || parent.is_some_and(|p| changed.contains(resolve_address(w, p)));
        if !reached {
            continue;
        }
        ensure!(
            types.contains_key(&o.kind),
            "object type is absent from the tree schema"
        );
        validate_required_fields_loaded(
            &types[&o.kind],
            &o.current().data,
            w.unloaded_objects.contains(key),
        )?;
        parent_valid(&types, w, &o.kind, parent, Some(key))?;
        parent_cycle(w, key, parent)?;
    }
    Ok(())
}

pub fn within(w: &Workspace, key: &str, target: &str) -> bool {
    let target = resolve_address(w, target);
    let mut current = Some(key);
    let mut seen = BTreeSet::new();
    while let Some(id) = current {
        let id = resolve_address(w, id);
        if id == target {
            return true;
        }
        if !seen.insert(id) {
            return false;
        }
        current = w
            .objects
            .get(resolve_address(w, id))
            .and_then(|o| o.current().parent.as_deref());
    }
    false
}

/// Default title length when a type does not set `title_preview_length`.
pub const TITLE_LENGTH_DEFAULT: u32 = 128;

/// A new title fits its row: it is at most the type's `title_preview_length`.
/// Only new writes are checked, so old journals with long titles still replay.
pub(crate) fn validate_title_length(w: &Workspace, cmd: &Command) -> Result<()> {
    let Command::SaveObject(crate::commands::SaveObjectOp { kind, data, .. }) = cmd else {
        return Ok(());
    };
    let Some(title) = data.get("title").and_then(Value::as_str) else {
        return Ok(());
    };
    let limit = schema(w)
        .types
        .get(kind)
        .and_then(|t| t.title_preview_length)
        .unwrap_or(TITLE_LENGTH_DEFAULT) as usize;
    let article = if kind.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    ensure!(
        title.chars().count() <= limit,
        "{article} {kind} title is at most {limit} characters; put the details in the text"
    );
    Ok(())
}

/// Validate one step inside a batch: O(log N) on the saved node for any `save_object` when
/// schema and aliases did not change, else full `validate_changed`. The batch still calls
/// `validate_changed` once after the loop.
pub fn validate_step(w: &Workspace, before: &Workspace, command: &Command) -> Result<()> {
    let rev = |s: &Workspace| s.tree_schema.last().map(|r| r.revision);
    if rev(w) == rev(before) && w.object_aliases == before.object_aliases {
        match command {
            Command::Note { .. }
            | Command::WithdrawNote { .. }
            | Command::Attach { .. }
            | Command::Detach { .. }
            | Command::ArchiveObject { .. } => return Ok(()),
            Command::RestoreObject { target, .. } => {
                if let Some(schema_rev) = w.tree_schema.last() {
                    let key = resolve_address(w, target).to_owned();
                    if let Some(o) = w.objects.get(&key).filter(|o| o.current().present) {
                        validate_one(&schema_rev.types, w, &key, o)?;
                    }
                    return Ok(());
                }
            }
            Command::SaveObject(crate::commands::SaveObjectOp { kind, id, .. }) => {
                if let Some(schema_rev) = w.tree_schema.last() {
                    let types = &schema_rev.types;
                    let key = resolve_address(w, &address(kind, id)).to_owned();
                    if let Some(o) = w.objects.get(&key).filter(|o| o.current().present) {
                        validate_one(types, w, &key, o)?;
                        if let Some(parent) = o.current().parent.as_deref() {
                            let pkey = resolve_address(w, parent).to_owned();
                            if let Some(po) = w.objects.get(&pkey).filter(|po| {
                                po.current().present
                                    && before
                                        .objects
                                        .get(&pkey)
                                        .is_none_or(|old| !std::sync::Arc::ptr_eq(old, po))
                            }) {
                                validate_one(types, w, &pkey, po)?;
                            }
                        }
                    }
                    return Ok(());
                }
            }
            _ => {}
        }
    }
    validate_changed(w, before)
}

fn validate_one(
    types: &BTreeMap<String, TreeType>,
    w: &Workspace,
    key: &str,
    o: &Object,
) -> Result<()> {
    ensure!(
        types.contains_key(&o.kind),
        "object type is absent from the tree schema"
    );
    validate_required_fields_loaded(
        &types[&o.kind],
        &o.current().data,
        w.unloaded_objects.contains(key),
    )?;
    let parent = o.current().parent.as_deref();
    parent_valid(types, w, &o.kind, parent, Some(key))?;
    parent_cycle(w, key, parent)
}
