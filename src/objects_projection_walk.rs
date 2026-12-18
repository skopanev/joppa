//! Part of objects_projection_delta.rs: the tone of one recomputed node, by the same rules as
//! the full rebuild (objects_tones.rs). A node outside the recomputed set gives its stored
//! value.
use super::*;

impl Rows {
    /// Extract the graph and stored dimension tones for `dimensions::update` without more SQL.
    pub(super) fn into_dims(self, nodes: &BTreeSet<String>) -> super::super::dimensions::DimRows {
        let kinds = nodes
            .iter()
            .filter_map(|a| {
                let b = self.base.get(a).filter(|b| b["present"] == true)?;
                Some((a.clone(), b["kind"].as_str()?.to_owned()))
            })
            .collect();
        let children = self
            .children
            .into_iter()
            .filter(|(k, _)| nodes.contains(k))
            .collect();
        super::super::dimensions::DimRows {
            kinds,
            children,
            linked: self.linked,
            stored: self.dim_tones,
        }
    }

    /// The counted nodes below a node of the `children` or `links` rule.
    fn below(&self, address: &str, rule: &str) -> Vec<String> {
        match rule {
            "children" => self.children.get(address).cloned().unwrap_or_default(),
            "links" => self
                .linked
                .get(address)
                .into_iter()
                .flatten()
                .cloned()
                .collect(),
            _ => vec![],
        }
    }

    /// The stored tone of a node outside the recomputed set; None when a parent does not
    /// count it.
    fn stored_tone(&self, address: &str, types: &Types) -> Option<&str> {
        let base = self.base.get(address).filter(|b| b["present"] == true)?;
        if rule_of(types, base["kind"].as_str()?) == "none" {
            return None;
        }
        let (rollup, _) = self.stored.get(address)?;
        rollup["signal"]["tone"]
            .as_str()
            .or_else(|| base["signal"]["tone"].as_str())
    }

    /// The tone of a node: the new one when it is recomputed, else the stored one.
    pub(super) fn tone_of<'a>(
        &'a self,
        address: &str,
        nodes: &BTreeSet<String>,
        tones: &BTreeMap<String, Option<&'static str>>,
        types: &Types,
    ) -> Option<&'a str> {
        if nodes.contains(address) {
            return tones.get(address).copied().flatten();
        }
        self.stored_tone(address, types)
    }

    /// The label of the new tone of a recomputed node: the label of a manual check that gave the
    /// tone, else the label of the status rule.
    pub(super) fn label(&self, address: &str, types: &Types, tone: &str) -> &'static str {
        let base = &self.base[address];
        let counted = self.children.get(address).is_some_and(|c| !c.is_empty())
            || self.linked.get(address).is_some_and(|l| !l.is_empty());
        let kind = base["kind"].as_str().unwrap_or_default();
        let rule = label(rule_of(types, kind), tone, counted);
        crate::manual_checks::label(self.stored.get(address).map(|s| &s.1), tone, rule)
    }

    /// The new tone of a recomputed node, as `tone_of` in objects_tones.rs.
    pub(super) fn tone(
        &self,
        address: &str,
        types: &Types,
        nodes: &BTreeSet<String>,
        memo: &mut BTreeMap<String, Option<&'static str>>,
        seen: &mut BTreeSet<String>,
    ) -> std::result::Result<Option<&'static str>, Cycle> {
        if let Some(t) = memo.get(address) {
            return Ok(*t);
        }
        let Some(base) = self.base.get(address).filter(|b| b["present"] == true) else {
            memo.insert(address.to_owned(), None);
            return Ok(None);
        };
        if !seen.insert(address.to_owned()) {
            return Err(Cycle);
        }
        let rule = rule_of(types, base["kind"].as_str().unwrap_or_default());
        let own = match rule {
            "own" | "tests" => {
                let status = self.stored.get(address).map(|(_, s)| &s["status"]);
                Some(match status.and_then(Value::as_str) {
                    Some("green") => "green",
                    Some("red") => "red",
                    _ => "blue",
                })
            }
            "children" | "links" => {
                let mut found = vec![];
                for c in self.below(address, rule) {
                    let tone = if nodes.contains(&c) {
                        self.tone(&c, types, nodes, memo, seen)?
                    } else {
                        self.stored_tone(&c, types).and_then(static_tone)
                    };
                    found.extend(tone);
                }
                let manual = || crate::manual_checks::tone(self.stored.get(address).map(|s| &s.1));
                Some(highest(found).or_else(manual).unwrap_or("orange"))
            }
            "none" => None,
            _ => Some("orange"),
        };
        memo.insert(address.to_owned(), own);
        Ok(own)
    }
}

