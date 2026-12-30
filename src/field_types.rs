//! The data field types of a tree type: `fields` in set_tree_schema, such as
//! {"env": {"type": "enum", "values": ["dev", "prod"]}}. A save refuses a value of another
//! type, and set_tree_schema refuses a rule that a present object breaks. A field that the
//! rules do not name takes any value. With `from` other than own the server computes the value
//! (computed_fields.rs), and a save refuses a sent value of it.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The status tones that a map of `from` status names.
pub const TONES: [&str; 5] = ["red", "orange", "yellow", "blue", "green"];

/// The types of a data field.
pub const TYPES: [&str; 5] = ["text", "number", "boolean", "enum", "list"];

/// The type of one data field: `enum` needs its values, and `list` may limit its elements.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FieldType {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
    /// The source of the value: own (the default), status, children, links or parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// With `from` status: the value of each status tone of the node. A tone without a value
    /// gives no value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub map: BTreeMap<String, String>,
    /// Whether a new value resets the criteria at and below the node. Without it, a field of a
    /// type with the role test resets and a field of any other type does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_on_change: Option<bool>,
    /// True shows the field on the web card of an object. The MCP tree does not give it.
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        deserialize_with = "board_flag"
    )]
    pub board: bool,
    /// True lets the workspace write key save this field on a present object.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub key_write: bool,
}

/// The board flag: true, or false or null. A refusal names the flag.
fn board_flag<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    match Value::deserialize(d)? {
        Value::Bool(flag) => Ok(flag),
        // A null clears the flag, as a null board field of a type does.
        Value::Null => Ok(false),
        other => Err(serde::de::Error::custom(format!(
            "board is true or false, not {other}"
        ))),
    }
}

/// The sources of a field value.
pub const SOURCES: [&str; 5] = ["own", "status", "children", "links", "parent"];

impl FieldType {
    /// Whether a new value of the field resets, for a type with `role`.
    pub fn resets(&self, role: &str) -> bool {
        self.reset_on_change
            .unwrap_or(role == crate::test_nodes::ROLE)
    }

    /// The source of the value: own when the rule names none.
    pub fn source(&self) -> &str {
        self.from.as_deref().unwrap_or("own")
    }
}

/// Refuse a rule with an unknown type, an enum without values, values on another type, an
/// unknown source, links on a field that is not an enum, or children on a field that is not
/// an enum or a list.
pub fn validate_rule(field: &str, rule: &FieldType) -> Result<()> {
    let name = field.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && field.len() <= 32
        && field
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !["title", "body"].contains(&field);
    ensure!(
        name,
        "a typed field is a lowercase name of up to 32 characters, not title or body: {field}"
    );
    ensure!(
        TYPES.contains(&rule.kind.as_str()),
        "{field}: a field type is text, number, boolean, enum or list"
    );
    match rule.kind.as_str() {
        "enum" => ensure!(
            !rule.values.is_empty(),
            "{field}: an enum field needs values"
        ),
        "list" => {}
        _ => ensure!(
            rule.values.is_empty(),
            "{field}: only an enum or a list field has values"
        ),
    }
    ensure!(
        SOURCES.contains(&rule.source()),
        "{field}: from is own, status, children, links or parent"
    );
    if rule.source() == "status" {
        ensure!(
            rule.kind == "enum" && !rule.map.is_empty(),
            "{field}: from status takes an enum field with a map of tones"
        );
        for (tone, value) in &rule.map {
            ensure!(
                TONES.contains(&tone.as_str()),
                "{field}: a map key is a tone: red, orange, yellow, blue or green"
            );
            ensure!(
                rule.values.contains(value),
                "{field}: the map value {value} is not one of the values"
            );
        }
    } else {
        ensure!(rule.map.is_empty(), "{field}: only from status takes a map");
    }
    let list_children = rule.kind == "list" && rule.source() == "children";
    ensure!(
        !matches!(rule.source(), "children" | "links") || rule.kind == "enum" || list_children,
        "{field}: only an enum field takes its value from children or links, and a list field from children"
    );
    ensure!(
        !rule.key_write || rule.source() == "own",
        "{field}: only an own field takes key_write"
    );
    ensure!(
        !rule.key_write || field != "workspace",
        "workspace cannot take key_write"
    );
    Ok(())
}

