//! Per-report summaries of test result field values (`joppa.test_report_dims`).
//! A summary records each report's row count and, for every short string field, its distinct
//! values and non-null count. Dimension-aware status reads use it to skip older reports that
//! cannot contain an undecided dimension value.
use super::*;
use crate::ac_tests::TestResult;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Maximum string length tracked as an exact dimension value in a report summary.
const MAX_VALUE_CHARS: usize = 128;
/// Maximum distinct values per field per report before marking that field as overflow.
const MAX_DISTINCT: usize = 64;
/// Maximum Cartesian product size of possible dimension tags in one report.
const MAX_TAGS: usize = 64;

/// One tuple of dimension values in the order of `keys`. `None` is absent or JSON null.
pub(in crate::store) type DimTag = Vec<Option<String>>;
/// Summaries indexed by report ID.
pub(in crate::store) type ReportDimsMap = HashMap<i64, ReportDims>;

/// Stored summary of one report's result fields.
#[derive(Clone, Debug, Default)]
pub(in crate::store) struct ReportDims {
    pub(in crate::store) total_rows: i64,
    pub(in crate::store) fields: BTreeMap<String, FieldStats>,
}

/// Summary of one field key across all rows of one report.
#[derive(Clone, Debug)]
pub(in crate::store) struct FieldStats {
    pub(in crate::store) count: i64,
    /// `None` when the field overflowed `MAX_DISTINCT` or had a non-string non-null value.
    pub(in crate::store) values: Option<Vec<String>>,
}

/// Parse one row's `fields` JSON from `joppa.test_report_dims`.
pub(in crate::store) fn parse(total_rows: i64, text: &str) -> Result<ReportDims> {
    let raw: Value = serde_json::from_str(text)?;
    let mut fields = BTreeMap::new();
    for (key, entry) in raw.as_object().into_iter().flatten() {
        let count = entry["n"].as_i64().unwrap_or(0);
        let values = entry.get("v").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        });
        fields.insert(key.clone(), FieldStats { count, values });
    }
    Ok(ReportDims { total_rows, fields })
}

/// Summarize `results` in memory and store one row in `joppa.test_report_dims`.
pub(in crate::store) async fn store(
    client: &impl GenericClient,
    report_id: i64,
    results: &[TestResult],
) -> Result<()> {
    let (total_rows, fields) = summarize(results);
    let sql = "INSERT INTO joppa.test_report_dims(report_id,total_rows,fields) VALUES($1,$2,$3::text::jsonb) ON CONFLICT (report_id) DO NOTHING";
    client
        .execute(sql, &[&report_id, &total_rows, &fields.to_string()])
        .await?;
    Ok(())
}

/// Build the `(total_rows, fields)` JSON payload matching migration 093.
pub(in crate::store) fn summarize(results: &[TestResult]) -> (i32, Value) {
    let mut stats: BTreeMap<&str, (i64, bool, BTreeSet<&str>)> = BTreeMap::new();
    for row in results {
        let Some(map) = row.fields.as_ref().and_then(Value::as_object) else {
            continue;
        };
        for (key, val) in map {
            let entry = stats
                .entry(key.as_str())
                .or_insert((0, false, BTreeSet::new()));
            match val {
                Value::Null => {}
                Value::String(s) if s.chars().count() <= MAX_VALUE_CHARS => {
                    entry.0 += 1;
                    if !entry.1 {
                        entry.2.insert(s.as_str());
                        if entry.2.len() > MAX_DISTINCT {
                            entry.1 = true;
                            entry.2.clear();
                        }
                    }
                }
                _ => {
                    entry.1 = true;
                    entry.2.clear();
                }
            }
        }
    }
    let mut out = serde_json::Map::new();
    for (key, (n, overflow, vals)) in stats {
        let v = if overflow {
            Value::Null
        } else {
            Value::Array(vals.into_iter().map(|s| json!(s)).collect())
        };
        out.insert(key.to_owned(), json!({"n": n, "v": v}));
    }
    (results.len() as i32, Value::Object(out))
}

