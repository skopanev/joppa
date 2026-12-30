//! Idempotency receipts and revision guards for `store_record_results`.
use super::*;
use crate::ac_tests::TestResult;
use std::collections::{BTreeMap, BTreeSet};

/// Canonical input stored in `joppa.command_receipts` for `record_results` retries.
pub(super) fn receipt_input(
    commit: &str,
    results: &[TestResult],
    per_result: &[(String, u32)],
    expected_revisions: &BTreeMap<String, u32>,
) -> Value {
    let mut obj = json!({
        "op": "record_results",
        "commit": commit,
        "results": results,
        "write_key": crate::write_key::current().is_some(),
    });
    if !per_result.is_empty() {
        obj["expected_revision"] = json!(per_result);
    }
    if !expected_revisions.is_empty() {
        obj["expected_revisions"] = json!(expected_revisions);
    }
    obj
}

/// Return the stored reply when `request_id` already ran with identical actor and input.
/// Never inserts into `test_report_receipts`, so network retries do not move `receipt_us`.
pub(super) async fn replayed(
    tx: &impl GenericClient,
    workspace: &str,
    actor: &str,
    request_id: &str,
    input: &Value,
) -> Result<Option<Value>> {
    let Some(row) = tx
        .query_opt(
            "SELECT actor,input::text,result::text FROM joppa.command_receipts WHERE workspace=$1 AND request_id=$2",
            &[&workspace, &request_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let stored: Value = serde_json::from_str(row.get::<_, &str>(1))?;
    ensure!(
        row.get::<_, String>(0) == actor && &stored == input,
        "request_id reused with different content/actor"
    );
    let mut reply: Value = serde_json::from_str(row.get::<_, &str>(2))?;
    reply["replayed"] = json!(true);
    Ok(Some(reply))
}

/// Persist one `record_results` receipt inside the active transaction.
pub(super) async fn store_receipt(
    tx: &impl GenericClient,
    workspace: &str,
    request_id: &str,
    actor: &str,
    input: &Value,
    reply: &Value,
) -> Result<()> {
    tx.execute(
        "INSERT INTO joppa.command_receipts(workspace,request_id,actor,input,result) VALUES($1,$2,$3,$4::text::jsonb,$5::text::jsonb)",
        &[&workspace, &request_id, &actor, &input.to_string(), &reply.to_string()],
    )
    .await?;
    Ok(())
}

/// Verify per-result `expected_revision` and top-level `expected_revisions` against present rows.
pub(super) async fn check_revisions(
    tx: &impl GenericClient,
    workspace: &str,
    bound: &BTreeMap<String, Vec<String>>,
    per_result: &[(String, u32)],
    expected_revisions: &BTreeMap<String, u32>,
) -> Result<()> {
    if per_result.is_empty() && expected_revisions.is_empty() {
        return Ok(());
    }
    let mut wanted: BTreeMap<String, u32> = BTreeMap::new();
    for (raw, rev) in per_result {
        let Some(nodes) = bound.get(raw) else {
            anyhow::bail!("expected_revision on {raw}: test is unbound");
        };
        ensure!(
            nodes.len() == 1,
            "expected_revision on {raw}: matched {} test nodes; pass a test address",
            nodes.len()
        );
        insert_checked(&mut wanted, nodes[0].clone(), *rev)?;
    }
    if !expected_revisions.is_empty() {
        let resolved = resolve_keys(tx, workspace, expected_revisions.keys()).await?;
        for (raw, rev) in expected_revisions {
            let addr = resolved.get(raw).cloned().unwrap_or_else(|| raw.clone());
            insert_checked(&mut wanted, addr, *rev)?;
        }
    }
    let addresses: Vec<String> = wanted.keys().cloned().collect();
    let mut live: BTreeMap<String, (u32, bool)> = BTreeMap::new();
    for row in tx
        .query(
            "SELECT address,revision,present FROM joppa.objects WHERE workspace=$1 AND address=ANY($2)",
            &[&workspace, &addresses],
        )
        .await?
    {
        live.insert(row.get(0), (row.get::<_, i32>(1) as u32, row.get(2)));
    }
    for (addr, expected) in wanted {
        let Some((current, present)) = live.get(&addr).copied() else {
            anyhow::bail!("expected object {addr} is absent");
        };
        ensure!(present, "expected object {addr} is absent");
        ensure!(
            current == expected,
            "stale object revision on {addr}: expected {expected}, current is {current}"
        );
    }
    Ok(())
}

fn insert_checked(map: &mut BTreeMap<String, u32>, addr: String, rev: u32) -> Result<()> {
    if let Some(prev) = map.insert(addr.clone(), rev) {
        ensure!(
            prev == rev,
            "conflicting expected revisions for {addr}: {prev} and {rev}"
        );
    }
    Ok(())
}

/// Resolve public item IDs and historical aliases for any address set in one round-trip each.
pub(super) async fn resolve_keys<'a>(
    tx: &impl GenericClient,
    workspace: &str,
    keys: impl IntoIterator<Item = &'a String>,
) -> Result<BTreeMap<String, String>> {
    let raw: Vec<String> = keys
        .into_iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut out: BTreeMap<String, String> = raw.iter().map(|k| (k.clone(), k.clone())).collect();
    let ids: Vec<&String> = raw
        .iter()
        .filter(|k| super::public_ids::public_item_id(k))
        .collect();
    if !ids.is_empty() {
        for row in tx
            .query(
                "SELECT k.id,i.kind||':'||i.local_id FROM unnest($2::text[]) k(id) JOIN joppa.item_ids i ON i.workspace=$1 AND i.id=joppa.short_item_id(k.id)",
                &[&workspace, &ids],
            )
            .await?
        {
            out.insert(row.get(0), row.get(1));
        }
    }
    let addrs: Vec<String> = out.values().cloned().collect();
    if !addrs.is_empty() {
        let mut aliases: BTreeMap<String, String> = BTreeMap::new();
        for row in tx
            .query(
                "SELECT address,target FROM joppa.object_aliases WHERE workspace=$1 AND address=ANY($2)",
                &[&workspace, &addrs],
            )
            .await?
        {
            aliases.insert(row.get(0), row.get(1));
        }
        if !aliases.is_empty() {
            for val in out.values_mut() {
                if let Some(target) = aliases.get(val.as_str()) {
                    *val = target.clone();
                }
            }
        }
    }
    Ok(out)
}
