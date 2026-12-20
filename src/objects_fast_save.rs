//! Fast in-place `unchanged_save` checks for `save_object` steps inside a batch.
//! Restores only the touched object slots, requirement entry, and overrides pointer so a
//! save checks unchanged state without cloning the entire workspace.
use super::*;
use std::sync::Arc;

/// Return the canonical address when `command` is a `save_object` on a non-ledger document
/// in a migrated workspace, so it touches neither the requirement ledger nor other objects.
pub fn is_non_ledger_save(w: &Workspace, command: &Command) -> Option<String> {
    if !w.documents_migrated || !w.schema_migrated || !w.generic_nodes {
        return None;
    }
    let Command::SaveObject(crate::commands::SaveObjectOp { kind, id, .. }) = command else {
        return None;
    };
    let types = &w.tree_schema.last()?.types;
    let t = types.get(kind)?;
    if matches!(t.role.as_str(), "requirement" | "ac") {
        return None;
    }
    let key = address(kind, id);
    if w.object_aliases.contains_key(&key) {
        return None;
    }
    let ok = w.objects.get(&key).is_none_or(|o| {
        w.document_overrides.contains(&key)
            || !matches!(
                types.get(&o.kind).map(|x| x.role.as_str()),
                Some("requirement" | "ac")
            )
    });
    ok.then_some(key)
}

/// True when `key` is a non-ledger object in a migrated workspace, so archiving or restoring
/// it touches neither `w.requirements` nor any other object.
pub fn is_non_ledger_key(w: &Workspace, key: &str) -> bool {
    if !w.documents_migrated || !w.schema_migrated || !w.generic_nodes {
        return false;
    }
    if w.object_aliases.contains_key(key) {
        return false;
    }
    let Some(types) = w.tree_schema.last().map(|s| &s.types) else {
        return false;
    };
    let Some(o) = w.objects.get(key) else {
        return false;
    };
    if w.document_overrides.contains(key) {
        return true;
    }
    !legacy_defaults().contains_key(&o.kind)
        && !matches!(
            types.get(&o.kind).map(|t| t.role.as_str()),
            Some("requirement" | "ac")
        )
}

/// Check `commands::unchanged_save` in place on `w` without cloning `w.objects`.
/// Restores all touched slots before returning, including on validation errors.
pub fn unchanged_in_place(
    w: &mut Workspace,
    actor: &str,
    command: &Command,
    position: u64,
) -> Result<bool> {
    let Command::SaveObject(crate::commands::SaveObjectOp {
        id,
        kind,
        revision,
        parent,
        ..
    }) = command
    else {
        return Ok(false);
    };
    if let Some(refusal) = crate::removed_ops::removed_field(command) {
        bail!(refusal);
    }
    validate_current(w, command)?;
    commands::identifier(actor)?;
    ensure!(w.members.contains_key(actor), "not a workspace member");
    if let Some(key) = is_non_ledger_save(w, command) {
        return check_with_restore(w, actor, command, position, vec![key], None);
    }
    let migrated = w.documents_migrated && w.schema_migrated && w.generic_nodes;
    let key = address(kind, id);
    if !migrated || w.object_aliases.contains_key(&key) {
        return commands::unchanged_save(w, actor, command, position, "");
    }
    // A new object always changes state. `apply_checked` validates it inside the transaction.
    if !w.objects.contains_key(&key) {
        ensure!(
            *revision == 0,
            "stale object revision on {key}: sent {revision}, current is 0"
        );
        return Ok(false);
    }
    let role = w
        .tree_schema
        .last()
        .and_then(|s| s.types.get(kind))
        .map(|t| t.role.as_str());
    let Some((keys, req_key)) = ledger_restore_plan(w, role, kind, id, &key, parent.as_deref())
    else {
        return commands::unchanged_save(w, actor, command, position, "");
    };
    check_with_restore(w, actor, command, position, keys, req_key)
}

/// Small restorable key set for an existing migrated `requirement` or `ac` save, or None
/// when the save can move a criterion across requirements or touch an unlisted key.
fn ledger_restore_plan(
    w: &Workspace,
    role: Option<&str>,
    kind: &str,
    id: &str,
    key: &str,
    parent: Option<&str>,
) -> Option<(Vec<String>, Option<String>)> {
    let req_key = match role {
        Some("requirement") => {
            let rk = process_key(w, kind, id, "requirement");
            if requirement_address(&rk) != key || !w.requirements.contains_key(&rk) {
                return None;
            }
            Some(rk)
        }
        Some("ac") => {
            let resolved = parent.map(|p| resolve_address(w, p));
            let to_req = resolved
                .and_then(|p| verification_context(w, p))
                .map(|(r, _)| r.to_owned());
            let from_req = criterion_context(w, key).map(|(r, _, _)| r.to_owned());
            if from_req.is_some() && from_req != to_req {
                return None;
            }
            if let Some(rk) = &to_req {
                let ac_key = process_key(w, kind, id, "ac");
                if !w.requirements.contains_key(rk) || criterion_address(&ac_key) != key {
                    return None;
                }
            }
            to_req
        }
        _ => return None,
    };
    let mut keys = BTreeSet::from([key.to_owned()]);
    if let Some(rk) = &req_key
        && let Some(r) = w.requirements.get(rk).and_then(|q| q.revisions.last())
    {
        keys.insert(requirement_address(rk));
        for ac in &r.acs {
            keys.insert(criterion_address(&ac.id));
        }
        for tid in r.tasks.keys() {
            keys.insert(address("task", &format!("{rk}/{tid}")));
        }
    }
    Some((keys.into_iter().collect(), req_key))
}

fn check_with_restore(
    w: &mut Workspace,
    actor: &str,
    command: &Command,
    position: u64,
    keys: Vec<String>,
    req_key: Option<String>,
) -> Result<bool> {
    let old_overrides = w.document_overrides.clone();
    let old_req = req_key.map(|rk| {
        let entry = w.requirements.get(&rk).cloned();
        (rk, entry)
    });
    let old_objects: Vec<(String, Option<Arc<Object>>, bool)> = keys
        .into_iter()
        .map(|k| {
            let old = w.objects.get(&k).cloned();
            let unloaded = w.unloaded_objects.contains(&k);
            (k, old, unloaded)
        })
        .collect();
    let result = save_into(w, actor, command, position, "", true);
    w.document_overrides = old_overrides;
    if let Some((rk, old)) = old_req {
        match old {
            Some(req) => {
                w.requirements.insert(rk, req);
            }
            None => {
                w.requirements.remove(&rk);
            }
        }
    }
    for (k, old, unloaded) in old_objects {
        if unloaded {
            w.unloaded_objects.insert(k.clone());
        }
        match old {
            Some(obj) => {
                w.objects.insert(k, obj);
            }
            None => {
                w.objects.remove(&k);
            }
        }
    }
    w.last_reset.clear();
    Ok(!result?)
}
