//! joppa_tree over MCP (requirement:pzmhl4nq): optional `kind`, `section` and `cursor`,
//! paging `schema.types` alphabetically within 8192 wire bytes.
use anyhow::{Context, Result, bail, ensure};
use deadpool_postgres::Pool;
use joppa::{
    mcp_budget::{pack_map, wire_fits},
    mcp_lean, read_compact, store,
};
use serde_json::{Map, Value, json};

const SECTIONS: [&str; 5] = [
    "types",
    "relations",
    "filters",
    "priorities",
    "test_results",
];
const CURSOR_ERR: &str = "invalid tree cursor, start again without cursor";

fn parse_kinds(v: &Value) -> Result<Option<Vec<String>>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => {
            ensure!(!s.is_empty(), "kind cannot be empty");
            Ok(Some(vec![s.clone()]))
        }
        Value::Array(items) => {
            ensure!(!items.is_empty(), "kind cannot be empty");
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let s = item.as_str().context("kind entries must be strings")?;
                ensure!(!s.is_empty(), "kind cannot be empty");
                out.push(s.to_owned());
            }
            Ok(Some(out))
        }
        _ => bail!("kind must be a string or an array of strings"),
    }
}

fn opt_str<'a>(a: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match &a[key] {
        Value::Null => Ok(None),
        v => v
            .as_str()
            .map(Some)
            .with_context(|| format!("{key} must be a string")),
    }
}

pub(super) async fn tree(pool: &Pool, actor: &str, a: &Value, raw_args: &Value) -> Result<Value> {
    let workspace = a["workspace"].as_str().context("missing workspace")?;
    let revision = a
        .get("revision")
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .context("invalid schema revision")
        })
        .transpose()?;
    let kinds = parse_kinds(&a["kind"])?;
    let section = opt_str(a, "section")?;
    let cursor = opt_str(a, "cursor")?;
    if let Some(s) = section {
        ensure!(SECTIONS.contains(&s), "unknown tree section {s}");
        ensure!(
            kinds.is_none() || s == "types",
            "kind filters the types section"
        );
        ensure!(
            cursor.is_none() || s == "types" || s == "relations",
            "cursor pages the types or relations section"
        );
    }
    let mut reply = store::tree_schema(pool, workspace, actor, revision).await?;
    read_compact::rename_title_length(&mut reply);
    reply = mcp_lean::lean("joppa_tree", raw_args, reply);
    let rev = reply["schema"]["revision"].clone();
    let ws_key = reply.get("workspace_key").cloned();
    let base_with = |mut schema: Map<String, Value>| {
        schema.insert("revision".into(), rev.clone());
        let mut root = Map::new();
        if let Some(k) = &ws_key {
            root.insert("workspace_key".into(), k.clone());
        }
        root.insert("schema".into(), Value::Object(schema));
        Value::Object(root)
    };
    let mut entries: Vec<(String, Value)> = reply["schema"]["types"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(wanted) = &kinds {
        for k in wanted {
            ensure!(
                entries.iter().any(|(name, _)| name == k),
                "unknown type {k}"
            );
        }
        entries.retain(|(name, _)| wanted.contains(name));
        let mut schema = Map::new();
        schema.insert("types".into(), json!({}));
        return pack_map(
            &base_with(schema),
            &["schema", "types"],
            entries,
            cursor,
            CURSOR_ERR,
        );
    }
    if let Some(sec) = section {
        let mut schema = Map::new();
        if sec == "types" {
            schema.insert("types".into(), json!({}));
            return pack_map(
                &base_with(schema),
                &["schema", "types"],
                entries,
                cursor,
                CURSOR_ERR,
            );
        }
        if sec == "relations" {
            let rels: Vec<(String, Value)> = reply["schema"]["relations"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            schema.insert("relations".into(), json!({}));
            return pack_map(
                &base_with(schema),
                &["schema", "relations"],
                rels,
                cursor,
                CURSOR_ERR,
            );
        }
        let val = reply["schema"]
            .get(sec)
            .cloned()
            .unwrap_or_else(|| json!({}));
        schema.insert(sec.into(), val);
        return Ok(base_with(schema));
    }
    if cursor.is_none() && wire_fits(&reply) {
        return Ok(reply);
    }
    if cursor.is_none() {
        let mut base = reply;
        base["schema"]["types"] = json!({});
        if !wire_fits(&base)
            && let Some(map) = base["schema"].as_object_mut()
        {
            map.remove("relations");
            base["relations_paged"] = json!(true);
        }
        return pack_map(&base, &["schema", "types"], entries, None, CURSOR_ERR);
    }
    let mut schema = Map::new();
    schema.insert("types".into(), json!({}));
    pack_map(
        &base_with(schema),
        &["schema", "types"],
        entries,
        cursor,
        CURSOR_ERR,
    )
}
