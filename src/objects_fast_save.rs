//! Fast single-key checks for non-ledger `save_object` steps inside a batch.
//! Reuses `save_into` in place by restoring only the touched object slot and overrides pointer.
use super::*;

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

/// Check `commands::unchanged_save` in place on `w` without cloning `w.objects` when `command`
/// is a non-ledger `save_object`. Restores the single key before returning so `apply_checked`
/// runs on the exact pre-command state.
pub fn unchanged_in_place(
    w: &mut Workspace,
    actor: &str,
    command: &Command,
    position: u64,
) -> Result<bool> {
    let Some(key) = is_non_ledger_save(w, command) else {
        return commands::unchanged_save(w, actor, command, position, "");
    };
    if let Some(refusal) = crate::removed_ops::removed_field(command) {
        bail!(refusal);
    }
    validate_current(w, command)?;
    commands::identifier(actor)?;
    ensure!(w.members.contains_key(actor), "not a workspace member");
    let old_object = w.objects.get(&key).cloned();
    let had_override = w.document_overrides.contains(&key);
    let changed = save_into(w, actor, command, position, "", true)?;
    if !had_override && w.document_overrides.contains(&key) {
        std::sync::Arc::make_mut(&mut w.document_overrides).remove(&key);
    }
    match old_object {
        Some(obj) => {
            w.objects.insert(key, obj);
        }
        None => {
            w.objects.remove(&key);
        }
    }
    w.last_reset.clear();
    Ok(!changed)
}
