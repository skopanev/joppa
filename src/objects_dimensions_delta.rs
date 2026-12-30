//! Part of objects_dimensions.rs: dimension tones of one write. Only recomputed nodes get new
//! tones while untouched nodes keep stored tones. Pure report uploads skip recomputing
//! untouched combinations when every applicable node already holds stored tones for them.
use super::super::projection::store_rows;
use super::super::tone_items::rule_of;
use super::*;

#[path = "objects_dimensions_walk.rs"]
mod walk;
use walk::Walk;

pub(super) struct Cycle;

pub(in crate::store) struct DimRows {
    pub(in crate::store) kinds: BTreeMap<String, String>,
    pub(in crate::store) children: BTreeMap<String, Vec<String>>,
    pub(in crate::store) linked: BTreeMap<String, BTreeSet<String>>,
    pub(in crate::store) stored: BTreeMap<String, Value>,
}

/// Store the dimension values and tones of `nodes` after a write that changed `dirty`.
/// When `touched` names only the combinations affected by incoming reports (and `dirty` is
/// empty), untouched combinations preserve their stored `dim_tones` when already present.
#[allow(clippy::too_many_arguments)]
pub(in crate::store) async fn update(
    client: &impl GenericClient,
    workspace: &str,
    (state, previous): (&Workspace, &Workspace),
    dirty: &BTreeSet<String>,
    nodes: &BTreeSet<String>,
    rows: DimRows,
    loaded: Option<(&BTreeSet<String>, super::super::reports::Loaded)>,
    touched: Option<&BTreeSet<String>>,
) -> Result<()> {
    let dimensions = dims::dimensions(state);
    if dimensions != dims::dimensions(previous) {
        return project(client, workspace, state).await;
    }
    if dimensions.is_empty() || dirty.is_empty() && nodes.is_empty() {
        return Ok(());
    }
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
    if !dirty.is_empty() {
        let values: Vec<Value> = dirty
            .iter()
            .map(|a| json!({"address":a,"value":dims::effective_of(state, &dimensions, a)}))
            .collect();
        store_rows(client, workspace, "dims", &values).await?;
    }
    let read = nodes.iter().chain(rows.children.values().flatten());
    let read = read.chain(rows.linked.values().flatten());
    let effective: BTreeMap<&str, _> = read
        .map(|a| (a.as_str(), dims::effective_of(state, &dimensions, a)))
        .collect();
    let types = crate::objects::schema(state).types;
    let combos = dims::combinations(&dimensions);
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
    criteria.retain(|(a, listed, _)| {
        let rule = rows.kinds.get(a).map_or("none", |k| rule_of(&types, k));
        matches!(rule, "own" | "tests") || listed.as_ref().is_none_or(|l| l.tests.is_empty())
    });
    let keys: Vec<String> = dimensions.iter().map(|d| d.field.clone()).collect();
    let strict: Vec<bool> = dimensions.iter().map(|d| d.strict).collect();
    let needs_rows = criteria
        .iter()
        .any(|(_, l, _)| l.as_ref().is_some_and(|l| !l.keys.is_empty()));
    let ok = |(t, _): &(&BTreeSet<String>, _)| {
        criteria
            .iter()
            .all(|(a, l, _)| l.as_ref().is_none_or(|l| l.keys.is_empty()) || t.contains(a))
    };
    let (mut reports, mut results) = if !needs_rows {
        Default::default()
    } else if let Some((_, loaded)) = loaded.filter(ok) {
        loaded
    } else {
        super::super::reports::results_of(
            client,
            workspace,
            &criteria,
            &keys,
            &strict,
            rules.reset_on_change,
        )
        .await?
    };
    let mut loaded_full = touched.is_none();
    let checks = crate::manual_checks::Checks::of(state, &tested);
    let mut tones: BTreeMap<&String, serde_json::Map<String, Value>> = BTreeMap::new();
    for combination in &combos {
        let applies =
            |a: &str| dims::applies(effective.get(a).and_then(Option::as_ref), combination);
        let key = dims::key(combination);
        let untouched = dirty.is_empty() && touched.is_some_and(|t| !t.contains(&key));
        if untouched && copy_stored(&rows, &types, nodes, &applies, &key, &mut tones) {
            continue;
        }
        if untouched && needs_rows && !loaded_full {
            (reports, results) = super::super::reports::results_of(
                client,
                workspace,
                &criteria,
                &keys,
                &strict,
                rules.reset_on_change,
            )
            .await?;
            loaded_full = true;
        }
        let counted = results
            .iter()
            .filter(|(_, r)| dims::counts(r.fields.as_ref(), combination, &dimensions));
        let statuses =
            super::super::reports::compute(criteria.clone(), &reports, counted, &rules, &checks)?;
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

/// Copy stored tones for an untouched combination when every applicable counted node has one.
fn copy_stored<'a>(
    rows: &DimRows,
    types: &BTreeMap<String, crate::objects::TreeType>,
    nodes: &'a BTreeSet<String>,
    applies: &impl Fn(&str) -> bool,
    key: &str,
    tones: &mut BTreeMap<&'a String, serde_json::Map<String, Value>>,
) -> bool {
    let mut ready: Vec<(&'a String, &str)> = vec![];
    for address in nodes.iter().filter(|a| applies(a)) {
        let Some(kind) = rows.kinds.get(address) else {
            continue;
        };
        if rule_of(types, kind) == "none" {
            continue;
        }
        let Some(tone) = rows
            .stored
            .get(address)
            .and_then(|t| t.get(key))
            .and_then(Value::as_str)
        else {
            return false;
        };
        ready.push((address, tone));
    }
    for (address, tone) in ready {
        tones
            .entry(address)
            .or_default()
            .insert(key.to_owned(), json!(tone));
    }
    true
}
