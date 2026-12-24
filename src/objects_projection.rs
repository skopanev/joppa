//! The status projection. Every write stores the test status of every object and the row
//! decoration of every tree node in joppa.objects, in its own transaction. A read uses the
//! stored rows and computes nothing. A stored row from an older code version stays readable
//! until the background catch-up (store_backfill.rs) rebuilds it.
use super::*;
use std::collections::BTreeMap;
#[path = "objects_projection_store.rs"]
mod store_columns;
pub(super) use store_columns::{stamp_revisions, store_column, store_map, store_rows};

/// The code version of the stored statuses and decorations. A change of the status rules or
/// of the decoration helpers must raise it.
pub(in crate::store) const STATUS_PROJECTION_VERSION: i32 = 14;

/// The row fields that the decoration helpers set, at the top level and inside process.
const FIELDS: [&str; 1] = ["child_counts"];
const PROCESS_FIELDS: &[&str] = &["verification"];
const SIGNAL_FIELDS: &[&str] = &["tone", "label"];

/// Rebuild the projection of a workspace. The caller has written the objects and the board
/// rows of `position` in the same transaction, under the workspace lock.
pub(in crate::store) async fn rebuild(
    client: &impl GenericClient,
    workspace: &str,
    state: &Workspace,
    position: u64,
) -> Result<()> {
    crate::probe::count(&crate::probe::REBUILD);
    let types = crate::objects::schema(state).types;
    let addresses: Vec<String> = state.objects.keys().cloned().collect();
    // One read of joppa.test_results gives the statuses and, with the fields of the
    // dimensions, the tones of each combination.
    let dimensions = crate::filter_dimensions::dimensions(state);
    let keys: Vec<String> = dimensions.iter().map(|d| d.field.clone()).collect();
    let (statuses, loaded) =
        super::reports::state_statuses_with(client, workspace, state, &addresses, &keys).await?;
    // Without dimensions the results leave memory at once.
    let loaded = (!dimensions.is_empty()).then_some(loaded);
    let rows: Vec<Value> = statuses
        .iter()
        .map(|(address, status)| json!({"address":address,"value":status}))
        .collect();
    store_column(client, workspace, "test_status", &rows).await?;
    stamp(client, workspace, position).await?;
    // A new object has no rollup yet. This placeholder lives only inside this transaction:
    // the last step stores every rollup.
    client
        .execute(
            "UPDATE joppa.objects SET rollup='{}'::jsonb WHERE workspace=$1 AND rollup IS NULL",
            &[&workspace],
        )
        .await?;
    // The helpers below read the statuses that were just stored. Each base row has the
    // fields that the helpers read, with the same values as a list row.
    // The rows of every object leave memory before the computed values, and the heap gives
    // them back to the system.
    {
        let mut items: Vec<Value> = vec![];
        let sql = "SELECT address,kind,signal::text,process::text,parent,present FROM joppa.objects WHERE workspace=$1";
        crate::store::stream::each(client, sql, &[&workspace], |r| {
            items.push(base_row(&r));
            Ok(())
        })
        .await?;
        let base = items.clone();
        let counted = add_status_tones(client, workspace, &mut items, &types).await?;
        add_child_counts(&mut items, &counted, &types);
        let patches: Vec<Value> = base.iter().zip(&items).map(|(b, a)| patch(b, a)).collect();
        store_column(client, workspace, "rollup", &patches).await?;
    }
    crate::store::stream::trim_heap();
    super::computed::rebuild(client, workspace, state).await?;
    super::dimensions::project_with(client, workspace, state, loaded).await
}

/// The stored rollup of one row: each decoration field that differs from the base row. An
/// empty patch is stored as {}, so a NULL rollup always means a row that is not projected.
pub(super) fn patch(before: &Value, after: &Value) -> Value {
    let mut patch = serde_json::Map::new();
    for field in FIELDS {
        if before.get(field) != after.get(field) {
            patch.insert(field.into(), after[field].clone());
        }
    }
    for (part, fields) in [("process", PROCESS_FIELDS), ("signal", SIGNAL_FIELDS)] {
        let mut inner = serde_json::Map::new();
        for field in fields {
            if before[part].get(field) != after[part].get(field) {
                inner.insert((*field).into(), after[part][field].clone());
            }
        }
        if !inner.is_empty() {
            patch.insert(part.into(), Value::Object(inner));
        }
    }
    json!({"address":after["address"],"value":patch})
}

/// Mark the status projection current at `position` with this code version.
pub(super) async fn stamp(
    client: &impl GenericClient,
    workspace: &str,
    position: u64,
) -> Result<()> {
    client.execute("UPDATE joppa.board_cache SET first_view=first_view||jsonb_build_object('status_projection',jsonb_build_object('version',$2::int,'position',$3::bigint)) WHERE workspace=$1", &[&workspace, &STATUS_PROJECTION_VERSION, &(position as i64)]).await?;
    Ok(())
}

