//! Part of `store_write`: the write of one request.
use super::*;

/// The write of one request. `mcp` gives the lean MCP receipt (ac:nw58l82w): no `summary`,
/// no `system_ids` and no type question. The receipt row stores that reply, so a retry gives it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn write(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    request_id: &str,
    operations: &[BatchOperation],
    batch: bool,
    allow_workspace_create: bool,
    mcp: bool,
) -> Result<Value> {
    commands::identifier(workspace)?;
    commands::identifier(request_id)?;
    ensure!(
        !operations.is_empty() && operations.len() <= 100,
        "supply between 1 and 100 operations"
    );
    if !allow_workspace_create {
        admit(operations, batch)?;
    }
    let input = if crate::write_key::current().is_some() {
        json!({"batch":batch, "operations":operations, "write_key":true})
    } else {
        json!({"batch":batch, "operations":operations})
    };
    let name = workspace;
    let mut span = super::span::WriteSpan::start();
    // The writers of one workspace wait here, so they hold at most 1 connection.
    let _turn = super::writer::turn(name).await;
    let mut conn = pool.get().await?;
    let tx = conn.transaction().await?;
    let workspace = resolve_workspace(&*tx, workspace).await?;
    // Only the trusted CLI path may create a workspace; HTTP/MCP always runs access::check.
    let cli_create = allow_workspace_create && operations[0].command["op"] == "workspace";
    if !cli_create {
        access::check(&*tx, &workspace, actor, false).await?;
    }
    super::remote::lock(&*tx, &workspace).await?;
    span.waited();
    ensure!(actor != "joppa-access", "internal enrollment operation");
    super::writer::resolved(name, &workspace);
    if let Some(reply) = receipts::replayed(
        &*tx, &workspace, actor, request_id, operations, batch, &input,
    )
    .await?
    {
        crate::write_key::check_replayed(&*tx, &workspace, operations).await?;
        return Ok(reply);
    }
    let (mut state, base_position, state_key) = super::state_cache::take(&*tx, &workspace).await?;
    // A Read-only member only hides the workspace from the own list.
    if state
        .members
        .get(actor)
        .is_some_and(|r| r == commands::VIEWER)
        && !operations
            .iter()
            .all(|o| crate::write_key::hides_only(&o.command))
    {
        drop(super::state_cache::restore(&workspace, state_key, state));
        return Err(access::ReadOnly.into());
    }
    let mut previous = super::state_cache::restore(&workspace, state_key, state.clone());
    span.loaded_state();
    let mut events = Vec::new();
    let mut refs = BTreeMap::new();
    let mut results = vec![];
    let mut mcp_items = Vec::new();
    let batch_id = Uuid::new_v4();
    for (index, operation) in operations.iter().enumerate() {
        let apply = async {
            commands::reject_actor_field(&operation.command)?;
            if let Some(name) = &operation.reference {
                commands::identifier(name)?;
                ensure!(!refs.contains_key(name), "duplicate batch reference");
            }
            let mut value = resolve(&operation.command, &refs)?;
            let clean = crate::save_merge::take_clean(&mut value)?;
            let expect_children = crate::expect_children::take(&mut value)?;
            crate::save_merge::default_data(&mut value, clean);
            generate_free(&*tx, &workspace, &state, &mut value).await?;
            fields(&value)?;
            crate::write_key::precheck_raw(&value)?;
            super::remote::canonical_ids(&*tx, &mut value).await?;
            super::public_ids::canonical(&*tx, &workspace, &state, &mut value).await?;
            state_rows::hydrate_command(&*tx, &workspace, &mut state, &mut previous, &value).await?;
            state_rows::hydrate_revision(&*tx, &workspace, &mut state, &value).await?;
            receipts::verify_expect_children(&*tx, &workspace, &state, &value, expect_children).await?;
            crate::save_merge::owner_me(&state, actor, &mut value)?;
            crate::write_key::check_operation(&state, actor, &value, clean)?;
            // A requirement save after the criterion saves of this batch takes their forced revisions.
            crate::forced_revision::catch_up(&state, &mut value, base_position, &events);
            crate::save_merge::merge(&state, &mut value, clean)?;
            let mut command: Command = serde_json::from_value(value)?;
            crate::omitted_links::keep(&state, &mut command);
            super::archive_gate::check(&*tx, &workspace, &state, actor, &command).await?;
            if let Command::SetRemoteLinks { target, links, .. } = &command {
                let source = crate::objects::resolve_address(&state, target).to_owned();
                super::remote::check_links(&*tx, &workspace, actor, &source, links).await?;
            }
            if let Command::SaveObject(crate::commands::SaveObjectOp { id, kind, data, .. }) =
                &command
                && let Some(child) = data.get("workspace")
            {
                let child = child.as_str().context("workspace is a workspace ID")?;
                if crate::write_key::check_child_needed(&state, kind, id, child) {
                    super::remote::check_child(&*tx, &workspace, actor, child).await?;
                }
            }
            // Only server code enrolls an agent or a runner; HTTP and MCP writes refuse it.
            ensure!(
                allow_workspace_create || !matches!(command, Command::EnrollService { .. }),
                "internal operation"
            );
            ensure!(!matches!(command, Command::EnrollMember { .. } | Command::EnrollViewer { .. } | Command::RemoveWorkspaceReferences { .. } | Command::RecordReport(crate::commands::RecordReportOp { .. }) | Command::MigrateNotes {} | Command::MigrateTasks {} | Command::MigrateSchema {} | Command::MigrateDocuments {} | Command::MigrateTaskClaims {} | Command::MigratePersistentClaims {} | Command::MigrateConsumers {} | Command::MigrateConsumerDrops {} | Command::MigrateTestRules {} | Command::MigrateNoteParents {} | Command::MigrateBody {} | Command::MigratePurpose {} | Command::MigrateTestNodes {} | Command::MigrateGenericNodes {} | Command::MigrateDecisionRequired {}), "internal operation");
            ensure!(
                allow_workspace_create || !matches!(command, Command::Workspace { .. }),
                "workspace creation is available only through the server CLI"
            );
            let mut position = base_position + events.len() as u64;
            let alias = crate::actor_alias::current();
            // A save that changes nothing keeps the current revision and adds no journal event.
            if !crate::objects::unchanged_in_place(&mut state, actor, &command, position + 1)? {
                position += 1;
                if position == 1 {
                    tx.execute("INSERT INTO joppa.workspaces(id) VALUES($1)", &[&workspace]).await?;
                    super::start_replay_epochs(&*tx, &workspace, &mut state).await?;
                    reserve_name(&*tx, &workspace, &workspace).await?;
                }
                if let Command::UpdateWorkspace(crate::commands::UpdateWorkspaceOp { workspace_id: Some(name), .. }) = &command {
                    reserve_name(&*tx, name, &workspace).await?;
                }
                let event_request = if batch { format!("batch-{batch_id}-{index}") } else { request_id.to_owned() };
                let payload = serde_json::to_string(&command)?;
                let recorded_at:String=tx.query_one("WITH context AS MATERIALIZED (SELECT set_config('joppa.reference_prefix',$6,true)) INSERT INTO joppa.events(workspace,position,actor,request_id,command,alias) SELECT $1,$2,$3,$4,$5::text::jsonb,$7 FROM context RETURNING recorded_at::text", &[&workspace,&(position as i64),&actor,&event_request,&payload,&state.reference_prefix.as_deref().unwrap_or(&workspace),&alias]).await?.get(0);
                state.alias = alias.clone();
                commands::apply_checked(&mut state, actor, &command, position, &recorded_at)?;
                crate::objects::validate_step(&state, &previous, &command)?;
                events.push(Event{position,actor:actor.to_owned(),recorded_at,command:command.clone()});
            }
            let mut resolved=serde_json::to_value(&command)?;
            let saved_address = match &command {
                Command::SaveObject(crate::commands::SaveObjectOp { id, kind, .. }) => Some(format!("{kind}:{id}")),
                _ => None,
            };
            let saved=if let Some(address)=saved_address {
                let current=state.objects[&address].current();let revision=current.revision;
                resolved["address"]=json!(address);resolved["saved_revision"]=json!(revision);
                let mut saved = json!({"address":address,"revision":revision});
                if let Some(p)=current.parent.as_deref().and_then(|p| state.objects.get(crate::objects::resolve_address(&state,p))) { saved["parent_revision"]=json!(p.current().revision); }
                receipts::attach_reset(&mut state, &mut saved);
                if !mcp && let Command::SaveObject(crate::commands::SaveObjectOp { kind, .. }) = &command
                    && let Some(q) = crate::objects::schema(&state).types[kind].question.as_ref() { saved["question"] = json!(q); }
                if let Some(hint) = crate::ac_tests::draft_hint(&state, &address) { saved["tests_draft"] = json!(true); saved["hint"] = json!(hint); }
                Some(saved)
            }else{None};
            if let Some(name) = &operation.reference { refs.insert(name.clone(), resolved); }
            let mut result = json!({"position":position,"command":command,"object":saved});
            if mcp {
                receipts::stamp_v2(&state, &command, &mut result);
                collect_mcp_item(&state, &command, &mut mcp_items);
            } else {
                result["system_ids"] = item_ids(&*tx, &workspace, &state, &command).await?;
            }
            Ok::<_, anyhow::Error>(result)
        }.await;
        let apply = if batch {
            apply.with_context(|| format!("operation {}", index + 1))
        } else {
            apply
        }?;
        results.push(apply);
    }
    crate::objects::validate_changed(&state, &previous)?;
    register_batch(&*tx, &workspace, &state, &mcp_items).await?;
    ensure_notes(&*tx, &workspace, &mut state, &mut events, base_position).await?;
    span.applied();
    let selected = state_rows::affected(&state, Some(&previous))?;
    // The search rows of the reached objects follow later (search_pending.rs).
    let position = (base_position, base_position + events.len() as u64);
    // A redaction masks text that the search rows of other objects quote too: every document
    // row rebuilds, and the revision rows of the reached objects renew.
    if events
        .iter()
        .any(|e| matches!(e.command, Command::RedactObject { .. }))
    {
        tx.execute("SELECT set_config('joppa.redacting','1',true)", &[])
            .await?;
        super::search_pending::add(&*tx, &workspace, None, position).await?;
    }
    super::search_pending::add(&*tx, &workspace, selected.as_ref(), position).await?;
    span.affected();
    let at = (events.as_slice(), base_position + events.len() as u64);
    let reached = selected.clone();
    super::board::project_selected(&*tx, &workspace, &state, at, Some(&previous), reached).await?;
    span.projected();
    let mut result = if batch {
        json!({"results":results})
    } else {
        results.remove(0)
    };
    result["replayed"] = json!(false);
    if !mcp {
        result["summary"] = state_rows::changed_summaries(&state, selected.as_ref());
    }
    tx.execute("INSERT INTO joppa.command_receipts(workspace,request_id,actor,input,result) VALUES($1,$2,$3,$4::text::jsonb,$5::text::jsonb)", &[&workspace,&request_id,&actor,&input.to_string(),&result.to_string()]).await?;
    if base_position == 0 {
        tx.execute("UPDATE joppa.board_cache SET first_view=jsonb_set(first_view,'{legacy_receipts_version}',to_jsonb($2::text)) WHERE workspace=$1", &[&workspace,&LEGACY_RECEIPTS_VERSION]).await?;
    }
    sync_member_grants(&*tx, &workspace, &events).await?;
    // A deleted workspace leaves the database with every row of it, this request included.
    let purged = events
        .iter()
        .any(|e| matches!(e.command, Command::DeleteWorkspace { .. }));
    if purged {
        // The workspaces that named it lose those references first, each with its own event.
        result["removed_references"] =
            json!(super::references::remove(&*tx, &workspace, &state.title).await?);
        tx.execute("SELECT joppa.purge_workspace($1)", &[&workspace])
            .await?;
    }
    // A deleted workspace keeps no state in memory.
    let kept = if purged {
        None
    } else {
        super::state_cache::settle(&*tx, &workspace, state).await?
    };
    tx.commit().await?;
    span.committed();
    let (full, event_count) = (selected.is_none() || purged, events.len());
    previous.discard();
    drop((events, refs, input));
    if let Some(kept) = kept {
        kept.keep();
    }
    if purged {
        super::remove_folder(&workspace).await;
    }
    if full {
        super::stream::trim_heap();
    }
    super::search_indexer::wake();
    span.finish(&workspace, operations.len(), event_count);
    Ok(result)
}