/// All `DimTag` values that rows in one report can produce for `keys`.
/// Returns `None` when the report has no summary or any key overflowed.
pub(in crate::store) fn possible_dims(
    dims: Option<&ReportDims>,
    keys: &[String],
) -> Option<Vec<DimTag>> {
    let dims = dims?;
    if dims.total_rows == 0 {
        return Some(vec![]);
    }
    let mut tags: Vec<DimTag> = vec![vec![]];
    for key in keys {
        let mut options: Vec<Option<String>> = match dims.fields.get(key) {
            Some(FieldStats { values: None, .. }) => return None,
            Some(FieldStats {
                count,
                values: Some(vals),
            }) => {
                let mut opts: Vec<Option<String>> = vals.iter().cloned().map(Some).collect();
                if *count < dims.total_rows {
                    opts.push(None);
                }
                opts
            }
            None => vec![None],
        };
        options.sort();
        options.dedup();
        if tags.len().saturating_mul(options.len()) > MAX_TAGS {
            return None;
        }
        let mut next = Vec::with_capacity(tags.len() * options.len());
        for tag in &tags {
            for opt in &options {
                let mut combined = tag.clone();
                combined.push(opt.clone());
                next.push(combined);
            }
        }
        tags = next;
    }
    Some(tags)
}

/// Include every report sharing a non-empty commit with any ID in `ids`.
pub(in crate::store) fn expand_commits(
    reports: &[crate::ac_tests::Report],
    ids: impl Iterator<Item = i64>,
) -> Vec<i64> {
    let picked: std::collections::HashSet<i64> = ids.collect();
    let commits: std::collections::HashSet<&str> = reports
        .iter()
        .filter(|r| picked.contains(&r.id) && !r.commit.is_empty())
        .map(|r| r.commit.as_str())
        .collect();
    reports
        .iter()
        .filter(|r| {
            picked.contains(&r.id) || (!r.commit.is_empty() && commits.contains(r.commit.as_str()))
        })
        .map(|r| r.id)
        .collect()
}

/// Extract the exact `DimTag` of one result's `fields` JSON for `keys`.
/// Returns `None` if any key holds a non-string non-null JSON value.
pub(in crate::store) fn tag_from_fields(fields: Option<&Value>, keys: &[String]) -> Option<DimTag> {
    let mut tag = Vec::with_capacity(keys.len());
    for key in keys {
        match fields.and_then(|f| f.get(key)) {
            None | Some(Value::Null) => tag.push(None),
            Some(Value::String(s)) => tag.push(Some(s.clone())),
            Some(_) => return None,
        }
    }
    Some(tag)
}

/// True when a report/result `tag` can count for a concrete dimension combination `combo`.
pub(in crate::store) fn tag_matches(tag: &DimTag, combo: &DimTag, strict: &[bool]) -> bool {
    tag.len() == combo.len()
        && tag
            .iter()
            .zip(combo)
            .zip(strict)
            .all(|((t, c), &is_strict)| match (t, c) {
                (None, Some(_)) => !is_strict,
                (None, None) | (Some(_), None) => true,
                (Some(tv), Some(cv)) => tv == cv,
            })
}

/// Convert a dimension combination map (`field -> value`) to a `DimTag` ordered by `keys`.
pub(in crate::store) fn combo_tag(combo: &BTreeMap<String, String>, keys: &[String]) -> DimTag {
    keys.iter().map(|k| combo.get(k).cloned()).collect()
}

/// Concrete combinations touched by `report_ids`, or `None` if any report has unknown dims.
pub(in crate::store) fn touched_combos(
    report_dims: &ReportDimsMap,
    report_ids: &[i64],
    keys: &[String],
    strict: &[bool],
    combos: &[BTreeMap<String, String>],
) -> Option<(Vec<DimTag>, BTreeSet<String>)> {
    let mut seen_tags: Vec<DimTag> = vec![];
    for id in report_ids {
        let tags = possible_dims(report_dims.get(id), keys)?;
        seen_tags.extend(tags);
    }
    let mut tags = vec![];
    let mut json_keys = BTreeSet::new();
    for combo in combos {
        let ct = combo_tag(combo, keys);
        if seen_tags.iter().any(|t| tag_matches(t, &ct, strict)) {
            tags.push(ct);
            json_keys.insert(crate::filter_dimensions::key(combo));
        }
    }
    Some((tags, json_keys))
}