/// The base row of a projected object: the fields that the decoration helpers read, with the
/// same values as a list row, from address, kind, signal, process, parent, present.
pub(super) fn base_row(r: &tokio_postgres::Row) -> Value {
    let parse = |i: usize| {
        r.get::<_, Option<String>>(i)
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    };
    json!({"address":r.get::<_,String>(0),"kind":r.get::<_,String>(1),
        "signal":parse(2).unwrap_or_else(|| json!({})),"process":parse(3).unwrap_or(Value::Null),
        "parent":r.get::<_,Option<String>>(4),"present":r.get::<_,bool>(5)})
}

/// The child counts of one node: for each type of its present children with a tone, in the
/// order of the type index, how many there are and how many are green.
pub(super) fn child_counts<'a>(
    children: impl IntoIterator<Item = (&'a str, &'a str)>,
    types: &BTreeMap<String, objects::TreeType>,
) -> Option<Value> {
    let mut by_kind = BTreeMap::<&str, (u64, u64)>::new();
    for (child, tone) in children {
        let Some((kind, _)) = child.split_once(':') else {
            continue;
        };
        let count = by_kind.entry(kind).or_default();
        count.0 += 1;
        count.1 += u64::from(tone == "green");
    }
    let mut counts: Vec<_> = by_kind.into_iter().collect();
    counts.sort_by_key(|(kind, _)| (types.get(*kind).and_then(|t| t.index), *kind));
    (!counts.is_empty()).then(|| {
        let counts = counts
            .iter()
            .map(|(kind, (total, passed))| json!({"kind":kind,"total":total,"passed":passed}));
        json!(counts.collect::<Vec<_>>())
    })
}

/// The child counts of every node of a full rebuild.
fn add_child_counts(
    items: &mut [Value],
    counted: &super::tone_items::Counted,
    types: &BTreeMap<String, objects::TreeType>,
) {
    for item in items.iter_mut() {
        let Some(address) = item["address"].as_str() else {
            continue;
        };
        let children = counted.children.get(address).into_iter().flatten();
        let toned = children.filter_map(|c| Some((c.as_str(), (*counted.tones.get(c)?)?)));
        if let Some(counts) = child_counts(toned, types) {
            item["child_counts"] = counts;
        }
    }
}

/// Set the stored decoration on each row, as the helpers set it at the last write.
pub(in crate::store) async fn apply_rollups(
    client: &impl GenericClient,
    workspace: &str,
    items: &mut [Value],
) -> Result<()> {
    let addresses: Vec<String> = items
        .iter()
        .filter_map(|i| i["address"].as_str().map(String::from))
        .collect();
    let mut patches: BTreeMap<String, Value> = BTreeMap::new();
    let sql =
        "SELECT address,rollup::text FROM joppa.objects WHERE workspace=$1 AND address=ANY($2)";
    crate::store::stream::each(client, sql, &[&workspace, &addresses], |r| {
        patches.insert(r.get(0), stored(r.get(1))?);
        Ok(())
    })
    .await?;
    for item in items {
        if let Some(patch) = item["address"].as_str().and_then(|a| patches.get(a)) {
            apply_rollup(item, patch);
        }
    }
    Ok(())
}

/// Set the stored decoration `patch` (the rollup column) on one row.
pub(in crate::store) fn apply_rollup(item: &mut Value, patch: &Value) {
    for field in FIELDS {
        if let Some(value) = patch.get(field) {
            item[field] = value.clone();
        }
    }
    for part in ["process", "signal"] {
        if let Some(inner) = patch[part].as_object()
            && item[part].is_object()
        {
            for (field, value) in inner {
                item[part][field] = value.clone();
            }
        }
    }
}

/// The stored statuses of the requested objects. Objects without a stored status are left
/// out, as the live read left out addresses without an object row.
pub(in crate::store) async fn stored_statuses(
    client: &impl GenericClient,
    workspace: &str,
    targets: &[String],
) -> Result<BTreeMap<String, Value>> {
    let mut statuses = BTreeMap::new();
    let sql = "SELECT address,test_status::text FROM joppa.objects WHERE workspace=$1 AND address=ANY($2)";
    crate::store::stream::each(client, sql, &[&workspace, &targets], |r| {
        statuses.insert(r.get(0), stored(r.get(1))?);
        Ok(())
    })
    .await?;
    Ok(statuses)
}

/// A stored value. A row that the status projection has not reached yet has none, and a
/// read shows it without decoration until the background catch-up stores it.
pub(in crate::store) fn stored(text: Option<String>) -> Result<Value> {
    text.map_or(Ok(json!({})), |text| Ok(serde_json::from_str(&text)?))
}
