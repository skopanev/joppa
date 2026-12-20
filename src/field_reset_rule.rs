//! Automatic field reset rules (`types.<kind>.reset_rules`) on a tree type.
//! Each rule maps 1 to 10 trigger names (`on`) to 1 to 20 target field values (`set`).
//! When any trigger changes on an update, the server sets each target field to its configured
//! value (or removes it when `null`). With `force: false` (default), an explicit change to a
//! target field in the same save keeps its new value. With `force: true`, the reset always applies.
use crate::model::Workspace;
use crate::objects::{Object, TreeType, contract_with, resolve_address, schema};
use crate::relations::{Relations, edges_of};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Built-in trigger names supported by `reset_rules[].on`.
const BUILTIN_TRIGGERS: [&str; 6] = [
    "title",
    "body",
    "parent",
    "relations",
    "contract",
    "assignee",
];
/// Maximum reset rules on one type.
const MAX_RULES: usize = 10;
/// Maximum triggers in one rule's `on` list.
const MAX_TRIGGERS: usize = 10;
/// Maximum target fields in one rule's `set` map.
const MAX_TARGETS: usize = 20;

/// Schema rule that resets one or more fields on a type when any listed trigger changes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ResetRule {
    /// Trigger names: `title`, `body`, `parent`, `relations`, `relations.<key>`, `contract`,
    /// `assignee`, or another field or reference of the same type.
    pub on: Vec<String>,
    /// Map of target own field (or `assignee`) to its reset value, or `null` to clear it.
    pub set: BTreeMap<String, Value>,
    /// When true, apply the reset even if the same save explicitly changed that target field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
}

/// Validate every rule in `tree_type.reset_rules`.
pub fn validate(tree_type: &TreeType) -> Result<()> {
    ensure!(
        tree_type.reset_rules.len() <= MAX_RULES,
        "reset_rules takes at most {MAX_RULES} rules"
    );
    let mut claimed = BTreeSet::new();
    for rule in &tree_type.reset_rules {
        ensure!(
            (1..=MAX_TRIGGERS).contains(&rule.on.len()),
            "reset_rules.on takes 1 to {MAX_TRIGGERS} trigger names"
        );
        let mut seen = BTreeSet::new();
        for trigger in &rule.on {
            ensure!(
                seen.insert(trigger.as_str()),
                "duplicate reset_rules.on trigger {trigger}"
            );
            ensure!(
                valid_trigger(trigger, tree_type),
                "unknown reset_rules.on trigger {trigger}"
            );
        }
        ensure!(
            (1..=MAX_TARGETS).contains(&rule.set.len()),
            "reset_rules.set takes 1 to {MAX_TARGETS} fields"
        );
        for (target, value) in &rule.set {
            ensure!(
                !seen.contains(target.as_str()),
                "reset_rules cannot name {target} in both on and set"
            );
            ensure!(
                claimed.insert(target.as_str()),
                "reset_rules sets {target} in more than one rule"
            );
            validate_target(target, value, tree_type)?;
        }
    }
    Ok(())
}

