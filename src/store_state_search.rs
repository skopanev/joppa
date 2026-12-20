//! Narrow workspace state loader for incremental search projection on a state-cache miss.
//! Reads only meta, aliases, target objects, their ancestors, overrides, matching requirements,
//! and notes instead of scanning all `state_entries` rows.
use super::*;
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

/// Load the minimal workspace subset needed by `search::project` for `addresses`.
/// Target objects and ancestors load in full so `unloaded_objects` stays empty.
pub(crate) async fn load_for_search(
    client: &impl GenericClient,
    workspace: &str,
    addresses: &BTreeSet<String>,
) -> Result<Workspace> {
    let mut value = serde_json::to_value(Workspace::default())?;
    let meta_sql = "SELECT section,key,value::text FROM joppa.state_entries WHERE workspace=$1 AND section IN ('meta','object_aliases')";
    for row in client.query(meta_sql, &[&workspace]).await? {
        let section: &str = row.get(0);
        let key: String = row.get(1);
        let entry: Value = serde_json::from_str(row.get(2))?;
        super::current::fold(&mut value, section, key, entry);
    }
    let mut state: Workspace = serde_json::from_value(value)?;
    ensure!(
        !state.admin.is_empty(),
        "current projection is missing; run backfill-board"
    );

    let mut seen: HashSet<String> = HashSet::with_capacity(addresses.len() * 2);
    let mut frontier: Vec<String> = Vec::with_capacity(addresses.len());
    for addr in addresses {
        if seen.insert(addr.clone()) {
            frontier.push(addr.clone());
        }
        let resolved = crate::objects::resolve_address(&state, addr);
        if resolved != addr && seen.insert(resolved.to_owned()) {
            frontier.push(resolved.to_owned());
        }
    }
    let obj_sql = "SELECT key,value::text FROM joppa.state_entries WHERE workspace=$1 AND section='objects' AND key=ANY($2)";
    while !frontier.is_empty() {
        let batch = std::mem::take(&mut frontier);
        let params: [&(dyn tokio_postgres::types::ToSql + Sync); 2] = [&workspace, &batch];
        let rows = client.query_raw(obj_sql, params).await?;
        futures_util::pin_mut!(rows);
        while let Some(row) = futures_util::TryStreamExt::try_next(&mut rows).await? {
            let key: String = row.get(0);
            let obj: Arc<crate::objects::Object> = serde_json::from_str(row.get(1))?;
            if let Some(parent) = obj.current().parent.as_deref() {
                if seen.insert(parent.to_owned()) {
                    frontier.push(parent.to_owned());
                }
                let resolved = crate::objects::resolve_address(&state, parent);
                if resolved != parent && seen.insert(resolved.to_owned()) {
                    frontier.push(resolved.to_owned());
                }
            }
            state.objects.insert(key, obj);
        }
    }

    let loaded_keys: Vec<String> = state.objects.keys().cloned().collect();
    if !loaded_keys.is_empty() {
        let ov_sql = "SELECT key FROM joppa.state_entries WHERE workspace=$1 AND section='document_overrides' AND key=ANY($2)";
        let rows = client.query(ov_sql, &[&workspace, &loaded_keys]).await?;
        if !rows.is_empty() {
            let overrides = Arc::make_mut(&mut state.document_overrides);
            for row in rows {
                overrides.insert(row.get(0));
            }
        }
    }

    let configured = crate::objects::schema(&state);
    let mut req_keys = BTreeSet::new();
    for (key, obj) in &state.objects {
        let is_req = configured
            .types
            .get(&obj.kind)
            .is_some_and(|t| t.role == "requirement");
        if is_req && !state.document_overrides.contains(key) {
            req_keys.insert(key.clone());
            if obj.kind == "requirement" {
                req_keys.insert(obj.id.clone());
            }
        }
    }
    if !req_keys.is_empty() {
        let keys: Vec<String> = req_keys.into_iter().collect();
        let req_sql = "SELECT key,value::text FROM joppa.state_entries WHERE workspace=$1 AND section='requirements' AND key=ANY($2)";
        let params: [&(dyn tokio_postgres::types::ToSql + Sync); 2] = [&workspace, &keys];
        let rows = client.query_raw(req_sql, params).await?;
        futures_util::pin_mut!(rows);
        while let Some(row) = futures_util::TryStreamExt::try_next(&mut rows).await? {
            let key: String = row.get(0);
            state
                .requirements
                .insert(key, serde_json::from_str(row.get(1))?);
        }
    }

    let mut note_keys = BTreeSet::new();
    for key in addresses {
        if state.objects.get(key).is_some_and(|o| o.current().present) {
            note_keys.insert(crate::objects::annotation_address(&state, key));
        }
    }
    if !note_keys.is_empty() {
        let keys: Vec<String> = note_keys.into_iter().collect();
        let note_sql = "SELECT key,value::text FROM joppa.state_entries WHERE workspace=$1 AND section='notes' AND key=ANY($2)";
        let params: [&(dyn tokio_postgres::types::ToSql + Sync); 2] = [&workspace, &keys];
        let rows = client.query_raw(note_sql, params).await?;
        futures_util::pin_mut!(rows);
        while let Some(row) = futures_util::TryStreamExt::try_next(&mut rows).await? {
            let key: String = row.get(0);
            state.notes.insert(key, serde_json::from_str(row.get(1))?);
        }
    }

    Ok(state)
}
