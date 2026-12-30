//! The parts of a write before its operations: a retry of a stored request, the persistent
//! claim migration and the operations that lock the workspaces of remote links.
use super::*;

/// Attach any fields auto-reset by `types.<kind>.reset_rules` onto a saved-object reply.
pub(super) fn attach_reset(state: &mut Workspace, saved: &mut Value) {
    let reset = std::mem::take(&mut state.last_reset);
    if !reset.is_empty() {
        saved["reset"] = json!(reset);
    }
}

/// Record canonical v2 address and revision metadata on an MCP write result.
pub(super) fn stamp_v2(state: &Workspace, command: &Command, result: &mut Value) {
    match command {
        Command::ArchiveObject { target, .. } | Command::RestoreObject { target, .. } => {
            let a = crate::objects::resolve_address(state, target).to_owned();
            result["v2_object"] =
                json!({"address": a, "revision": state.objects[&a].current().revision});
        }
        Command::Note { target, .. }
        | Command::WithdrawNote { target, .. }
        | Command::Detach { target, .. }
        | Command::SetRemoteLinks { target, .. } => {
            result["v2_address"] = json!(crate::objects::resolve_address(state, target));
        }
        _ => {}
    }
}

/// Verify optional live-only `expect_children` on `save_object` under the workspace write lock.
pub(super) async fn verify_expect_children(
    tx: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    value: &Value,
    expected: Option<crate::expect_children::ExpectedChildren>,
) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let has_public_id = expected
        .values()
        .flat_map(|m| m.keys())
        .any(|k| super::public_ids::public_item_id(k));
    if !has_public_id {
        return crate::expect_children::check(state, value, &expected);
    }
    let keys: Vec<&String> = expected.values().flat_map(|m| m.keys()).collect();
    let resolved = super::record_guards::resolve_keys(tx, workspace, keys).await?;
    let mut mapped = crate::expect_children::ExpectedChildren::new();
    for (kind, entries) in expected {
        let mut inner = std::collections::BTreeMap::new();
        for (raw, rev) in entries {
            let addr = resolved.get(&raw).cloned().unwrap_or(raw);
            if let Some(prev) = inner.insert(addr.clone(), rev) {
                ensure!(
                    prev == rev,
                    "conflicting revisions for {addr} in expect_children.{kind}"
                );
            }
        }
        mapped.insert(kind, inner);
    }
    crate::expect_children::check(state, value, &mapped)
}

/// The stored reply of an earlier identical request, or None for a new request.
#[allow(clippy::too_many_arguments)]
pub(super) async fn replayed(
    tx: &impl GenericClient,
    workspace: &str,
    actor: &str,
    request_id: &str,
    operations: &[BatchOperation],
    batch: bool,
    input: &Value,
) -> Result<Option<Value>> {
    if let Some(row) = tx.query_opt("SELECT actor,input::text,result::text FROM joppa.command_receipts WHERE workspace=$1 AND request_id=$2", &[&workspace,&request_id]).await? {
    let stored: Value = serde_json::from_str(row.get::<_, &str>(1))?;
    if let Some(raw) = stored.get("legacy_command") {
        ensure!(!batch, "request_id already used by an operation");
        let command: Command = serde_json::from_value(operations[0].command.clone())?;
        let previous: Command = serde_json::from_value(raw.clone())?;
        ensure!(row.get::<_, String>(0) == actor && serde_json::to_value(&previous)? == serde_json::to_value(&command)?, "request_id reused with different content/actor");
        let mut result: Value = serde_json::from_str(row.get::<_, &str>(2))?;
        result["command"] = json!(command);
        result["replayed"] = json!(true);
        return Ok(Some(result));
    }
    ensure!(row.get::<_, String>(0) == actor && &stored == input, "request_id reused with different content/actor");
    let mut result: Value = serde_json::from_str(row.get::<_, &str>(2))?;
    result["replayed"] = json!(true);
    return Ok(Some(result));
}
    // Old single-operation requests retain their idempotency contract after upgrade.
    if !legacy_receipts_ready(tx, workspace).await?
    && let Some(row) = tx.query_opt("SELECT actor,command::text,position FROM joppa.events WHERE workspace=$1 AND request_id=$2", &[&workspace,&request_id]).await? {
    ensure!(!batch, "request_id already used by an operation");
    let command: Command = serde_json::from_value(operations[0].command.clone())?;
    let previous: Command = serde_json::from_str(row.get::<_, &str>(1))?;
    ensure!(row.get::<_, String>(0) == actor && serde_json::to_value(&previous)? == serde_json::to_value(&command)?, "request_id reused with different content/actor");
    return Ok(Some(json!({"position":row.get::<_, i64>(2), "command":command, "replayed":true})));
}
    Ok(None)
}
