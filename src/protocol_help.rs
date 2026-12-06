//! joppa_help: a short table of contents, or one section, or the shape of one operation,
//! paged within 8192 wire bytes via `cursor` (requirement:pzmhl4nq).
use anyhow::{Context, Result, bail, ensure};
use deadpool_postgres::Pool;
use joppa::{
    commands::{OPTIONAL_FIELDS, mcp_operations},
    mcp_budget::{pack_map, wire_fits},
    store,
};
use serde_json::{Map, Value, json};

const SECTIONS: [(&str, &str); 6] = [
    (
        "operations",
        "The required fields and the callers of each operation. Supply op to read one operation.",
    ),
    ("writing", "The ASD-STE100 rules for new technical text."),
    (
        "objects",
        "The object model: types, typed and computed fields, relations, comments, tests and archives.",
    ),
    (
        "search",
        "How joppa_search finds, ranks and filters objects.",
    ),
    (
        "process",
        "The work rules: Inbox items, Sources, the 11111 checklist, the Reviewer, Tasks and tests.",
    ),
    (
        "examples",
        "One save_object example for each type of the workspace. Needs workspace; kind gives one type.",
    ),
];

const HINT: &str = "Supply section to read one section, or op to read one operation.";
const PROCESS_RULES: &str = include_str!("../docs/agent-process.txt");
const CURSOR_ERR: &str = "invalid help cursor, start again without cursor";

/// Split markdown text into contiguous byte slices at `## ` headings (and `\n\n` if needed)
/// so concatenating all pages yields `doc` byte for byte.
fn markdown_pages<'a>(section: &str, doc: &'a str) -> Vec<&'a str> {
    if wire_fits(&json!({section: doc})) {
        return vec![doc];
    }
    let mut cuts = vec![0usize];
    for (idx, _) in doc.match_indices("\n## ") {
        if idx > 120 {
            cuts.push(idx + 1);
        }
    }
    cuts.push(doc.len());
    let mut atoms: Vec<(usize, usize)> = Vec::new();
    for pair in cuts.windows(2) {
        let (s, e) = (pair[0], pair[1]);
        if wire_fits(&json!({section: &doc[s..e], "next_cursor": "99"})) {
            atoms.push((s, e));
        } else {
            let mut p = s;
            for (rel, _) in doc[s..e].match_indices("\n\n") {
                let split = s + rel + 2;
                if split > p {
                    atoms.push((p, split));
                    p = split;
                }
            }
            if p < e {
                atoms.push((p, e));
            }
        }
    }
    let mut pages = Vec::new();
    let mut i = 0;
    while i < atoms.len() {
        let start = atoms[i].0;
        let mut end = atoms[i].1;
        let mut j = i + 1;
        while j < atoms.len() {
            let cand_end = atoms[j].1;
            let mut probe = json!({section: &doc[start..cand_end]});
            if j + 1 < atoms.len() {
                probe["next_cursor"] = json!("99");
            }
            if wire_fits(&probe) {
                end = cand_end;
                j += 1;
            } else {
                break;
            }
        }
        pages.push(&doc[start..end]);
        i = j;
    }
    pages
}

fn page_doc(section: &str, doc: &str, cursor: Option<&str>) -> Result<Value> {
    let pages = markdown_pages(section, doc);
    let idx = match cursor {
        None => 0,
        Some(c) => c
            .parse::<usize>()
            .ok()
            .filter(|&n| n >= 1 && n < pages.len())
            .ok_or_else(|| anyhow::anyhow!("{CURSOR_ERR}"))?,
    };
    let mut out = Map::new();
    out.insert(section.to_owned(), json!(pages[idx]));
    if idx + 1 < pages.len() {
        out.insert("next_cursor".into(), json!((idx + 1).to_string()));
    }
    Ok(Value::Object(out))
}

pub(super) async fn help(pool: &Pool, actor: &str, a: &Value) -> Result<Value> {
    let text = |key: &str| match &a[key] {
        Value::Null => Ok(None),
        value => value
            .as_str()
            .map(Some)
            .with_context(|| format!("{key} must be a string")),
    };
    let (section, op, kind, cursor) = (
        text("section")?,
        text("op")?,
        text("kind")?,
        text("cursor")?,
    );
    ensure!(
        op.is_none() || section.is_none_or(|s| s == "operations"),
        "op reads the operations section"
    );
    ensure!(
        kind.is_none() || section.is_none_or(|s| s == "examples"),
        "kind reads the examples section"
    );
    let implied = op.map(|_| "operations").or(kind.map(|_| "examples"));
    let Some(section) = section.or(implied) else {
        ensure!(cursor.is_none(), "{CURSOR_ERR}");
        let sections: Map<String, Value> = SECTIONS
            .iter()
            .map(|(name, text)| ((*name).to_owned(), json!(text)))
            .collect();
        let ops: Vec<&str> = mcp_operations().map(|o| o.name).collect();
        return Ok(json!({"sections": sections, "ops": ops, "hint": HINT}));
    };
    match section {
        "operations" => {
            let entries: Vec<(String, Value)> = mcp_operations()
                .filter(|o| op.is_none_or(|name| name == o.name))
                .map(|o| {
                    let mut shape = json!({"required": o.required, "callers": o.callers});
                    let optional = OPTIONAL_FIELDS.iter().find(|(name, _)| *name == o.name);
                    if let Some((_, fields)) = optional {
                        let fields: Map<String, Value> = fields
                            .iter()
                            .map(|(f, v)| ((*f).into(), json!(v)))
                            .collect();
                        shape["optional"] = Value::Object(fields);
                    }
                    (o.name.to_owned(), shape)
                })
                .collect();
            if let Some(op) = op {
                ensure!(!entries.is_empty(), "unknown operation {op}");
            }
            pack_map(
                &json!({"operations": {}}),
                &["operations"],
                entries,
                cursor,
                CURSOR_ERR,
            )
        }
        "writing" => page_doc(section, super::WRITING_RULES, cursor),
        "objects" => page_doc(section, include_str!("../docs/objects.md"), cursor),
        "search" => page_doc(section, include_str!("../docs/search.md"), cursor),
        "process" => page_doc(section, PROCESS_RULES, cursor),
        "tree" => bail!("section tree was removed; use joppa_tree"),
        "examples" => {
            let workspace = text("workspace")?.context("section examples needs workspace")?;
            let tree = store::tree_schema(pool, workspace, actor, None).await?;
            let mut types: std::collections::BTreeMap<String, joppa::objects::TreeType> =
                serde_json::from_value(tree["schema"]["types"].clone())?;
            if let Some(kind) = kind {
                ensure!(types.contains_key(kind), "unknown type {kind}");
                types.retain(|name, _| name == kind);
            }
            let examples = joppa::save_examples::save_examples(&types);
            let entries: Vec<(String, Value)> = examples
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            pack_map(
                &json!({"examples": {}}),
                &["examples"],
                entries,
                cursor,
                CURSOR_ERR,
            )
        }
        _ => bail!("unknown section {section}; read joppa_help without section for the list"),
    }
}
