//! Part of `objects_typed_save`: the contract of a document, the part of its data whose change
//! resets the criteria at and below the node (rule contract_only_reset). The owner, the assignee
//! and each typed field that does not reset leave it. A reference to a source becomes the title,
//! the body and the live file hashes of that source, so a new source of the same text and the
//! same files changes no contract.
use super::*;
use std::borrow::Cow;

/// The data of a document of `kind` without the parts that reset nothing, with optional
/// unordered set comparison for `multiple: true` reference fields.
pub(crate) fn contract_with<'a>(
    w: &Workspace,
    types: &BTreeMap<String, TreeType>,
    kind: &str,
    data: &'a Value,
    unordered: bool,
) -> Cow<'a, Value> {
    let Some(map) = data.as_object() else {
        return Cow::Borrowed(data);
    };
    let t = types.get(kind);
    let role = t.map_or("", |t| t.role.as_str());
    let quiet = |field: &str| {
        matches!(field, "owner" | "assignee")
            || t.and_then(|t| t.fields.get(field))
                .is_some_and(|rule| !rule.resets(role))
    };
    let mut out = serde_json::Map::new();
    for (field, value) in map {
        if quiet(field) {
            continue;
        }
        let reference = t.and_then(|t| t.references.get(field));
        let is_source =
            reference.is_some_and(|r| types.get(&r.target).is_some_and(|target| target.source));
        let value = match reference {
            Some(rule) if is_source => sources(w, &rule.target, value, unordered && rule.multiple),
            Some(rule) if unordered && rule.multiple => ref_set(w, &rule.target, value),
            _ => value.clone(),
        };
        out.insert(field.clone(), value);
    }
    Cow::Owned(Value::Object(out))
}

/// Each source of a reference value as its title, body and live file hashes. When `unordered`
/// is true, sort and deduplicate array entries so array order never alters the contract.
fn sources(w: &Workspace, target: &str, value: &Value, unordered: bool) -> Value {
    let one = |text: &str| -> Value {
        let address = match text.contains(':') {
            true => text.to_owned(),
            false => format!("{target}:{text}"),
        };
        let address = resolve_address(w, &address);
        let Some(object) = w.objects.get(address) else {
            return Value::String(text.to_owned());
        };
        let data = &object.current().data;
        let mut files: Vec<&str> = w
            .notes
            .get(address)
            .into_iter()
            .flat_map(|n| n.attachments.values())
            .filter(|a| !a.removed)
            .map(|a| a.hash.as_str())
            .collect();
        files.sort_unstable();
        serde_json::json!({"title": data["title"], "body": data["body"], "files": files})
    };
    match value {
        Value::String(text) => one(text),
        Value::Array(items) => {
            let mut list: Vec<Value> = items
                .iter()
                .map(|i| i.as_str().map_or_else(|| i.clone(), one))
                .collect();
            if unordered {
                let mut keyed: Vec<(String, Value)> =
                    list.into_iter().map(|v| (v.to_string(), v)).collect();
                keyed.sort_by(|a, b| a.0.cmp(&b.0));
                keyed.dedup_by(|a, b| a.0 == b.0);
                list = keyed.into_iter().map(|(_, v)| v).collect();
            }
            Value::Array(list)
        }
        other => other.clone(),
    }
}

/// Canonical sorted, deduplicated addresses of a `multiple: true` non-source reference array.
fn ref_set(w: &Workspace, target: &str, value: &Value) -> Value {
    let Value::Array(items) = value else {
        return value.clone();
    };
    let mut keyed: Vec<(String, Value)> = items
        .iter()
        .map(|item| match item.as_str() {
            Some(text) => {
                let full = match text.contains(':') {
                    true => text.to_owned(),
                    false => format!("{target}:{text}"),
                };
                let resolved = resolve_address(w, &full).to_owned();
                (resolved.clone(), Value::String(resolved))
            }
            None => (item.to_string(), item.clone()),
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed.dedup_by(|a, b| a.0 == b.0);
    Value::Array(keyed.into_iter().map(|(_, v)| v).collect())
}
