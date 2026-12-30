//! Record test outcomes for one commit in one MCP or HTTP write-key call.
//! The server supplies actor and time; optional `request_id`, `expected_revision`, and
//! `expected_revisions` guard against retries and stale test runs (`store_record_guards.rs`).
use super::*;
use crate::result_shape::ResultShape;

#[path = "store_record_parse.rs"]
mod parse;
use parse::{Refs, parse};

/// Upper bound on results in one direct HTTP `POST /api/write` upload.
pub const BULK_MAX_RESULTS: usize = 10_000;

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
    let defer = max_results.is_some();
    let dry = args["dry_run"] == true;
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
    let parsed = parse(args, &shape, &refs, max_results)?;
    let receipt_in = (!dry)
        .then(|| {
            parsed.request_id.as_ref().map(|req_id| {
                (
                    req_id.clone(),
                    super::record_guards::receipt_input(
                        &parsed.commit,
                        &parsed.results,
                        &parsed.per_result_revs,
                        &parsed.expected_revisions,
                    ),
                )
            })
        })
        .flatten();
    if let Some((ref req_id, ref input)) = receipt_in
        && let Some(reply) =
            super::record_guards::replayed(&*tx, &workspace, actor, req_id, input).await?
    {
        return Ok(reply);
    }
    let count = parsed.results.len();
    let (results, unbound, bound_map) =
        super::record_bind::bind(&*tx, &workspace, parsed.results).await?;
    super::record_guards::check_revisions(
        &*tx,
        &workspace,
        &bound_map,
        &parsed.per_result_revs,
        &parsed.expected_revisions,
    )
    .await?;
    let commit = parsed.commit;
    if dry {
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
    let inserted = tx.query_opt(
        "INSERT INTO joppa.test_reports(workspace,commit_sha,commit_time,commit_order,branch,default_branch,dirty,full_run,uploader,stamp_hash,junit,recorded) SELECT $1,$2,NULL,COALESCE(MAX(commit_order),0)+1,'record',true,false,false,$3,$4,'',true FROM joppa.test_reports WHERE workspace=$1 ON CONFLICT (workspace,commit_sha,stamp_hash) DO NOTHING RETURNING id",
        &[&workspace, &commit, &actor, &hash],
    ).await?;
    let (id, repeat) = match inserted {
        Some(row) => {
            let id: i64 = row.get(0);
            let sql = "INSERT INTO joppa.test_results(report_id,address,status,duration_ms,message,status_name,fields) SELECT $1,x.address,x.status,x.duration_ms,x.message,x.status_name,x.fields FROM jsonb_to_recordset($2::text::jsonb) x(address text,status text,duration_ms bigint,message text,status_name text,fields jsonb)";
            for part in results.chunks(super::stream::PART) {
                tx.execute(sql, &[&id, &serde_json::to_string(part)?])
                    .await?;
            }
            super::reports_dims::store(&*tx, id, &results).await?;
            (id, false)
        }
        None => {
            let id: i64 = tx.query_one("SELECT id FROM joppa.test_reports WHERE workspace=$1 AND commit_sha=$2 AND stamp_hash=$3", &[&workspace, &commit, &hash]).await?.get(0);
            tx.execute(
                "INSERT INTO joppa.test_report_receipts(report_id) VALUES($1)",
                &[&id],
            )
            .await?;
            (id, true)
        }
    };
    let event = Command::RecordReport(crate::commands::RecordReportOp {
        report: id,
        commit: commit.clone(),
        branch: "record".into(),
        tests: count as u64,
        repeat,
    });
    let (position, kept) =
        super::record_report::record_report(&*tx, &workspace, actor, event, defer).await?;
    let reply = json!({"record": id, "commit": commit, "tests": count, "replayed": repeat, "actor": actor, "position": position, "unbound": unbound});
    if let Some((ref req_id, ref input)) = receipt_in {
        super::record_guards::store_receipt(&*tx, &workspace, req_id, actor, input, &reply).await?;
    }
    tx.commit().await?;
    kept.into_iter().for_each(state_cache::Kept::keep);
    if defer {
        super::record_pending::pour(pool, &workspace);
    }
    Ok(reply)
}

#[cfg(test)]
#[path = "store_record_results_tests.rs"]
mod tests;
