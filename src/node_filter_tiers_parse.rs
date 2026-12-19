//! Parsing and validation for `tiers`, `any_of` and `all_of` inside a tier.
use super::NodeFilter;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

const COUNT: &str = "tiers takes 1 to 10 filter objects";
const ANY_OF: &str = "any_of takes 1 to 10 filter objects";
const ALL_OF: &str = "all_of takes 1 to 10 filter objects";

/// The tiers of MCP arguments, or of the JSON text of an HTTP query.
pub fn tiers(a: &Value) -> Result<Option<Vec<NodeFilter>>> {
    let parsed: Value;
    let items = match a.get("tiers") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(items)) => items,
        Some(Value::String(s)) if s.trim_start().starts_with('[') => {
            parsed = serde_json::from_str(s).unwrap_or_default();
            parsed.as_array().context(COUNT)?
        }
        Some(_) => bail!(COUNT),
    };
    ensure!((1..=10).contains(&items.len()), COUNT);
    items
        .iter()
        .map(parse_tier)
        .collect::<Result<_>>()
        .map(Some)
}

fn parse_tier(item: &Value) -> Result<NodeFilter> {
    let map = item
        .as_object()
        .context("each tier must be a filter object")?;
    ensure!(map.get("tiers").is_none(), "tiers cannot nest tiers");
    let has_any = map.get("any_of").is_some_and(|v| !v.is_null());
    let has_all = map.get("all_of").is_some_and(|v| !v.is_null());
    ensure!(
        !(has_any && has_all),
        "a tier cannot combine all_of and any_of"
    );
    if has_all {
        return parse_all_of(map);
    }
    parse_clause(map)
}

fn parse_all_of(map: &Map<String, Value>) -> Result<NodeFilter> {
    let list = map["all_of"].as_array().context(ALL_OF)?;
    ensure!((1..=10).contains(&list.len()), ALL_OF);
    let mut clauses = Vec::with_capacity(list.len());
    for clause in list {
        let cmap = clause
            .as_object()
            .context("each all_of item must be a filter object")?;
        ensure!(cmap.get("tiers").is_none(), "tiers cannot nest tiers");
        ensure!(cmap.get("all_of").is_none(), "all_of cannot nest all_of");
        clauses.push(parse_clause(cmap)?);
    }
    let mut base = map.clone();
    base.remove("all_of");
    let mut filter = NodeFilter::parse(&Value::Object(base))?;
    filter.all_of = Some(clauses);
    Ok(filter)
}

fn parse_clause(map: &Map<String, Value>) -> Result<NodeFilter> {
    let Some(raw) = map.get("any_of").filter(|v| !v.is_null()) else {
        return NodeFilter::parse(&Value::Object(map.clone()));
    };
    let list = raw.as_array().context(ANY_OF)?;
    ensure!((1..=10).contains(&list.len()), ANY_OF);
    let mut branches = Vec::with_capacity(list.len());
    for branch in list {
        ensure!(
            branch.is_object(),
            "each any_of branch must be a filter object"
        );
        ensure!(branch.get("tiers").is_none(), "tiers cannot nest tiers");
        ensure!(branch.get("any_of").is_none(), "any_of cannot nest any_of");
        ensure!(
            branch.get("all_of").is_none(),
            "all_of cannot nest inside any_of"
        );
        branches.push(NodeFilter::parse(branch)?);
    }
    let mut base = map.clone();
    base.remove("any_of");
    let mut filter = NodeFilter::parse(&Value::Object(base))?;
    filter.any_of = Some(branches);
    Ok(filter)
}
