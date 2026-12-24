//! The journal event of a record of test results. A record appends a record_report event,
//! so the journal order holds every recorded change and History lists the record.
use super::*;

/// Append the record_report event of one accepted record. The caller holds the
/// transaction, and a failed append rolls back the record. The caller keeps the returned state
/// after its commit. With `defer`, the statuses of the record come after the commit
/// (record_pending.rs), and the caller starts their projection.
pub(super) async fn record_report(
    tx: &impl GenericClient,
    workspace: &str,
    actor: &str,
    command: Command,
    defer: bool,
) -> Result<(u64, Option<state_cache::Kept>)> {
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,91827102))",
        &[&workspace],
    )
    .await?;
    let (mut state, base_position, state_key) = state_cache::take(tx, workspace).await?;
    state.alias = crate::actor_alias::current();
    let previous = state_cache::restore(workspace, state_key, state.clone());
    let position = base_position + 1;
    let recorded_at: String = tx
        .query_one(
            "INSERT INTO joppa.events(workspace,position,request_id,actor,command,alias) VALUES($1,$2,$3,$4,$5::text::jsonb,$6) RETURNING recorded_at::text",
            &[
                &workspace,
                &(position as i64),
                &format!("report-{}", uuid::Uuid::new_v4()),
                &actor,
                &serde_json::to_string(&command)?,
                &state.alias,
            ],
        )
        .await?
        .get(0);
    commands::apply(&mut state, actor, &command, position, &recorded_at)?;
    let events = [Event {
        position,
        actor: actor.into(),
        recorded_at,
        command,
    }];
    let selected = state_rows::affected(&state, Some(&previous))?;
    match &events[0].command {
        // A record changes no state: its statuses come after the reply (record_pending.rs), and
        // its search position waits in search_pending, so the transaction writes no search row.
        Command::RecordReport(op) if defer && selected.as_ref().is_some_and(|s| s.is_empty()) => {
            let at = (base_position, position);
            super::search_pending::add(tx, workspace, selected.as_ref(), at).await?;
            super::state_rows::project(tx, workspace, &state, Some(&previous)).await?;
            super::record_pending::hold(
                tx,
                workspace,
                op.report,
                op.tests as usize,
                (base_position, position),
            )
            .await?;
        }
        _ => {
            search::project(tx, workspace, &state, position, selected.as_ref()).await?;
            let at = (events.as_slice(), position);
            board::project_selected(tx, workspace, &state, at, Some(&previous), selected).await?;
        }
    }
    let kept = state_cache::settle(tx, workspace, state).await?;
    previous.discard();
    Ok((position, kept))
}
