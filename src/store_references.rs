//! The workspaces that name a workspace, and the removal of those references when the
//! a member deletes it. See `crate::workspace_references` for the state change.
use super::*;
use crate::workspace_references::{ACTOR, sources};

/// The live workspaces whose remote links or child workspace bindings name `workspace`.
async fn referencing(client: &impl GenericClient, workspace: &str) -> Result<Vec<String>> {
    Ok(client
        .query(
            // Each containment test reads a GIN index; the exact test after it keeps the result.
            "SELECT e.workspace FROM joppa.state_entries e CROSS JOIN LATERAL jsonb_array_elements(e.value->'links') l WHERE e.section='remote_links' AND e.value @> jsonb_build_object('links',jsonb_build_array(jsonb_build_object('workspace',$1::text))) AND l->>'workspace'=$1 AND e.workspace<>$1
             UNION SELECT o.workspace FROM joppa.objects o WHERE o.present AND (o.document->'data') @> jsonb_build_object('workspace',$1::text) AND o.document->'data'->>'workspace'=$1 AND o.workspace<>$1
             ORDER BY 1",
            &[&workspace],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// Each workspace that names `workspace`, with its title and the objects that name it.
pub(super) async fn list(client: &impl GenericClient, workspace: &str) -> Result<Vec<Value>> {
    let mut out = vec![];
    for id in referencing(client, workspace).await? {
        let (state, _) = state_rows::current(client, &id).await?;
        if state.admin.is_empty() || state.deleted_at.is_some() {
            continue;
        }
        let objects = sources(&state, workspace);
        if !objects.is_empty() {
            out.push(json!({"id": id, "title": state.title, "objects": objects}));
        }
    }
    Ok(out)
}

/// A human member reads the workspaces that will lose their references to this workspace.
pub async fn workspace_references(pool: &Pool, workspace: &str, actor: &str) -> Result<Value> {
    let conn = pool.get().await?;
    let workspace = resolve_workspace(&**conn, workspace).await?;
    access::check(&**conn, &workspace, actor, false).await?;
    // The role is in the members row: the check loads no current state of the workspace.
    let sql = "SELECT value #>> '{}' FROM joppa.state_entries WHERE workspace=$1 AND section='members' AND key=$2";
    let role: Option<String> = conn
        .query_opt(sql, &[&workspace, &actor])
        .await?
        .and_then(|r| r.get(0));
    ensure!(
        role.as_deref() == Some("human"),
        commands::HUMAN_MEMBER_REQUIRED
    );
    Ok(json!({"id": workspace, "workspaces": list(&**conn, &workspace).await?}))
}

/// Append one internal event to each workspace that names `workspace`, under its lock. The
/// event removes the references. Return the workspaces and the objects that changed.
pub(super) async fn remove(
    client: &impl GenericClient,
    workspace: &str,
    title: &str,
) -> Result<Vec<Value>> {
    let changed = list(client, workspace).await?;
    let reason = format!("A member deleted the workspace {title}. Its links are removed.");
    for item in &changed {
        let id = item["id"].as_str().context("workspace ID")?;
        client
            .execute(
                "SELECT pg_advisory_xact_lock(hashtextextended($1,91827102))",
                &[&id],
            )
            .await?;
        let (mut state, base) = state_rows::current(client, id).await?;
        let mut to_hydrate = vec![];
        for addr in sources(&state, workspace) {
            let resolved = crate::objects::resolve_address(&state, &addr).to_owned();
            if let Some(p) = state
                .objects
                .get(&resolved)
                .and_then(|o| o.current().parent.as_deref())
            {
                to_hydrate.push(crate::objects::resolve_address(&state, p).to_owned());
            }
            to_hydrate.push(resolved);
        }
        state_rows::hydrate_objects(client, id, &mut state, &to_hydrate).await?;
        let previous = state.clone();
        let command = Command::RemoveWorkspaceReferences {
            workspace: workspace.to_owned(),
            reason: reason.clone(),
        };
        let position = base + 1;
        let prefix = state
            .reference_prefix
            .clone()
            .unwrap_or_else(|| id.to_owned());
        let at: String = client.query_one("WITH context AS MATERIALIZED (SELECT set_config('joppa.reference_prefix',$6,true)) INSERT INTO joppa.events(workspace,position,actor,request_id,command) SELECT $1,$2,$3,$4,$5::text::jsonb FROM context RETURNING recorded_at::text", &[&id,&(position as i64),&ACTOR,&uuid::Uuid::new_v4().to_string(),&serde_json::to_string(&command)?,&prefix]).await?.get(0);
        commands::apply(&mut state, ACTOR, &command, position, &at)?;
        let events = [Event {
            position,
            actor: ACTOR.into(),
            recorded_at: at,
            command,
        }];
        let selected = state_rows::affected(&state, Some(&previous))?;
        search::project(client, id, &state, position, selected.as_ref()).await?;
        let at = (events.as_slice(), position);
        board::project_selected(client, id, &state, at, Some(&previous), selected).await?;
    }
    Ok(changed)
}

/// Remove the references to workspaces that no longer exist, for deletions before the
/// purge. A reference to an unknown name stays: it may be an alias.
pub(super) async fn remove_dangling(client: &impl GenericClient) -> Result<()> {
    let gone: Vec<String> = client
        .query(
            "SELECT DISTINCT l->>'workspace' FROM joppa.state_entries e CROSS JOIN LATERAL jsonb_array_elements(e.value->'links') l WHERE e.section='remote_links'
             UNION SELECT DISTINCT o.document->'data'->>'workspace' FROM joppa.objects o WHERE o.present AND o.document->'data'->>'workspace' IS NOT NULL",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect();
    for workspace in gone {
        let known = client
            .query_opt(
                "SELECT 1 FROM joppa.workspaces WHERE id=$1 UNION SELECT 1 FROM joppa.workspace_aliases WHERE name=$1",
                &[&workspace],
            )
            .await?
            .is_some();
        if !known {
            remove(client, &workspace, &workspace).await?;
        }
    }
    Ok(())
}
