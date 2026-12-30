//! Live-only `expect_children` concurrency guard on `save_object`.
//! Stripped before journal persistence (like `clean`), checked under the workspace write lock.
use crate::model::Workspace;
use crate::objects::{address, resolve_address, schema};
use anyhow::{Result, bail, ensure};
use serde_json::Value;
use std::collections::BTreeMap;

/// Expected direct present children per child kind: `kind -> { address -> revision }`.
pub type ExpectedChildren = BTreeMap<String, BTreeMap<String, u32>>;

/// Remove and parse optional `expect_children` from a live `save_object` command.
pub fn take(value: &mut Value) -> Result<Option<ExpectedChildren>> {
    if value["op"] != "save_object" {
        return Ok(None);
    }
    let Some(raw) = value
        .as_object_mut()
        .and_then(|m| m.remove("expect_children"))
    else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let Some(kinds) = raw.as_object() else {
        bail!("expect_children must be an object mapping child kind to address revisions");
    };
    let mut parsed = ExpectedChildren::new();
    for (kind, entries) in kinds {
        crate::commands::identifier(kind)?;
        let Some(children) = entries.as_object() else {
            bail!("expect_children.{kind} must be an object mapping address to revision");
        };
        let mut map = BTreeMap::new();
        for (addr, rev) in children {
            ensure!(
                !addr.trim().is_empty(),
                "expect_children.{kind} contains an empty address"
            );
            let rev = rev
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "expect_children.{kind}.{addr} must be a positive integer revision"
                    )
                })?;
            map.insert(addr.clone(), rev);
        }
        parsed.insert(kind.clone(), map);
    }
    Ok(Some(parsed))
}

/// Verify that the live direct present children of the target object match `expected` exactly.
pub fn check(w: &Workspace, value: &Value, expected: &ExpectedChildren) -> Result<()> {
    let (Some(kind), Some(id)) = (value["kind"].as_str(), value["id"].as_str()) else {
        return Ok(());
    };
    let addr = address(kind, id);
    let target = resolve_address(w, &addr);
    let types = &schema(w).types;
    for (child_kind, want_raw) in expected {
        ensure!(
            types.contains_key(child_kind),
            "unknown child type {child_kind} in expect_children"
        );
        let mut want: BTreeMap<String, u32> = BTreeMap::new();
        for (addr, &rev) in want_raw {
            let canon = resolve_address(w, addr).to_owned();
            if let Some(prev) = want.insert(canon.clone(), rev) {
                ensure!(
                    prev == rev,
                    "conflicting revisions for {canon} in expect_children.{child_kind}"
                );
            }
        }
        let mut actual: BTreeMap<String, u32> = BTreeMap::new();
        for (addr, obj) in &w.objects {
            let cur = obj.current();
            if obj.kind == *child_kind
                && cur.present
                && cur.parent.as_deref().map(|p| resolve_address(w, p)) == Some(target)
            {
                actual.insert(addr.clone(), cur.revision);
            }
        }
        if actual == want {
            continue;
        }
        let unexpected: Vec<&str> = actual
            .keys()
            .filter(|k| !want.contains_key(*k))
            .map(String::as_str)
            .collect();
        let missing: Vec<&str> = want
            .keys()
            .filter(|k| !actual.contains_key(*k))
            .map(String::as_str)
            .collect();
        let changed: Vec<String> = want
            .iter()
            .filter_map(|(k, &e)| {
                actual
                    .get(k)
                    .filter(|&&a| a != e)
                    .map(|&a| format!("{k} (expected {e}, current {a})"))
            })
            .collect();
        let mut parts = vec![];
        if !unexpected.is_empty() {
            parts.push(format!("unexpected [{}]", unexpected.join(", ")));
        }
        if !missing.is_empty() {
            parts.push(format!("missing [{}]", missing.join(", ")));
        }
        if !changed.is_empty() {
            parts.push(format!("revision mismatch [{}]", changed.join(", ")));
        }
        bail!(
            "stale children on {target} for {child_kind}: {}",
            parts.join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn take_strips_expect_children_and_validates_shape() {
        let mut cmd = json!({
            "op": "save_object",
            "kind": "ac",
            "id": "a",
            "revision": 1,
            "expect_children": {"task": {"task:t1": 2}},
            "data": {},
            "reason": "r"
        });
        let got = take(&mut cmd).unwrap().unwrap();
        assert!(cmd.get("expect_children").is_none());
        assert_eq!(got["task"]["task:t1"], 2);

        let mut bad = json!({"op": "save_object", "expect_children": {"task": {"task:t1": 0}}});
        assert!(
            take(&mut bad)
                .unwrap_err()
                .to_string()
                .contains("positive integer")
        );
    }
}