/// A stored tone as one of the rollup tones; another stored value counts as blue.
fn static_tone(tone: &str) -> Option<&'static str> {
    PRIORITY.into_iter().find(|t| *t == tone).or(Some("blue"))
}

/// The parent of a node, by its current address.
pub(super) fn parent(w: &Workspace, address: &str) -> Option<String> {
    let parent = w.objects.get(address)?.current().parent.as_deref()?;
    Some(crate::objects::resolve_address(w, parent).to_owned())
}

/// The targets of the counted links of a node: its depends_on and related edges and its
/// reference fields. A flow counts for no status rule.
pub(super) fn link_targets(w: &Workspace, address: &str) -> Vec<String> {
    let Some(o) = w.objects.get(address) else {
        return vec![];
    };
    let r = o.current();
    let mut out: Vec<String> = r.counted().map(|e| e.to.clone()).collect();
    if let Ok(targets) = crate::objects::stored_reference_targets(w, &o.kind, &r.data) {
        out.extend(targets.into_iter().map(|(_, target, _)| target));
    }
    out.iter()
        .map(|t| crate::objects::resolve_address(w, t).to_owned())
        .collect()
}

/// True when `address` is a test node in `state` or `previous`.
pub(super) fn is_test(
    state: &Workspace,
    previous: &Workspace,
    types: &Types,
    address: &str,
) -> bool {
    [state, previous].iter().any(|w| {
        w.objects.get(address).is_some_and(|o| {
            types
                .get(&o.kind)
                .is_some_and(|t| t.role == crate::test_nodes::ROLE)
        })
    })
}

/// Subset of `dirty` whose status, rollup, or dimension inputs changed between `previous` and
/// `state`. Empty means stored `test_status`, `rollup`, `dims`, and `dim_tones` stay exact.
pub(super) fn status_dirty(
    state: &Workspace,
    previous: &Workspace,
    dirty: &BTreeSet<String>,
) -> BTreeSet<String> {
    let dims = crate::filter_dimensions::dimensions(state);
    // Manual check expiry passes the same state twice (`ptr::eq`) with due addresses in `dirty`.
    if std::ptr::eq(state, previous)
        || state.object_aliases != previous.object_aliases
        || state.ac_tests != previous.ac_tests
        || dims != crate::filter_dimensions::dimensions(previous)
    {
        return dirty.clone();
    }
    let same_bounds =
        std::sync::Arc::ptr_eq(&state.criterion_boundaries, &previous.criterion_boundaries);
    let same_titles =
        std::sync::Arc::ptr_eq(&state.former_test_titles, &previous.former_test_titles);
    let files_same = |a: &str| {
        let ann = crate::objects::annotation_address(state, a);
        let prev = crate::objects::annotation_address(previous, a);
        ann == prev
            && match (state.notes.get(&ann), previous.notes.get(&prev)) {
                (None, None) => true,
                (Some(n), Some(o)) => {
                    std::sync::Arc::ptr_eq(n, o) || n.attachments == o.attachments
                }
                (Some(n), None) | (None, Some(n)) => n.attachments.is_empty(),
            }
    };
    let same = |a: &str| {
        (same_bounds || state.criterion_boundaries.get(a) == previous.criterion_boundaries.get(a))
            && (same_titles
                || state.former_test_titles.get(a) == previous.former_test_titles.get(a))
            && files_same(a)
            && crate::objects::verification(state, a) == crate::objects::verification(previous, a)
            && crate::filter_dimensions::effective_of(state, &dims, a)
                == crate::filter_dimensions::effective_of(previous, &dims, a)
            && match (state.objects.get(a), previous.objects.get(a)) {
                (Some(new), Some(old)) if std::sync::Arc::ptr_eq(new, old) => true,
                (Some(new), Some(old)) => {
                    let (n, o) = (new.current(), old.current());
                    new.kind == old.kind
                        && n.present == o.present
                        && parent(state, a) == parent(previous, a)
                        && n.data.get("title") == o.data.get("title")
                        && n.data.get("tests") == o.data.get("tests")
                        && n.data.get("status") == o.data.get("status")
                        && link_targets(state, a) == link_targets(previous, a)
                }
                _ => false,
            }
    };
    dirty.iter().filter(|a| !same(a)).cloned().collect()
}