/// The refusal of a value of `field`, or None when the rule accepts it. A null has no value.
pub fn refusal(field: &str, rule: &FieldType, value: &Value) -> Option<String> {
    let one_of = || format!("{field} is one of {}", rule.values.join(", "));
    let allowed = |text: &str| rule.values.is_empty() || rule.values.iter().any(|v| v == text);
    match (rule.kind.as_str(), value) {
        (_, Value::Null) => None,
        ("text", Value::String(_)) | ("number", Value::Number(_)) | ("boolean", Value::Bool(_)) => {
            None
        }
        ("enum", Value::String(text)) if allowed(text) => None,
        ("enum", _) => Some(one_of()),
        ("list", Value::Array(items)) if items.iter().all(|i| i.as_str().is_some_and(allowed)) => {
            None
        }
        ("list", _) if !rule.values.is_empty() => {
            Some(format!("{field} is a list of {}", rule.values.join(", ")))
        }
        ("list", _) => Some(format!("{field} is a list of texts")),
        ("boolean", _) => Some(format!("{field} is true or false")),
        ("number", _) => Some(format!("{field} is a number")),
        _ => Some(format!("{field} is a text")),
    }
}

/// The values of each typed enum field of the schema, the values of all types together, as
/// the board filter drop-downs offer them.
pub fn enum_values(w: &crate::model::Workspace) -> Vec<crate::filter_dimensions::Dimension> {
    let mut found: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for t in crate::objects::schema(w).types.values() {
        for (field, rule) in t.fields.iter().filter(|(_, r)| r.kind == "enum") {
            found
                .entry(field.clone())
                .or_default()
                .extend(rule.values.clone());
        }
    }
    found
        .into_iter()
        .map(|(field, mut values)| {
            values.sort();
            values.dedup();
            crate::filter_dimensions::Dimension {
                field,
                values,
                strict: false,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ac:sigd1mxp
    #[test]
    fn the_board_flag_is_a_boolean_and_false_is_not_written() {
        let shown: FieldType = serde_json::from_value(json!({"type":"text","board":true})).unwrap();
        assert!(shown.board);
        assert_eq!(serde_json::to_value(&shown).unwrap()["board"], true);
        let hidden: FieldType =
            serde_json::from_value(json!({"type":"text","board":false})).unwrap();
        assert_eq!(
            serde_json::to_value(&hidden).unwrap(),
            json!({"type":"text"})
        );
        let error = serde_json::from_value::<FieldType>(json!({"type":"text","board":"yes"}));
        let error = error.unwrap_err().to_string();
        assert!(error.contains("board"), "{error}");
    }

    #[test]
    fn only_an_own_field_takes_key_write_and_false_is_omitted() {
        let own: FieldType = serde_json::from_value(
            json!({"type":"enum","values":["todo","done"],"key_write":true}),
        )
        .unwrap();
        validate_rule("stage", &own).unwrap();
        assert_eq!(serde_json::to_value(&own).unwrap()["key_write"], true);
        let plain: FieldType =
            serde_json::from_value(json!({"type":"text","key_write":false})).unwrap();
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({"type":"text"})
        );
        let computed: FieldType = serde_json::from_value(json!({
            "type":"enum",
            "values":["todo","done"],
            "from":"children",
            "key_write":true
        }))
        .unwrap();
        let error = validate_rule("stage", &computed).unwrap_err().to_string();
        assert_eq!(error, "stage: only an own field takes key_write");
        let ws_field: FieldType =
            serde_json::from_value(json!({"type":"text","key_write":true})).unwrap();
        let ws_err = validate_rule("workspace", &ws_field)
            .unwrap_err()
            .to_string();
        assert_eq!(ws_err, "workspace cannot take key_write");
    }
}
