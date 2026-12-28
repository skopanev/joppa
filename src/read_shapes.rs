//! Smaller shapes of large read replies, for clients with a reply size limit.
use serde_json::Value;

/// Resolve a requested field that is not a direct top-level key of `item`: derived keys,
/// `status` (the signal tone), dotted paths (`data.x`), and bare typed data fields.
fn projected_field(item: &Value, field: &str) -> Option<Value> {
    if let Some(value) = crate::read_compact::derived(item, field) {
        return Some(value);
    }
    if field == "status" {
        return Some(item["signal"]["tone"].clone());
    }
    if field.contains('.') {
        let value = field
            .split('.')
            .try_fold(item, |cur, key| cur.get(key))
            .cloned()
            .unwrap_or(Value::Null);
        return Some(value);
    }
    let head = crate::read_compact::head(field);
    if !crate::read_compact::LIST_FIELDS.contains(&head)
        && !crate::read_compact::DETAIL_FIELDS.contains(&head)
    {
        let value = item["data"]
            .get(field)
            .or_else(|| item["computed"].get(field))
            .cloned()
            .unwrap_or(Value::Null);
        return Some(value);
    }
    None
}

/// Keep only the named keys of one list item. The address always stays.
pub fn keep_fields(item: &mut Value, fields: &[String]) {
    let extra: Vec<(&str, Value)> = fields
        .iter()
        .filter(|f| item.get(f.as_str()).is_none())
        .filter_map(|f| projected_field(item, f).map(|v| (f.as_str(), v)))
        .collect();
    for (field, value) in extra {
        item[field] = value;
    }
    if let Some(map) = item.as_object_mut() {
        map.retain(|key, _| key == "address" || fields.iter().any(|f| f == key));
    }
}

/// Keep only the named keys in each entry of `items` of a list reply.
pub fn keep_item_fields(mut reply: Value, fields: Option<&[String]>) -> Value {
    if let Some(fields) = fields
        && let Some(items) = reply.get_mut("items").and_then(Value::as_array_mut)
    {
        for item in items {
            keep_fields(item, fields);
        }
    }
    reply
}

/// Read the optional `fields` argument: a list of key names. A removed key is refused.
pub fn fields_argument(value: &Value) -> anyhow::Result<Option<Vec<String>>> {
    let fields = match value {
        Value::Null => return Ok(None),
        Value::Array(names) => names
            .iter()
            .map(|n| {
                n.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow::anyhow!("fields is a list of key names"))
            })
            .collect::<anyhow::Result<Vec<_>>>()?,
        _ => anyhow::bail!("fields is a list of key names"),
    };
    check_removed(&fields)?;
    Ok(Some(fields))
}

/// Refuse a field that names a removed reply key, such as work_ready.
pub fn check_removed(fields: &[String]) -> anyhow::Result<()> {
    match fields
        .iter()
        .find_map(|f| crate::removed_ops::removed_read_key(f))
    {
        Some(refusal) => Err(anyhow::anyhow!(refusal)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_field_with_a_removed_key_is_refused() {
        // ac:q2qmqne7
        for name in ["work_ready", "waits_for"] {
            let error = fields_argument(&json!(["title", name])).unwrap_err();
            assert_eq!(error.to_string(), format!("{name} was removed"));
        }
        assert!(fields_argument(&json!(["title"])).is_ok());
    }

    #[test]
    fn keep_fields_keeps_the_address_and_the_named_keys() {
        let mut item = json!({"address":"ac:a","title":"T","process":{},"signal":{}});
        keep_fields(&mut item, &["title".into()]);
        assert_eq!(item, json!({"address":"ac:a","title":"T"}));
    }

    #[test]
    fn keep_fields_projects_status_dotted_and_bare_data_fields() {
        let mut item = json!({
            "address": "task:a",
            "title": "T",
            "signal": {"tone": "green", "label": "Done"},
            "data": {"stage": "done", "tags": ["v1"]},
            "computed": {"roll": "ok"}
        });
        let wanted = [
            "status",
            "stage",
            "data.stage",
            "tags",
            "roll",
            "missing_field",
        ]
        .map(String::from);
        keep_fields(&mut item, &wanted);
        assert_eq!(
            item,
            json!({
                "address": "task:a",
                "status": "green",
                "stage": "done",
                "data.stage": "done",
                "tags": ["v1"],
                "roll": "ok",
                "missing_field": null
            })
        );
    }

    #[test]
    fn keep_item_fields_leaves_single_object_without_items_key() {
        let single = json!({"address": "ac:a", "title": "A"});
        let out = keep_item_fields(single.clone(), Some(&["title".into()]));
        assert_eq!(out, single);
        assert!(out.get("items").is_none());
    }
}
