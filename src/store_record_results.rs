//! Record test outcomes for one commit in one MCP call. It is the only way to write results.
//!
//! The member supplies the commit and the results. Joppa supplies the actor from the
//! session and the time from its server clock: a call that supplies actor or at is
//! refused before any write. Each record is newer than every earlier report, so the
//! latest record of a test decides it. A record names only the tests it ran: an
//! omitted test gets no result, and a skip or todo in a record is never a pass.
//! The block test_results of the tree schema gives the status names, the fields of a
//! result and the largest record, see result_shape. Each result is stored under the address
//! of each of its test nodes, see record_bind. The reply names in unbound the tests of the
//! record that have no present test node.
use super::*;
use crate::ac_tests::TestResult;
use crate::result_shape::ResultShape;
use serde::Deserialize;

/// The ids of the present objects that each ref field of the block can name.
type Refs = std::collections::BTreeMap<String, std::collections::BTreeSet<String>>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    #[serde(default)]
    commit: String,
    results: Vec<Outcome>,
    /// true checks and binds the record without a write (the reply of the dry run).
    #[serde(default)]
    #[allow(dead_code)]
    dry_run: bool,
}

#[derive(Debug, Deserialize)]
struct Outcome {
    test: String,
    status: String,
    /// The fields of the result. The block test_results decides which are permitted.
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

/// Upper bound on results in one direct HTTP `POST /api/write` upload.
pub const BULK_MAX_RESULTS: usize = 10_000;

/// Check the input against the test rules and turn it into stored results. Nothing is
/// written here.
fn parse(
    args: &Value,
    shape: &ResultShape,
    refs: &Refs,
    max_results: Option<usize>,
) -> Result<(String, Vec<TestResult>)> {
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
    // A block with commit_required false takes a record without a commit.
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
    for outcome in record.results {
        ensure!(!outcome.test.trim().is_empty(), "each result needs a test");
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
    Ok((record.commit, results))
}

/// Store one record of test outcomes and append its journal event.
pub async fn record_results(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    args: &Value,
) -> Result<Value> {
    record_results_with_max(pool, workspace, actor, args, None).await
}

/// Store up to `BULK_MAX_RESULTS` outcomes in one atomic HTTP write-key call.
pub async fn record_results_bulk(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    args: &Value,
) -> Result<Value> {
    record_results_with_max(pool, workspace, actor, args, Some(BULK_MAX_RESULTS)).await
}

async fn record_results_with_max(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    args: &Value,
    max_results: Option<usize>,
) -> Result<Value> {
    let name = workspace;
    // The bulk HTTP record replies before its statuses (record_pending.rs).
    let defer = max_results.is_some();
    // A dry run reads only: it takes no writer turn and no write lock.
    let dry = args["dry_run"] == true;
    // The writers of one workspace wait here, so they hold at most 1 connection.
    let _turn = match dry {
        false => Some(super::writer::turn(name).await),
        true => None,
    };
    let mut conn = pool.get().await?;
    let tx = conn.build_transaction().read_only(dry).start().await?;
    let workspace = resolve_workspace(&*tx, workspace).await?;
    access::check(&*tx, &workspace, actor, false).await?;
    access::refuse_viewer(&*tx, &workspace, actor).await?;
    if !dry {
        super::writer::resolved(name, &workspace);
        tx.execute(
            "SELECT pg_advisory_xact_lock(hashtextextended($1,91827102))",
            &[&workspace],
        )
        .await?;
    }
    // The latest schema revision gives the test rules.
    let shape: ResultShape = tx
        .query_opt("SELECT (value->'test_results')::text FROM joppa.state_revisions WHERE workspace=$1 AND section='tree_schema' AND key='' ORDER BY revision DESC LIMIT 1", &[&workspace])
        .await?
        .and_then(|row| row.get::<_, Option<String>>(0))
        .map(|text| serde_json::from_str(&text))
        .transpose()?
        .context("the tree schema has no test_results block")?;
    ensure!(
        crate::write_key::current().is_none() || shape.key_write,
        "test_results.key_write is not enabled in the tree schema"
    );
    // The present objects that each ref field can name.
    let mut refs = Refs::new();
    for field in &shape.fields {
        if let Some(target) = &field.target {
            let ids = tx
                .query(
                    "SELECT local_id FROM joppa.objects WHERE workspace=$1 AND kind=$2 AND present",
                    &[&workspace, target],
                )
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect();
            refs.insert(field.name.clone(), ids);
        }
    }
    let (commit, results) = parse(args, &shape, &refs, max_results)?;
    // Each result binds to its test node. A name with no present test node is unbound.
    let count = results.len();
    let (results, unbound) = super::record_bind::bind(&*tx, &workspace, results).await?;
    if dry {
        // An unbound test stays in results under its own name, so it is not counted.
        let bound = results
            .iter()
            .filter(|r| !unbound.contains(&r.address))
            .count();
        return Ok(
            json!({"dry_run": true, "commit": commit, "tests": count, "bound": bound, "unbound": unbound}),
        );
    }
    let body = serde_json::to_string(&results)?;
    let hash = crate::digest_hex::sha256_hex(format!("record\n{commit}\n{body}").as_bytes());
    let event = |report: i64, repeat: bool| {
        Command::RecordReport(crate::commands::RecordReportOp {
            report,
            commit: commit.clone(),
            branch: "record".into(),
            tests: count as u64,
            repeat,
        })
    };
    // Each new record is newer than every stored report of the workspace.
    let inserted = tx.query_opt(
        "INSERT INTO joppa.test_reports(workspace,commit_sha,commit_time,commit_order,branch,default_branch,dirty,full_run,uploader,stamp_hash,junit,recorded) SELECT $1,$2,NULL,COALESCE(MAX(commit_order),0)+1,'record',true,false,false,$3,$4,'',true FROM joppa.test_reports WHERE workspace=$1 ON CONFLICT (workspace,commit_sha,stamp_hash) DO NOTHING RETURNING id",
        &[&workspace, &commit, &actor, &hash],
    ).await?;
    let Some(row) = inserted else {
        let id: i64 = tx.query_one("SELECT id FROM joppa.test_reports WHERE workspace=$1 AND commit_sha=$2 AND stamp_hash=$3", &[&workspace,&commit,&hash]).await?.get(0);
        // An identical repeat is a new receipt of the same record.
        tx.execute(
            "INSERT INTO joppa.test_report_receipts(report_id) VALUES($1)",
            &[&id],
        )
        .await?;
        let (position, kept) =
            super::record_report::record_report(&*tx, &workspace, actor, event(id, true), defer)
                .await?;
        tx.commit().await?;
        kept.into_iter().for_each(state_cache::Kept::keep);
        if defer {
            super::record_pending::pour(pool, &workspace);
        }
        return Ok(
            json!({"record": id, "commit": commit, "tests": count, "replayed": true, "actor": actor, "position": position, "unbound": unbound}),
        );
    };
    let id: i64 = row.get(0);
    let sql = "INSERT INTO joppa.test_results(report_id,address,status,duration_ms,message,status_name,fields) SELECT $1,x.address,x.status,x.duration_ms,x.message,x.status_name,x.fields FROM jsonb_to_recordset($2::text::jsonb) x(address text,status text,duration_ms bigint,message text,status_name text,fields jsonb)";
    for part in results.chunks(super::stream::PART) {
        tx.execute(sql, &[&id, &serde_json::to_string(part)?])
            .await?;
    }
    super::reports_dims::store(&*tx, id, &results).await?;
    let (position, kept) =
        super::record_report::record_report(&*tx, &workspace, actor, event(id, false), defer)
            .await?;
    tx.commit().await?;
    kept.into_iter().for_each(state_cache::Kept::keep);
    if defer {
        super::record_pending::pour(pool, &workspace);
    }
    Ok(
        json!({"record": id, "commit": commit, "tests": count, "replayed": false, "actor": actor, "position": position, "unbound": unbound}),
    )
}

#[cfg(test)]
#[path = "store_record_results_tests.rs"]
mod tests;
