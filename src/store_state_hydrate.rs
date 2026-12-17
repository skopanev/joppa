//! Part of `store_state_current`: target resolution and reload checks for command hydration.
use super::*;

pub(super) fn command_targets(state: &Workspace, command: &Value) -> Vec<String> {
    let op = command["op"].as_str().unwrap_or_default();
    let mut addresses = vec![];
    if op == "set_tree_schema" && reloads(state, command) {
        addresses.extend(state.unloaded_objects.iter().cloned());
        return addresses;
    }
    if op == "confirm_tree" {
        addresses.extend(
            state
                .unloaded_objects
                .iter()
                .filter(|a| a.starts_with("domain:") || a.starts_with("capability:"))
                .cloned(),
        );
    }
    if let (Some(kind), Some(id)) = (command["kind"].as_str(), command["id"].as_str()) {
        let addr = format!("{kind}:{id}");
        if crate::objects::schema(state)
            .types
            .get(kind)
            .is_some_and(|t| t.role == "requirement")
            && let Some(req) = crate::objects::requirement_key(state, &addr)
            && let Some(r) = state.requirements.get(req).and_then(|q| q.revisions.last())
        {
            for ac in &r.acs {
                addresses.push(crate::objects::criterion_address(&ac.id));
            }
        }
        addresses.push(addr);
    }
    if let Some(target) = command["target"].as_str() {
        addresses.push(target.to_owned());
    }
    if let Some(req) = command["req"].as_str() {
        addresses.push(crate::objects::requirement_address(req));
        if op == "revise" {
            if let Some(r) = state.requirements.get(req).and_then(|q| q.revisions.last()) {
                for ac in &r.acs {
                    addresses.push(crate::objects::criterion_address(&ac.id));
                }
            }
            for ac in command["acs"].as_array().into_iter().flatten() {
                if let Some(id) = ac["id"].as_str() {
                    addresses.push(crate::objects::criterion_address(id));
                }
            }
        }
    }
    if let Some(ac) = command["ac"].as_str() {
        addresses.push(crate::objects::criterion_address(ac));
    }
    if let Some(id) = command["id"].as_str() {
        match op {
            "domain" | "edit_domain" | "set_domain_archived" => {
                addresses.push(format!("domain:{id}"))
            }
            "capability" | "edit_capability" => {
                addresses.push(format!("capability:{id}"));
                if let Some(d) = command["domain"].as_str() {
                    addresses.push(format!("domain:{d}"));
                }
            }
            "consumer" | "edit_consumer" => addresses.push(format!("consumer:{id}")),
            "project" => addresses.push(format!("project:{id}")),
            _ if op == "task" || op.ends_with("_task") => {
                if id.contains(':') {
                    addresses.push(id.to_owned());
                } else if let Some(req) = command["req"].as_str().filter(|r| !r.is_empty()) {
                    addresses.push(format!("task:{req}/{id}"));
                } else {
                    addresses.push(format!("task:{id}"));
                }
            }
            _ => {}
        }
    }
    addresses
}

/// True when a schema write needs full rows of compact objects: before body migration, when a
/// compact kind is removed, when `source` flips or when a `body` or `description` rule changes.
fn reloads(state: &Workspace, command: &Value) -> bool {
    if !state.body_migrated {
        return true;
    }
    let types = crate::objects::schema(state).types;
    let compact = |t: &Value| t["source"] != true;
    let body_rules = |t: &Value| {
        let req = t.get("required_fields");
        (
            req.and_then(|m| m.get("body")).cloned(),
            req.and_then(|m| m.get("description")).cloned(),
        )
    };
    let kinds: std::collections::BTreeSet<&str> = (state.unloaded_objects.iter())
        .filter_map(|address| address.split_once(':').map(|(kind, _)| kind))
        .collect();
    kinds.into_iter().any(|kind| {
        let old = types
            .get(kind)
            .and_then(|t| serde_json::to_value(t).ok())
            .unwrap_or_default();
        let next = match command.get("types") {
            Some(all) => Some(&all[kind]),
            None => command["put_types"].get(kind),
        };
        let removed = command["remove_types"]
            .as_array()
            .is_some_and(|list| list.iter().any(|k| k.as_str() == Some(kind)));
        removed
            || next.is_some_and(|next| {
                compact(&old) != compact(next) || body_rules(&old) != body_rules(next)
            })
    })
}
