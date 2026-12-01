//! The node filters that every read takes in one form: joppa_objects, joppa_search and their
//! HTTP routes. The filters are `parent` with `depth`, `kind`, `status`, `owner`,
//! `assignee` and `data`. All filters must match. The removed filter `ready` is refused.
//!
//! - `parent` names a node: the read keeps its direct children. `depth: N` keeps the
//!   descendants at most N levels below it, up to 100. Without a parent address, `depth`
//!   counts from the top: `depth: 1` keeps the roots. `parent: "*"` keeps every level.
//! - `kind` and `status` take one value or a list.
//! - `status` is the stored tone of the node: the rollup tone, else the signal tone. The tone
//!   `purple` marks archived nodes: a list read with it also keeps the current archived nodes.
//!   The older name of the tone blue reads as blue (status_colors_alias.rs).
//! - `owner` is `data.owner` and `assignee` is `data.assignee`. Any node can have both.
//!   `assignee: ""` keeps the unassigned nodes: data.assignee is null, absent or "".
//! - `data` is a JSON object that the data of the node contains, as the JSONB operator `@>`. The
//!   data has the computed fields too.
//! - `blocked: true` keeps the nodes that wait on unfinished work, `false` the other nodes
//!   (dependency_sql.rs).
//! - `data_any`, `data_all` and `data_none` match data fields to sets of values
//!   (node_filter_sets.rs). `tiers` keeps the nodes of 1 to 10 filters in order
//!   (node_filter_tiers.rs).
//! - `changed`, `empty` and `filled` test the change time and the value of data fields.
//!
//! The same SQL clause serves every read, with the alias `o` for `joppa.objects`.
use crate::status_colors::STATUS_TONES;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

#[path = "node_filter_fields.rs"]
mod fields;
#[path = "node_filter_sets.rs"]
mod sets;
#[path = "node_filter_sql.rs"]
mod sql;
pub use fields::{Changed, journal_time};
pub use sets::DataSets;
use sets::list;
pub use sql::{ASSIGNEE, Bound, Kept, Ranks, SUBTREE, TONE, bind, kept_by_sets};

/// The node filters of one read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeFilter {
    /// A node address or public item ID, or `*` for every level.
    pub parent: Option<String>,
    pub depth: Option<i32>,
    pub kinds: Option<Vec<String>>,
    pub statuses: Option<Vec<String>>,
    pub owner: Option<String>,
    /// A member ID or an agent alias; "" for the unassigned nodes.
    pub assignee: Option<String>,
    /// The JSON text of the containment filter.
    pub data: Option<String>,
    /// The JSON text of a data object that a kept node does not contain.
    pub not_data: Option<String>,
    /// True keeps the nodes with a present test node child, false the nodes without one.
    pub has_tests: Option<bool>,
    /// Keeps the nodes with a comment that is not withdrawn and whose ID starts with this text.
    pub comment_prefix: Option<String>,
    /// True keeps the blocked nodes, false the nodes that are not blocked.
    pub blocked: Option<bool>,
    pub sets: DataSets,
    /// The last change of a field, and the fields without and with a value (node_filter_fields.rs).
    pub changed: Option<Changed>,
    pub empty: Option<Vec<Vec<String>>>,
    pub filled: Option<Vec<Vec<String>>>,
    /// The filters of each tier, in order. A tier has no tiers.
    pub tiers: Option<Vec<NodeFilter>>,
}

/// The names of the filters, in the order of the reply rules.
pub const NAMES: [&str; 7] = [
    "parent", "depth", "kind", "status", "owner", "assignee", "data",
];

