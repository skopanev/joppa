//! Debug-only proof that a reused cached workspace state equals a fresh read of its rows.
use super::*;

pub(super) async fn same_as_rows(
    client: &impl GenericClient,
    workspace: &str,
    kept: &Workspace,
) -> Result<()> {
    let (rows, _) = state_rows::current(client, workspace).await?;
    // This proof is not a load of the write: the counter stays as it was.
    crate::probe::STATE_LOADS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    let (kept_json, rows_json) = (serde_json::to_value(kept)?, serde_json::to_value(&rows)?);
    let diff =
        (kept_json != rows_json || kept.unloaded_objects != rows.unloaded_objects).then(|| {
            first_difference(&kept_json, &rows_json, String::new())
                .unwrap_or_else(|| "unloaded_objects".into())
        });
    drop((kept_json, rows_json, rows));
    super::super::stream::trim_heap();
    if let Some(path) = diff {
        anyhow::bail!("the kept state of {workspace} differs from its rows at {path}");
    }
    Ok(())
}

/// The path of the first value that differs, with both values.
fn first_difference(kept: &Value, rows: &Value, path: String) -> Option<String> {
    match (kept, rows) {
        (Value::Object(k), Value::Object(r)) => k.keys().chain(r.keys()).find_map(|key| {
            let (a, b) = (k.get(key), r.get(key));
            let (a, b) = (a.unwrap_or(&Value::Null), b.unwrap_or(&Value::Null));
            first_difference(a, b, format!("{path}/{key}"))
        }),
        (Value::Array(k), Value::Array(r)) if k.len() == r.len() => {
            let mut pairs = k.iter().zip(r).enumerate();
            pairs.find_map(|(i, (a, b))| first_difference(a, b, format!("{path}/{i}")))
        }
        _ => (kept != rows).then(|| format!("{path}: kept {kept}, rows {rows}")),
    }
}
