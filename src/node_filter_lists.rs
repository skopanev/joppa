//! Multi-value parsing and recursive subtree SQL for `parent`, `owner`, and `assignee`.
use super::sets::MOST;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

/// Recursive descendants within depth `$3` below any parent in `$2::text[]`.
/// Uses `LEFT JOIN joppa.object_aliases` with no correlated `SubPlan`.
pub(super) const SUBTREES: &str = "WITH RECURSIVE node(address) AS (
        SELECT COALESCE(t.target,p) FROM unnest($2::text[]) p
            LEFT JOIN joppa.object_aliases t ON t.workspace=$1 AND t.address=p
    ), sub(address,depth) AS (
        SELECT c.address,1 FROM node n
            LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=n.address
            CROSS JOIN LATERAL (VALUES (n.address),(a.address)) k(key)
            JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND (c.present OR $4)
        UNION
        SELECT c.address,s.depth+1 FROM sub s
            LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=s.address
            CROSS JOIN LATERAL (VALUES (s.address),(a.address)) k(key)
            JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND (c.present OR $4)
            WHERE $3::int IS NULL OR s.depth<$3
    ) SELECT DISTINCT address FROM sub";

fn items(
    a: &Value,
    name: &str,
    allow_empty: bool,
    split_commas: bool,
) -> Result<Option<Vec<String>>> {
    let refusal = || format!("{name} must be a string or a list of strings");
    let raw = match a.get(name) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if split_commas && s.contains(',') => {
            s.split(',').map(str::to_owned).collect()
        }
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .with_context(refusal)?,
        Some(_) => bail!(refusal()),
    };
    ensure!(
        !raw.is_empty()
            && raw.len() <= MOST
            && raw
                .iter()
                .all(|v| (allow_empty || !v.is_empty()) && v.len() <= 200),
        refusal()
    );
    Ok(Some(raw))
}

/// Parse `parent` into single `parent` (including `*`) or 2+ `parents`.
pub(super) fn parents(a: &Value) -> Result<(Option<String>, Option<Vec<String>>)> {
    let Some(mut values) = items(a, "parent", false, true)? else {
        return Ok((None, None));
    };
    if values.iter().any(|v| v == "*") {
        return Ok((Some("*".to_owned()), None));
    }
    if values.len() == 1 {
        return Ok((values.pop(), None));
    }
    Ok((None, Some(values)))
}

/// Parse `owner` into single `owner` or 2+ `owners`.
pub(super) fn owners(a: &Value) -> Result<(Option<String>, Option<Vec<String>>)> {
    let Some(mut values) = items(a, "owner", false, false)? else {
        return Ok((None, None));
    };
    if values.len() == 1 {
        return Ok((values.pop(), None));
    }
    Ok((None, Some(values)))
}

/// Parse `assignee` into single `assignee` (`""` = unassigned) or 2+ `assignees`.
pub(super) fn assignees(a: &Value) -> Result<(Option<String>, Option<Vec<String>>)> {
    let Some(mut values) = items(a, "assignee", true, false)? else {
        return Ok((None, None));
    };
    if values.len() == 1 {
        return Ok((values.pop(), None));
    }
    Ok((None, Some(values)))
}
