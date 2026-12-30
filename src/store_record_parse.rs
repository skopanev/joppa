//! Input parsing and validation for `store_record_results`.
use super::*;
use crate::ac_tests::TestResult;
use crate::result_shape::ResultShape;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// The ids of the present objects that each ref field of the block can name.
pub(super) type Refs = BTreeMap<String, BTreeSet<String>>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    #[serde(default)]
    commit: String,
    results: Vec<Outcome>,
    #[serde(default)]
    #[allow(dead_code)]
    dry_run: bool,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    expected_revisions: BTreeMap<String, u32>,
}

#[derive(Debug, Deserialize)]
struct Outcome {
    test: String,
    status: String,
    #[serde(default)]
    expected_revision: Option<u32>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

pub(super) struct Parsed {
    pub(super) commit: String,
    pub(super) results: Vec<TestResult>,
    pub(super) request_id: Option<String>,
    pub(super) per_result_revs: Vec<(String, u32)>,
    pub(super) expected_revisions: BTreeMap<String, u32>,
}

/// Check the input against the test rules and turn it into stored results. Nothing is written.
pub(super) fn parse(
    args: &Value,
    shape: &ResultShape,
    refs: &Refs,
    max_results: Option<usize>,
) -> Result<Parsed> {
    let mut input = args.clone();
    if let Some(map) = input.as_object_mut() {
        map.remove("workspace");
        for field in ["actor", "at"] {
            ensure!(
                !map.contains_key(field),
                "{field} comes from the server; do not supply it"
            );
        }
    }
    let record: Record = serde_json::from_value(input)
        .map_err(|e| anyhow::anyhow!("invalid record_results input: {e}"))?;
    if let Some(ref req_id) = record.request_id {
        commands::identifier(req_id)?;
    }
    for (addr, &rev) in &record.expected_revisions {
        ensure!(
            !addr.trim().is_empty(),
            "expected_revisions contains an empty address"
        );
        ensure!(
            rev > 0,
            "expected_revisions.{addr} must be a positive integer"
        );
    }
    let sha = (7..=64).contains(&record.commit.len())
        && record
            .commit
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
    ensure!(
        sha || (record.commit.is_empty() && !shape.commit_required()),
        "commit must be a lowercase git sha"
    );
    ensure!(
        !record.results.is_empty(),
        "results must name at least one test"
    );
    let cap = max_results.map_or(shape.max_results, |m| m.max(shape.max_results));
    ensure!(
        record.results.len() <= cap,
        "a record has at most {cap} results"
    );
    let mut results = Vec::with_capacity(record.results.len());
    let mut per_result_revs = vec![];
    for outcome in record.results {
        ensure!(!outcome.test.trim().is_empty(), "each result needs a test");
        if let Some(rev) = outcome.expected_revision {
            ensure!(
                rev > 0,
                "{}: expected_revision must be positive",
                outcome.test
            );
            per_result_revs.push((outcome.test.clone(), rev));
        }
        let checked = crate::result_check::check(shape, &outcome.status, outcome.extra, refs)
            .map_err(|e| anyhow::anyhow!("{}: {e}", outcome.test))?;
        results.push(TestResult {
            address: outcome.test,
            status: checked.status.into(),
            duration_ms: None,
            message: None,
            status_name: checked.status_name,
            fields: checked.fields,
        });
    }
    Ok(Parsed {
        commit: record.commit,
        results,
        request_id: record.request_id,
        per_result_revs,
        expected_revisions: record.expected_revisions,
    })
}
