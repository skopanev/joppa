//! Part of `objects_project`: per-chunk streaming hydration for unloaded objects and parents.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn source_changed(state: &Workspace, events: &[Event]) -> bool {
    let types = objects::schema(state).types;
    events.iter().any(|e| match &e.command {
        Command::SaveObject(op) => types.get(&op.kind).is_some_and(|t| t.source),
        Command::Attach(op) => state
            .objects
            .get(objects::resolve_address(state, &op.target))
            .and_then(|o| types.get(&o.kind))
            .is_some_and(|t| t.source),
        Command::Detach { target, .. }
        | Command::RedactObject { target, .. }
        | Command::ArchiveObject { target, .. }
        | Command::RestoreObject { target, .. } => state
            .objects
            .get(objects::resolve_address(state, target))
            .and_then(|o| types.get(&o.kind))
            .is_some_and(|t| t.source),
        _ => false,
    })
}

pub(super) async fn hydrate_step(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    step: &[&String],
    existing: &BTreeMap<String, Value>,
    selected: Option<&BTreeSet<String>>,
    (schema_changed, source_changed): (bool, bool),
) -> Result<BTreeMap<String, objects::Object>> {
    let mut need = BTreeSet::new();
    for &address in step {
        let r = state.objects[address].current();
        let prev = existing.get(address);
        if state.unloaded_objects.contains(address)
            && r.present
            && (prev.is_none()
                || prev.is_some_and(|p| p["present"].as_bool() != Some(true))
                || schema_changed
                || source_changed)
        {
            need.insert(address.clone());
        }
        if let Some(p) = r
            .parent
            .as_deref()
            .map(|p| objects::resolve_address(state, p))
            && state.unloaded_objects.contains(p)
            && state.objects.get(p).is_some_and(|po| po.current().present)
            && (prev.is_none()
                || prev.is_some_and(|pr| pr["parent"].as_str() != r.parent.as_deref())
                || schema_changed
                || source_changed
                || selected.is_none_or(|s| s.contains(p)))
        {
            need.insert(p.to_owned());
        }
    }
    let list: Vec<String> = need.into_iter().collect();
    parts::load_objects(client, workspace, &list).await
}

pub(super) fn hashes(
    state: &Workspace,
    address: &str,
    r: &objects::ObjectRevision,
    previous: Option<&Value>,
    hydrated: &BTreeMap<String, objects::Object>,
) -> (Value, Value) {
    let unloaded = state.unloaded_objects.contains(address);
    let own = if !unloaded {
        json!(objects::contract_hash(state, address))
    } else if !r.present {
        Value::Null
    } else if let Some(loaded) = hydrated.get(address) {
        json!(objects::contract_hash_of(state, loaded))
    } else {
        previous.unwrap()["contract_hash"].clone()
    };
    let parent = match r
        .parent
        .as_deref()
        .map(|p| objects::resolve_address(state, p))
    {
        None => Value::Null,
        Some(p) if !state.unloaded_objects.contains(p) => json!(objects::contract_hash(state, p)),
        Some(p) if !state.objects.get(p).is_some_and(|po| po.current().present) => Value::Null,
        Some(p) => match hydrated.get(p) {
            Some(loaded) => json!(objects::contract_hash_of(state, loaded)),
            None => previous.unwrap()["parent_hash_current"].clone(),
        },
    };
    (own, parent)
}
