//! Part of `objects_projection`: the writes of one projection column.
use super::*;

/// Store one value per object in `column`, and clear it on every other object of the
/// workspace. Only rows whose value changes are written. The rows go in parts of PART, and one
/// statement clears the objects outside the rows, so a part never clears another part.
pub(in crate::store) async fn store_column(
    client: &impl GenericClient,
    workspace: &str,
    column: &str,
    rows: &[Value],
) -> Result<()> {
    store_rows(client, workspace, column, rows).await?;
    let listed: Vec<&str> = rows.iter().filter_map(|r| r["address"].as_str()).collect();
    let sql = format!(
        "UPDATE joppa.objects SET {column}=NULL WHERE workspace=$1 AND {column} IS NOT NULL AND NOT (address=ANY($2))"
    );
    client.execute(&sql, &[&workspace, &listed]).await?;
    Ok(())
}

/// Store one value for each listed object in `column`. Every other row keeps its value.
pub(in crate::store) async fn store_rows(
    client: &impl GenericClient,
    workspace: &str,
    column: &str,
    rows: &[Value],
) -> Result<()> {
    let sql = format!(
        "UPDATE joppa.objects o SET {column}=x.value FROM jsonb_to_recordset($2::text::jsonb) x(address text,value jsonb) WHERE o.workspace=$1 AND o.address=x.address AND o.{column} IS DISTINCT FROM x.value"
    );
    for part in rows.chunks(crate::store::stream::PART) {
        client
            .execute(&sql, &[&workspace, &json!(part).to_string()])
            .await?;
    }
    Ok(())
}

/// Update `tests_revision` and `tests_saved_by` in stored `test_status` for quietly saved nodes
/// skipped by `status_dirty`, without reading `test_results`.
pub(in crate::store) async fn stamp_revisions(
    client: &impl GenericClient,
    workspace: &str,
    (state, previous): (&Workspace, &Workspace),
    dirty: &std::collections::BTreeSet<String>,
    tested: &std::collections::BTreeSet<String>,
) -> Result<()> {
    if !state.test_nodes_migrated && !state.test_rules_migrated {
        return Ok(());
    }
    let rows: Vec<Value> = dirty
        .iter()
        .filter(|a| !tested.contains(*a))
        .filter_map(|a| {
            let new = state.objects.get(a)?;
            let old = previous.objects.get(a);
            if old.is_some_and(|o| std::sync::Arc::ptr_eq(new, o)) {
                return None;
            }
            let r = new.current();
            Some(json!({"address":a,"rev":r.revision,"actor":r.actor}))
        })
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    let sql = "UPDATE joppa.objects o SET test_status=o.test_status||jsonb_build_object('tests_revision',x.rev,'tests_saved_by',x.actor) FROM jsonb_to_recordset($2::text::jsonb) x(address text,rev int,actor text) WHERE o.workspace=$1 AND o.address=x.address AND o.test_status IS NOT NULL AND o.test_status->>'tests_revision' IS NOT NULL";
    for part in rows.chunks(crate::store::stream::PART) {
        client
            .execute(sql, &[&workspace, &json!(part).to_string()])
            .await?;
    }
    Ok(())
}
