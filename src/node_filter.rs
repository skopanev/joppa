//! Shared node filters for `joppa_objects`, `joppa_search`, `/objects`, and `/search`.
//! `parent`, `kind`, `status`, `owner`, and `assignee` accept one string or a list of strings.
//! `assignee: ""` keeps unassigned nodes. `data`, `data_any`, `data_all`, `data_none`, `changed`,
//! `range`, `empty`, `filled`, `blocked`, `has_tests`, `comment_prefix` and `tiers` compose on `o`.
use crate::status_colors::STATUS_TONES;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

#[path = "node_filter_children.rs"]
mod children;
#[path = "node_filter_fields.rs"]
mod fields;
#[path = "node_filter_lists.rs"]
mod lists;
#[path = "node_filter_memo.rs"]
pub(crate) mod memo;
#[path = "node_filter_sets.rs"]
mod sets;
#[path = "node_filter_sql.rs"]
mod sql;
pub use fields::{Changed, Range, journal_time};
pub(crate) use lists::has_aliases;
pub use sets::DataSets;
use sets::list;
pub use sql::{ASSIGNEE, Bound, Kept, Ranks, SUBTREE, TONE, bind, kept_by_sets};

/// The node filters of one read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeFilter {
    pub parent: Option<String>,
    pub parents: Option<Vec<String>>,
    pub depth: Option<i32>,
    pub kinds: Option<Vec<String>>,
    pub statuses: Option<Vec<String>>,
    pub owner: Option<String>,
    pub owners: Option<Vec<String>>,
    pub assignee: Option<String>,
    pub assignees: Option<Vec<String>>,
    pub data: Option<String>,
    pub not_data: Option<String>,
    pub has_tests: Option<bool>,
    pub comment_prefix: Option<String>,
    pub blocked: Option<bool>,
    pub sets: DataSets,
    pub changed: Option<Changed>,
    pub range: Option<Vec<Range>>,
    pub empty: Option<Vec<Vec<String>>>,
    pub filled: Option<Vec<Vec<String>>>,
    pub children: children::Children,
    /// The filters of each tier, in order.
    pub tiers: Option<Vec<NodeFilter>>,
    /// Equal-rank OR branches inside one tier.
    pub any_of: Option<Vec<NodeFilter>>,
    /// AND clauses (each may hold `any_of`) inside one tier.
    pub all_of: Option<Vec<NodeFilter>>,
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
        for key in ["any_of", "all_of"] {
            ensure!(
                a.get(key).is_none_or(Value::is_null),
                "{key} is valid only inside a tier"
            );
        }
        let (parent, parents) = lists::parents(a)?;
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
        let has_parent = parent.as_deref().is_some_and(|p| p != "*") || parents.is_some();
        let depth = depth.or_else(|| has_parent.then_some(1));
        let statuses = list(a, "status")?.map(|tones| {
            tones
                .iter()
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
        let (owner, owners) = lists::owners(a)?;
        let (assignee, assignees) = lists::assignees(a)?;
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
            parents,
            depth,
            kinds: list(a, "kind")?,
            statuses,
            owner,
            owners,
            assignee,
            assignees,
            data: object("data")?,
            not_data: object("not_data")?,
            has_tests: flag("has_tests")?,
            comment_prefix: text("comment_prefix")?,
            blocked: flag("blocked")?,
            sets: DataSets::parse(a)?,
            changed: fields::changed(a)?,
            range: fields::ranges(a)?,
            empty: fields::paths(a, "empty")?,
            filled: fields::paths(a, "filled")?,
            children: children::Children::parse(a)?,
            tiers: sql::tiers(a)?,
            any_of: None,
            all_of: None,
        })
    }

    /// The filters of HTTP query text: comma-separated lists, `depth` and JSON text filters.
    pub fn parse_query(pairs: &[(&str, Option<&str>)]) -> Result<Self> {
        let mut map = Map::new();
        for (name, value) in pairs {
            ensure!(
                *name != "ready" || value.is_none(),
                crate::removed_ops::READY_FILTER
            );
            if *name == "assignee" && *value == Some("") {
                map.insert("assignee".into(), Value::from(""));
                continue;
            }
            let Some(value) = value.filter(|v| !v.is_empty()) else {
                continue;
            };
            let value = match *name {
                "parent" | "kind" | "status" | "owner" | "assignee" if value.contains(',') => {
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
        let core = self.parents.is_some() || self.depth.is_some() || self.kinds.is_some();
        let meta = self.statuses.is_some() || self.owner.is_some() || self.assignee.is_some();
        let fields = self.changed.is_some() || self.range.is_some() || self.empty.is_some();
        let group = self.tiers.is_some() || self.any_of.is_some() || self.all_of.is_some();
        self.parent.as_deref().is_some_and(|p| p != "*")
            || core
            || meta
            || self.data.is_some()
            || self.keeps()
            || self.blocked.is_some()
            || self.sets.is_set()
            || fields
            || self.filled.is_some()
            || !self.children.is_empty()
            || group
    }

    /// True when `node_filter_keep` must run its secondary address query.
    pub fn keeps(&self) -> bool {
        self.not_data.is_some()
            || self.has_tests.is_some()
            || self.comment_prefix.is_some()
            || self.owners.is_some()
            || self.assignees.is_some()
    }

    /// True when `status` names the tone of archived nodes.
    pub fn archived(&self) -> bool {
        self.statuses
            .iter()
            .flatten()
            .any(|s| s == crate::status_colors::ARCHIVED_TONE)
    }

    /// The type of the read when it names exactly one.
    pub fn one_kind(&self) -> Option<&str> {
        self.kinds.as_deref().and_then(|k| match k {
            [kind] => Some(kind.as_str()),
            _ => None,
        })
    }

    pub fn of(parent: Option<&str>, kind: Option<&str>) -> Self {
        Self {
            parent: parent.map(str::to_owned),
            kinds: kind.map(|k| vec![k.to_owned()]),
            ..Self::default()
        }
    }

    pub fn kind(mut self, kind: &str) -> Self {
        self.kinds = Some(vec![kind.to_owned()]);
        self
    }

    pub fn parent(mut self, parent: &str) -> Self {
        self.parent = Some(parent.to_owned());
        self
    }
}

#[cfg(test)]
#[path = "node_filter_tests.rs"]
mod tests;
