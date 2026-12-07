//! Criterion status from recorded test results (`test_results` rules in `result_shape.rs`).
//! Each listed test counts by its newest eligible record after any `reset_on_change` boundary.
//! With `same_commit: "fail_wins"`, a failure in any record of that commit decides. Skip and todo
//! count only in a recorded `record_results` report, and identical repeats update `receipt_us`.
#[path = "ac_tests_boundary.rs"]
mod boundary;
use crate::result_shape::ResultShape;
use crate::test_rules::outcome;
pub use boundary::Boundary;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TestResult {
    pub address: String,
    /// One of pass, fail, skipped, todo.
    pub status: String,
    pub duration_ms: Option<i64>,
    pub message: Option<String>,
    /// The status name of a schema with its own names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_name: Option<String>,
    /// The extra fields from the schema result shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Value>,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub id: i64,
    pub commit: String,
    /// Receipt order in the workspace. Higher is newer.
    pub order: i64,
    /// A record_results report: its skip and todo results count.
    pub recorded: bool,
    /// First receipt; it orders reports with the same commit order.
    pub received_us: i64,
    /// Latest receipt, including identical repeats; it is compared with the boundary.
    pub receipt_us: i64,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TestStatus {
    pub address: String,
    /// One of pass, fail, skipped, todo, not_run.
    pub status: String,
    pub commit: Option<String>,
    pub message: Option<String>,
    /// The status name of the deciding result, when the schema has its own names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_name: Option<String>,
    /// The extra fields of the deciding result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Value>,
    #[serde(skip)]
    order: Option<i64>,
    /// The report of the row that gives the message and the fields.
    #[serde(skip)]
    pub(crate) row: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CriterionStatus {
    /// One of green, red, blue.
    pub status: String,
    pub reason: Option<String>,
    pub tests_draft: bool,
    pub commit: Option<String>,
    /// The order of the record of the oldest commit; a reply omits it.
    #[serde(skip)]
    pub(crate) oldest_order: Option<i64>,
    pub tests: Vec<TestStatus>,
}

/// Pre-sorted report lookup table so batch status computations index `reports` once instead of
/// cloning and sorting all workspace reports for each test evaluation.
pub struct ReportIndex<'a> {
    by_id: std::collections::HashMap<i64, (usize, &'a Report)>,
}

impl<'a> ReportIndex<'a> {
    pub fn new(reports: &'a [Report]) -> Self {
        let mut ordered: Vec<&'a Report> = reports.iter().collect();
        ordered.sort_by(|a, b| {
            b.order
                .cmp(&a.order)
                .then(b.received_us.cmp(&a.received_us))
        });
        let mut by_id = std::collections::HashMap::with_capacity(ordered.len());
        for (rank, report) in ordered.into_iter().enumerate() {
            by_id.entry(report.id).or_insert((rank, report));
        }
        Self { by_id }
    }
}

fn not_run(address: &str) -> TestStatus {
    TestStatus {
        address: address.into(),
        status: "not_run".into(),
        commit: None,
        message: None,
        status_name: None,
        fields: None,
        order: None,
        row: None,
    }
}

fn test_status_indexed(
    address: &str,
    boundary: Boundary,
    index: &ReportIndex<'_>,
    all: &[(i64, TestResult)],
    rules: &ResultShape,
) -> TestStatus {
    if all.is_empty() || boundary == Boundary::Unreadable {
        return not_run(address);
    }
    let eligible = |r: &Report| match boundary {
        Boundary::None => true,
        Boundary::After(at) => r.receipt_us > at,
        Boundary::Unreadable => false,
    };
    let candidates: Vec<(usize, &Report, &TestResult)> = all
        .iter()
        .filter(|(_, r)| r.address == address)
        .filter_map(|(id, r)| {
            let &(rank, report) = index.by_id.get(id)?;
            let counts = report.recorded || !matches!(r.status.as_str(), "skipped" | "todo");
            (eligible(report) && counts).then_some((rank, report, r))
        })
        .collect();
    let Some(&(_, deciding, _)) = candidates.iter().min_by_key(|(rank, _, _)| *rank) else {
        return not_run(address);
    };
    // The rows of the test from eligible reports of the deciding commit, newest report first.
    let mut rows: Vec<(usize, i64, &TestResult)> = candidates
        .into_iter()
        .filter(|(_, report, _)| match rules.same_commit.as_str() {
            // A record without a commit is a commit of its own.
            "fail_wins" if !deciding.commit.is_empty() => report.commit == deciding.commit,
            _ => report.id == deciding.id,
        })
        .map(|(rank, report, r)| (rank, report.id, r))
        .collect();
    rows.sort_by_key(|(rank, _, _)| *rank);
    // A failure of any record of the commit decides. Else the worst case of the deciding
    // record decides: an older skip or todo never hides a newer result.
    let own = rows.iter().filter(|(_, id, _)| *id == deciding.id);
    let status = if rows.iter().any(|(_, _, r)| r.status == "fail") {
        "fail"
    } else {
        ["skipped", "todo"]
            .into_iter()
            .find(|s| own.clone().any(|(_, _, r)| r.status == *s))
            .unwrap_or("pass")
    };
    // The newest row with the decided status gives the message, the status name and the fields.
    let (report, row) = match rows.into_iter().find(|(_, _, r)| r.status == status) {
        Some((_, id, r)) => (Some(id), Some(r)),
        None => (None, None),
    };
    TestStatus {
        address: address.into(),
        status: status.into(),
        commit: Some(deciding.commit.clone()),
        // Older rows keep the message in its own column. Newer rows keep it in the
        // failure field.
        message: row.filter(|_| status == "fail").and_then(|r| {
            r.message.clone().or_else(|| {
                let field = rules.failure_field.as_deref()?;
                let fields = r.fields.as_ref()?;
                fields.get(field)?.as_str().map(String::from)
            })
        }),
        status_name: row.and_then(|r| r.status_name.clone()),
        fields: row.and_then(|r| r.fields.clone()),
        order: Some(deciding.order),
        row: report,
    }
}

pub fn criterion_status(
    tests: &[String],
    draft: bool,
    boundary: Boundary,
    reports: &[Report],
    results: &[(i64, TestResult)],
    rules: &ResultShape,
) -> CriterionStatus {
    let index = ReportIndex::new(reports);
    criterion_status_indexed(tests, draft, boundary, &index, results, rules)
}

pub fn criterion_status_indexed(
    tests: &[String],
    draft: bool,
    boundary: Boundary,
    index: &ReportIndex<'_>,
    results: &[(i64, TestResult)],
    rules: &ResultShape,
) -> CriterionStatus {
    let boundary = if rules.reset_on_change {
        boundary
    } else {
        Boundary::None
    };
    let statuses: Vec<TestStatus> = tests
        .iter()
        .map(|t| test_status_indexed(t, boundary, index, results, rules))
        .collect();
    // After a change, a draft list is decided when every listed test has an eligible result.
    let decided_after_change =
        matches!(boundary, Boundary::After(_)) && statuses.iter().all(|t| t.status != "not_run");
    let (status, reason) = if tests.is_empty() {
        ("blue", Some("no tests"))
    } else if draft && !decided_after_change {
        ("blue", Some("tests_draft"))
    } else if boundary == Boundary::Unreadable {
        ("blue", Some("the reset time cannot be read"))
    } else if statuses
        .iter()
        .any(|t| rules.red_if_any.iter().any(|o| o == outcome(&t.status)))
    {
        ("red", None)
    } else if !statuses
        .iter()
        .all(|t| rules.green_if_all.iter().any(|o| o == outcome(&t.status)))
    {
        ("blue", Some("not all tests passed"))
    } else {
        ("green", None)
    };
    let oldest = statuses
        .iter()
        .filter(|t| t.order.is_some())
        .min_by_key(|t| t.order);
    CriterionStatus {
        status: status.into(),
        reason: reason.map(String::from),
        tests_draft: draft,
        commit: oldest.and_then(|t| t.commit.clone()),
        oldest_order: oldest.and_then(|t| t.order),
        tests: statuses,
    }
}
