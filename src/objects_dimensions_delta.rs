//! Part of objects_dimensions.rs: dimension tones of one write. Only recomputed nodes get new
//! tones while untouched nodes keep stored tones. Full `project` runs only when dimensions
//! change, an unedited present child inherits changed dimension values, or a cycle appears.
use super::super::projection::store_rows;
use super::super::tone_items::{PRIORITY, highest, rule_of};
use super::*;

struct Cycle;

pub(in crate::store) struct DimRows {
    pub(in crate::store) kinds: BTreeMap<String, String>,
    pub(in crate::store) children: BTreeMap<String, Vec<String>>,
    pub(in crate::store) linked: BTreeMap<String, BTreeSet<String>>,
    pub(in crate::store) stored: BTreeMap<String, Value>,
}

/// Store the dimension values and tones of the nodes `nodes` after the write that changed
/// `dirty`. Reuses the graph rows that the status delta already read.
pub(in crate::store) async fn update(
    client: &impl GenericClient,
    workspace: &str,
    (state, previous): (&Workspace, &Workspace),
    dirty: &BTreeSet<String>,
    nodes: &BTreeSet<String>,
    rows: DimRows,
    loaded: Option<(&BTreeSet<String>, super::super::reports::Loaded)>,
) -> Result<()> {
    let dimensions = dims::dimensions(state);
    if dimensions != dims::dimensions(previous) {
        return project(client, workspace, state).await;
    }
    if dimensions.is_empty() || dirty.is_empty() && nodes.is_empty() {
        return Ok(());
    }
    // A changed node with present children outside dirty gives them other values: run project.
    for address in dirty {
        let new = dims::effective_of(state, &dimensions, address);
        let unreached = !nodes.contains(address)
            || rows
                .children
                .get(address)
                .is_some_and(|c| c.iter().any(|x| !dirty.contains(x)));
        if unreached && new != dims::effective_of(previous, &dimensions, address) {
            return project(client, workspace, state).await;
        }
    }
    let values: Vec<Value> = dirty
        .iter()
        .map(|a| json!({"address":a,"value":dims::effective_of(state, &dimensions, a)}))
        .collect();
    store_rows(client, workspace, "dims", &values).await?;
    // The values of each node that a tone reads.
    let read = nodes.iter().chain(rows.children.values().flatten());
    let read = read.chain(rows.linked.values().flatten());
    let effective: BTreeMap<&str, _> = read
        .map(|a| (a.as_str(), dims::effective_of(state, &dimensions, a)))
        .collect();
    let types = crate::objects::schema(state).types;
    let combos = dims::combinations(&dimensions);
    // Own/tests nodes outside `covered` keep their stored dim_tones when already projected.
    let keep_stored: BTreeSet<String> = match loaded {
        Some((covered, _)) => rows
            .kinds
            .iter()
            .filter(|(a, k)| {
                nodes.contains(*a)
                    && !covered.contains(*a)
                    && matches!(rule_of(&types, k), "own" | "tests")
                    && combos.iter().all(|c| {
                        !dims::applies(effective.get(a.as_str()).and_then(Option::as_ref), c)
                            || rows
                                .stored
                                .get(*a)
                                .and_then(|t| t.get(dims::key(c)))
                                .and_then(Value::as_str)
                                .is_some()
                    })
            })
            .map(|(a, _)| a.clone())
            .collect(),
        None => BTreeSet::new(),
    };
    // Walk::tone reads statuses only for recomputed addresses in `nodes`.
    let tested: Vec<String> = rows
        .kinds
        .iter()
        .filter(|(a, k)| {
            nodes.contains(*a)
                && !keep_stored.contains(*a)
                && crate::manual_checks::reads_status(types.get(*k))
        })
        .map(|(a, _)| a.clone())
        .collect();
    let (mut criteria, rules) = super::super::reports::criteria_and_rules(state, &tested)?;
    // A children or links node reads statuses only for manual checks (zero live tests).
    criteria.retain(|(a, listed, _)| {
        let rule = rows.kinds.get(a).map_or("none", |k| rule_of(&types, k));
        matches!(rule, "own" | "tests") || listed.as_ref().is_none_or(|l| l.tests.is_empty())
    });
    let keys: Vec<String> = dimensions.iter().map(|d| d.field.clone()).collect();
    let needs_rows = criteria
        .iter()
        .any(|(_, l, _)| l.as_ref().is_some_and(|l| !l.keys.is_empty()));
    let ok = |(t, _): &(&BTreeSet<String>, _)| {
        criteria
            .iter()
            .all(|(a, l, _)| l.as_ref().is_none_or(|l| l.keys.is_empty()) || t.contains(a))
    };
    let (reports, results) = if !needs_rows {
        Default::default()
    } else if let Some((_, loaded)) = loaded.filter(ok) {
        loaded
    } else {
        super::super::reports::results_of(
            client,
            workspace,
            &criteria,
            &keys,
            rules.reset_on_change,
        )
        .await?
    };
    let checks = crate::manual_checks::Checks::of(state, &tested);
    let mut tones: BTreeMap<&String, serde_json::Map<String, Value>> = BTreeMap::new();
    for combination in &combos {
        let counted = results
            .iter()
            .filter(|(_, r)| dims::counts(r.fields.as_ref(), combination));
        let statuses =
            super::super::reports::compute(criteria.clone(), &reports, counted, &rules, &checks)?;
        let applies =
            |a: &str| dims::applies(effective.get(a).and_then(Option::as_ref), combination);
        let key = dims::key(combination);
        let mut memo = BTreeMap::new();
        for address in nodes.iter().filter(|a| applies(a)) {
            let mut walk = Walk {
                rows: &rows,
                types: &types,
                nodes,
                keep_stored: &keep_stored,
                statuses: &statuses,
                applies: &applies,
                key: &key,
            };
            let Ok(tone) = walk.tone(address, &mut memo, &mut BTreeSet::new()) else {
                return project(client, workspace, state).await;
            };
            if let Some(tone) = tone {
                tones
                    .entry(address)
                    .or_default()
                    .insert(key.clone(), json!(tone));
            }
        }
    }
    let values: Vec<Value> = nodes
        .iter()
        .map(|a| json!({"address":a,"value":tones.remove(a)}))
        .collect();
    store_rows(client, workspace, "dim_tones", &values).await?;
    Ok(())
}

/// The tones of one combination, as `tone_of` in objects_tones.rs.
struct Walk<'a, F: Fn(&str) -> bool> {
    rows: &'a DimRows,
    types: &'a BTreeMap<String, crate::objects::TreeType>,
    nodes: &'a BTreeSet<String>,
    keep_stored: &'a BTreeSet<String>,
    statuses: &'a BTreeMap<String, Value>,
    applies: &'a F,
    key: &'a str,
}

impl<F: Fn(&str) -> bool> Walk<'_, F> {
    fn tone(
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