impl NodeFilter {
    /// The filters of MCP arguments. A missing or null filter is absent.
    pub fn parse(a: &Value) -> Result<Self> {
        let text = |name: &str| match a.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
            Some(_) => bail!("{name} must be a non-empty string"),
        };
        ensure!(
            a.get("ready").is_none_or(Value::is_null),
            crate::removed_ops::READY_FILTER
        );
        let parent = text("parent")?;
        // A client with an older tool schema sends a number, a boolean or an object as text.
        let depth = match a.get("depth") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    .filter(|n| (1..=100).contains(n))
                    .context("depth must be an integer from 1 to 100")? as i32,
            ),
        };
        // A parent address reads its direct children unless depth asks for more levels.
        let depth = depth.or_else(|| parent.as_deref().filter(|p| *p != "*").map(|_| 1));
        // A read filter takes the older tone as blue.
        let statuses = list(a, "status")?.map(|tones| {
            (tones.iter())
                .map(|t| crate::status_colors::filter_tone(t).to_owned())
                .collect::<Vec<_>>()
        });
        for tone in statuses.iter().flatten() {
            ensure!(
                STATUS_TONES.contains(&tone.as_str()),
                "unknown status {tone}; use {}",
                STATUS_TONES.join(", ")
            );
        }
        // An empty assignee keeps the unassigned nodes.
        let assignee = match a.get("assignee") {
            Some(Value::String(s)) if s.is_empty() => Some(String::new()),
            _ => text("assignee")?,
        };
        let object = |name: &str| -> Result<Option<String>> {
            match a.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(v @ Value::Object(_)) => Ok(Some(v.to_string())),
                Some(Value::String(s)) if s.trim_start().starts_with('{') => {
                    let v: Value = serde_json::from_str(s)
                        .with_context(|| format!("{name} filter must be an object"))?;
                    Ok(Some(v.to_string()))
                }
                Some(_) => bail!("{name} filter must be an object"),
            }
        };
        let data = object("data")?;
        let flag = |name: &str| -> Result<Option<bool>> {
            match a.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Bool(flag)) => Ok(Some(*flag)),
                Some(Value::String(s)) if s == "true" || s == "false" => Ok(Some(s == "true")),
                Some(_) => bail!("{name} must be true or false"),
            }
        };
        Ok(Self {
            parent,
            depth,
            kinds: list(a, "kind")?,
            statuses,
            owner: text("owner")?,
            assignee,
            data,
            not_data: object("not_data")?,
            has_tests: flag("has_tests")?,
            comment_prefix: text("comment_prefix")?,
            blocked: flag("blocked")?,
            sets: DataSets::parse(a)?,
            changed: fields::changed(a)?,
            empty: fields::paths(a, "empty")?,
            filled: fields::paths(a, "filled")?,
            tiers: sql::tiers(a)?,
        })
    }

    /// The filters of HTTP query text: comma-separated `kind` and `status`, a number `depth`
    /// and JSON text filters. An empty `assignee` keeps the unassigned nodes. `ready` is refused.
    pub fn parse_query(pairs: &[(&str, Option<&str>)]) -> Result<Self> {
        let mut map = Map::new();
        for (name, value) in pairs {
            ensure!(
                *name != "ready" || value.is_none(),
                crate::removed_ops::READY_FILTER
            );
            if *name == "assignee" && *value == Some("") {
                map.insert("assignee".into(), Value::from(""));
            }
            let Some(value) = value.filter(|v| !v.is_empty()) else {
                continue;
            };
            let value = match *name {
                "kind" | "status" if value.contains(',') => {
                    Value::from(value.split(',').map(str::to_owned).collect::<Vec<_>>())
                }
                "depth" => Value::from(value.parse::<i64>().unwrap_or(0)),
                "data" | "not_data" => serde_json::from_str(value)
                    .with_context(|| format!("{name} filter must be an object"))?,
                _ => Value::from(value),
            };
            map.insert((*name).to_owned(), value);
        }
        Self::parse(&Value::Object(map))
    }

    /// True when a filter other than `parent: "*"` is present.
    pub fn narrows(&self) -> bool {
        self.parent.as_deref().is_some_and(|p| p != "*")
            || self.depth.is_some()
            || self.kinds.is_some()
            || self.statuses.is_some()
            || self.owner.is_some()
            || self.assignee.is_some()
            || self.data.is_some()
            || self.keeps().is_some()
            || self.blocked.is_some()
            || self.sets.is_set()
            || self.changed.is_some()
            || self.empty.is_some()
            || self.filled.is_some()
            || self.tiers.is_some()
    }

    /// The filters that a separate read of the kept addresses applies, when one is set.
    pub fn keeps(&self) -> Option<(&Option<String>, &Option<bool>, &Option<String>)> {
        (self.not_data.is_some() || self.has_tests.is_some() || self.comment_prefix.is_some())
            .then_some((&self.not_data, &self.has_tests, &self.comment_prefix))
    }

    /// True when `status` names the tone of archived nodes: a list read then also keeps the
    /// current archived nodes, and the walk below `parent` also passes archived nodes.
    pub fn archived(&self) -> bool {
        let tone = crate::status_colors::ARCHIVED_TONE;
        self.statuses.iter().flatten().any(|s| s == tone)
    }

    /// The type of the read when it names exactly one.
    pub fn one_kind(&self) -> Option<&str> {
        match self.kinds.as_deref() {
            Some([kind]) => Some(kind),
            _ => None,
        }
    }

    /// The filters of a parent and a type, as an internal read gives them.
    pub fn of(parent: Option<&str>, kind: Option<&str>) -> Self {
        Self {
            parent: parent.map(str::to_owned),
            kinds: kind.map(|k| vec![k.to_owned()]),
            ..Self::default()
        }
    }

    /// Keep only nodes of this type.
    pub fn kind(mut self, kind: &str) -> Self {
        self.kinds = Some(vec![kind.to_owned()]);
        self
    }

    /// Keep only the descendants of this node, or every level with `*`.
    pub fn parent(mut self, parent: &str) -> Self {
        self.parent = Some(parent.to_owned());
        self
    }
}

#[cfg(test)]
#[path = "node_filter_tests.rs"]
mod tests;
