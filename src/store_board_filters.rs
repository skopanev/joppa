//! Part of `store_board_lists`: incremental update of board filter field values.
use super::*;
use crate::filter_dimensions::Dimension;
use crate::filter_fields::MAX_VALUES;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum FilterVal {
    Bool(bool),
    Text(String, bool),
}

impl FilterVal {
    fn from_json(entry: &Value) -> Option<Self> {
        let list = entry["list"].as_bool()?;
        match &entry["value"] {
            Value::Bool(flag) if !list => Some(Self::Bool(*flag)),
            Value::String(text) => Some(Self::Text(text.clone(), list)),
            _ => None,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Bool(flag) => json!({"value": flag, "list": false}),
            Self::Text(text, list) => json!({"value": text, "list": list}),
        }
    }
}

fn collect_vals(value: &Value, out: &mut BTreeSet<FilterVal>) {
    match value {
        Value::Bool(flag) => {
            out.insert(FilterVal::Bool(*flag));
        }
        Value::String(text) => {
            out.insert(FilterVal::Text(text.clone(), false));
        }
        Value::Array(items) => out.extend(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|t| FilterVal::Text(t.to_owned(), true)),
        ),
        _ => {}
    }
}

fn has_val(value: &Value, target: &FilterVal) -> bool {
    match (value, target) {
        (Value::Bool(a), FilterVal::Bool(b)) => a == b,
        (Value::String(a), FilterVal::Text(b, false)) => a == b,
        (Value::Array(items), FilterVal::Text(b, true)) => {
            items.iter().any(|i| i.as_str() == Some(b.as_str()))
        }
        _ => false,
    }
}

fn update_one_field(
    state: &Workspace,
    entry: &mut Value,
    field: &str,
    deltas: &[Delta<'_>],
) -> Option<()> {
    let (mut old_v, mut new_v) = (BTreeSet::new(), BTreeSet::new());
    for (old, new) in deltas {
        if let Some(o) = old.filter(|o| o.current().present) {
            collect_vals(&o.current().data[field], &mut old_v);
        }
        if let Some(n) = new.filter(|o| o.current().present) {
            collect_vals(&n.current().data[field], &mut new_v);
        }
    }
    if old_v == new_v {
        return Some(());
    }
    let mut set: BTreeSet<FilterVal> = entry["values"]
        .as_array()?
        .iter()
        .map(FilterVal::from_json)
        .collect::<Option<_>>()?;
    let was_capped = set.len() >= MAX_VALUES;
    set.extend(new_v.difference(&old_v).cloned());
    while set.len() > MAX_VALUES {
        set.pop_last();
    }
    for r in old_v.difference(&new_v) {
        if !set.contains(r) {
            continue;
        }
        if !state
            .objects
            .values()
            .any(|o| o.current().present && has_val(&o.current().data[field], r))
        {
            if was_capped {
                *entry = crate::filter_fields::values(state, &[field.to_owned()])[0].clone();
                return Some(());
            }
            set.remove(r);
        }
    }
    entry["values"] = Value::Array(set.iter().map(FilterVal::to_json).collect());
    Some(())
}

pub(super) fn update_filters(
    state: &Workspace,
    stored: Value,
    deltas: &[Delta<'_>],
    dimensions: &[Dimension],
) -> Option<Value> {
    let fields = crate::objects::schema(state).filters.unwrap_or_default();
    let mut entries = stored.as_array()?.clone();
    if entries.len() != fields.len()
        || entries
            .iter()
            .zip(&fields)
            .any(|(e, f)| e["field"].as_str() != Some(f.as_str()))
    {
        return None;
    }
    let enums = crate::field_types::enum_values(state);
    let fixed: BTreeSet<&str> = enums
        .iter()
        .chain(dimensions)
        .map(|d| d.field.as_str())
        .collect();
    for (entry, field) in entries.iter_mut().zip(&fields) {
        if !fixed.contains(field.as_str()) {
            update_one_field(state, entry, field, deltas)?;
        }
    }
    let filters = crate::filter_dimensions::with_values(Value::Array(entries), &enums);
    Some(crate::filter_dimensions::with_values(filters, dimensions))
}