/// Apply all `reset_rules` of `kind` to `saved_data` when updating `old`.
/// Evaluates triggers against the pre-rule snapshot so rules do not cascade, and returns the
/// sorted list of field names whose value was reset by a rule.
pub fn apply(
    w: &Workspace,
    kind: &str,
    old: Option<&Object>,
    (parent, relations): (Option<&str>, &Relations),
    saved_data: &mut Value,
) -> Vec<String> {
    let Some(old) = old else {
        return vec![];
    };
    let types = schema(w).types;
    let Some(tree_type) = types.get(kind) else {
        return vec![];
    };
    if tree_type.reset_rules.is_empty() {
        return vec![];
    }
    let old_rev = old.current();
    let incoming = saved_data.clone();
    let mut contract_changed = None;
    let mut reset_fields = BTreeSet::new();
    for rule in &tree_type.reset_rules {
        let triggered = rule.on.iter().any(|trigger| match trigger.as_str() {
            "parent" => resolved(w, old_rev.parent.as_deref()) != resolved(w, parent),
            "relations" => old_rev.relations != *relations,
            "contract" => *contract_changed.get_or_insert_with(|| {
                contract_with(w, &types, kind, &old_rev.data, true)
                    != contract_with(w, &types, kind, &incoming, true)
            }),
            other => match other.strip_prefix("relations.") {
                Some(key) => !edges_of(&old_rev.relations, key).eq(edges_of(relations, key)),
                None => match tree_type.references.get(other).filter(|r| r.multiple) {
                    Some(ref_rule) => {
                        ref_set(w, &ref_rule.target, value_of(&old_rev.data, other))
                            != ref_set(w, &ref_rule.target, value_of(&incoming, other))
                    }
                    None => value_of(&old_rev.data, other) != value_of(&incoming, other),
                },
            },
        });
        if !triggered {
            continue;
        }
        for (field, value) in &rule.set {
            let target_changed = value_of(&old_rev.data, field) != value_of(&incoming, field);
            if target_changed && !rule.force {
                continue;
            }
            if value.is_null() {
                saved_data.as_object_mut().map(|map| map.remove(field));
            } else {
                saved_data[field] = value.clone();
            }
            if value_of(&incoming, field) != value_of(saved_data, field) {
                reset_fields.insert(field.clone());
            } else {
                reset_fields.remove(field);
            }
        }
    }
    reset_fields.into_iter().collect()
}

fn validate_target(target: &str, value: &Value, tree_type: &TreeType) -> Result<()> {
    if target == "assignee" {
        ensure!(
            value.is_null() || value.as_str().is_some_and(|s| !s.trim().is_empty()),
            "assignee: invalid reset_rules.set value, expected non-empty string or null"
        );
        return Ok(());
    }
    let Some(field_rule) = tree_type.fields.get(target) else {
        bail!("unknown reset_rules.set field {target}");
    };
    ensure!(
        field_rule.source() == "own",
        "{target}: only an own field takes reset_rules.set"
    );
    if let Some(error) = crate::field_types::refusal(target, field_rule, value) {
        bail!("{target}: invalid reset_rules.set value: {error}");
    }
    if tree_type.required_fields.contains_key(target) && is_empty(value) {
        bail!("{target}: reset_rules.set cannot clear a required field");
    }
    Ok(())
}

fn valid_trigger(trigger: &str, tree_type: &TreeType) -> bool {
    if BUILTIN_TRIGGERS.contains(&trigger)
        || tree_type.fields.contains_key(trigger)
        || tree_type.references.contains_key(trigger)
    {
        return true;
    }
    trigger
        .strip_prefix("relations.")
        .is_some_and(|key| !key.is_empty() && crate::commands::identifier(key).is_ok())
}

fn resolved<'a>(w: &'a Workspace, parent: Option<&'a str>) -> Option<&'a str> {
    parent.map(|p| resolve_address(w, p))
}

fn value_of<'a>(data: &'a Value, field: &str) -> Option<&'a Value> {
    data.get(field).filter(|v| !v.is_null())
}

/// Canonical resolved address set of a `multiple: true` reference field, ignoring array order.
fn ref_set(w: &Workspace, target: &str, value: Option<&Value>) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let Some(value) = value else {
        return set;
    };
    let mut push = |item: &Value| match item.as_str() {
        Some(text) => {
            let full = match text.contains(':') {
                true => text.to_owned(),
                false => format!("{target}:{text}"),
            };
            set.insert(resolve_address(w, &full).to_owned());
        }
        None => {
            set.insert(item.to_string());
        }
    };
    match value {
        Value::Array(items) => items.iter().for_each(push),
        other => push(other),
    }
    set
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
#[path = "field_reset_rule_tests.rs"]
mod tests;
