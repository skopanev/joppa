//! Tree/link tone walk for `objects_dimensions_delta`.
use super::super::super::tone_items::{PRIORITY, highest, rule_of};
use super::{Cycle, DimRows};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The tones of one combination, as `tone_of` in objects_tones.rs.
pub(super) struct Walk<'a, F: Fn(&str) -> bool> {
    pub(super) rows: &'a DimRows,
    pub(super) types: &'a BTreeMap<String, crate::objects::TreeType>,
    pub(super) nodes: &'a BTreeSet<String>,
    pub(super) keep_stored: &'a BTreeSet<String>,
    pub(super) statuses: &'a BTreeMap<String, Value>,
    pub(super) applies: &'a F,
    pub(super) key: &'a str,
}

impl<F: Fn(&str) -> bool> Walk<'_, F> {
    pub(super) fn tone(
        &mut self,
        address: &str,
        memo: &mut BTreeMap<String, Option<&'static str>>,
        seen: &mut BTreeSet<String>,
    ) -> std::result::Result<Option<&'static str>, Cycle> {
        if let Some(t) = memo.get(address) {
            return Ok(*t);
        }
        let Some(kind) = self.rows.kinds.get(address) else {
            return Ok(None);
        };
        if !seen.insert(address.to_owned()) {
            return Err(Cycle);
        }
        let rule = rule_of(self.types, kind);
        let own = match rule {
            "own" | "tests" if self.keep_stored.contains(address) => self
                .rows
                .stored
                .get(address)
                .and_then(|t| t[self.key].as_str())
                .map(stored_tone),
            "own" | "tests" => Some(
                match self
                    .statuses
                    .get(address)
                    .and_then(|s| s["status"].as_str())
                {
                    Some("green") => "green",
                    Some("red") => "red",
                    _ => "blue",
                },
            ),
            "children" | "links" => {
                let counted: Vec<String> = match rule {
                    "children" => self.rows.children.get(address).cloned().unwrap_or_default(),
                    _ => self
                        .rows
                        .linked
                        .get(address)
                        .into_iter()
                        .flatten()
                        .cloned()
                        .collect(),
                };
                let mut found = vec![];
                for c in counted.iter().filter(|c| (self.applies)(c)) {
                    let tone = match self.nodes.contains(c) {
                        true => self.tone(c, memo, seen)?,
                        false => self
                            .rows
                            .stored
                            .get(c)
                            .and_then(|t| t[self.key].as_str())
                            .map(stored_tone),
                    };
                    found.extend(tone);
                }
                let manual = || crate::manual_checks::tone(self.statuses.get(address));
                Some(highest(found).or_else(manual).unwrap_or("orange"))
            }
            "none" => None,
            _ => Some("orange"),
        };
        memo.insert(address.to_owned(), own);
        Ok(own)
    }
}

/// A stored tone as one of the rollup tones. Another stored value counts as blue.
fn stored_tone(tone: &str) -> &'static str {
    PRIORITY.into_iter().find(|t| *t == tone).unwrap_or("blue")
}
