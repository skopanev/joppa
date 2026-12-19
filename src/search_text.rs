//! Clean prose extraction for search and vector embeddings.
//! Only human-readable text enters search documents and provider requests.
//! Operational fields, quiet fields, references, structures, and machine tokens stay out.
use crate::model::Notes;
use crate::objects::TreeType;
use serde_json::Value;

/// Built-in metadata and workflow keys that carry no searchable prose.
const SKIP_KEYS: [&str; 17] = [
    "title",
    "archived",
    "owner",
    "assignee",
    "status",
    "stage",
    "priority",
    "tags",
    "depends_on",
    "before_launch",
    "parent_hash",
    "parent_hash_current",
    "parent_changed",
    "contract_hash",
    "commit",
    "workspace",
    "kind",
];

/// Exact technical key names that hold machine identifiers rather than prose.
const TECH_KEYS: [&str; 6] = ["sha256", "url", "uri", "lease", "token", "hash"];

/// Key suffixes that hold hashes, identifiers, links, timestamps, or leases.
const TECH_SUFFIXES: [&str; 11] = [
    "_hash", "_sha256", "_sha1", "_md5", "_id", "_ids", "_at", "_url", "_uri", "_token", "_lease",
];

/// Extract searchable prose from one object `data` map.
/// The title lives in its own column, so this function omits it.
pub fn object_prose(data: &Value, kind_rule: Option<&TreeType>) -> String {
    let Some(map) = data.as_object() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for primary in ["body", "text"] {
        if let Some(text) = map.get(primary).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
        }
    }
    let mut extra: Vec<(&str, &str)> = Vec::new();
    for (key, value) in map {
        if key == "body" || key == "text" || !keep_key(key, kind_rule) {
            continue;
        }
        let Some(raw) = value.as_str() else {
            continue;
        };
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !is_machine_token(trimmed) {
            extra.push((key.as_str(), trimmed));
        }
    }
    extra.sort_unstable_by_key(|(key, _)| *key);
    for (_, text) in extra {
        parts.push(text);
    }
    parts.join("\n")
}

/// Extract clean full-text lines from object notes for PostgreSQL word search.
pub fn notes_fts(notes: &Notes) -> Vec<String> {
    let mut out = Vec::new();
    let desc = notes.description.trim();
    if !desc.is_empty() {
        out.push(desc.to_owned());
    }
    for comment in notes.comments.values().filter(|c| !c.withdrawn) {
        let text = comment.text.trim();
        if !text.is_empty() {
            out.push(text.to_owned());
        }
    }
    for file in notes.attachments.values().filter(|a| !a.removed) {
        let name = file.name.trim();
        if !name.is_empty() {
            out.push(name.to_owned());
        }
    }
    out
}

/// Assemble clean full-text and vector-input text for one present object.
/// Returns `None` when the object or any ancestor is archived or forms a cycle.
pub(crate) fn document_parts(
    state: &crate::model::Workspace,
    configured: &crate::objects::SchemaRevision,
    key: &str,
    process: Option<(&str, &crate::model::Revision)>,
) -> Option<(String, String)> {
    let mut ancestors = Vec::new();
    let mut own_prose = String::new();
    let mut current = Some(key);
    let mut seen = std::collections::BTreeSet::new();
    while let Some(address) = current {
        if !seen.insert(address) {
            return None;
        }
        let Some(ancestor) = state.objects.get(address) else {
            break;
        };
        let r = ancestor.current();
        if r.data["archived"] == true {
            return None;
        }
        let kind_rule = configured.types.get(&ancestor.kind);
        if address == key {
            own_prose = object_prose(&r.data, kind_rule);
        } else {
            let type_title = kind_rule.map_or(ancestor.kind.as_str(), |t| t.title.as_str());
            let node_title = r.data["title"].as_str().unwrap_or(&ancestor.id);
            ancestors.push(format!("{type_title}: {node_title}"));
        }
        current = r.parent.as_deref();
    }
    ancestors.reverse();
    let mut embed_parts = ancestors;
    if !own_prose.is_empty() {
        embed_parts.push(own_prose);
    }
    let annotation = crate::objects::annotation_address(state, key);
    let notes = state.notes.get(&annotation);
    if let Some(desc) = notes
        .map(|n| n.description.trim())
        .filter(|s| !s.is_empty())
    {
        embed_parts.push(desc.to_owned());
    }
    let mut fts_parts = embed_parts.clone();
    if let Some((req, r)) = process {
        for comment in state.requirements[req]
            .comments
            .values()
            .filter(|c| c.revision == r.number && !c.withdrawn)
        {
            let text = comment.text.trim();
            if !text.is_empty() {
                fts_parts.push(text.to_owned());
            }
        }
    }
    if let Some(notes) = notes {
        for line in notes_fts(notes) {
            if !fts_parts.contains(&line) {
                fts_parts.push(line);
            }
        }
    }
    Some((fts_parts.join("\n"), embed_parts.join("\n")))
}

/// True when `key` can hold searchable prose under `kind_rule`.
fn keep_key(key: &str, kind_rule: Option<&TreeType>) -> bool {
    if SKIP_KEYS.contains(&key)
        || TECH_KEYS.contains(&key)
        || TECH_SUFFIXES.iter().any(|suffix| key.ends_with(suffix))
    {
        return false;
    }
    let Some(rule) = kind_rule else {
        return true;
    };
    if rule.references.contains_key(key) {
        return false;
    }
    let Some(field) = rule.fields.get(key) else {
        return true;
    };
    field.kind == "text"
        && field.source() == "own"
        && !field.key_write
        && field.reset_on_change != Some(false)
}

/// True when `s` is a single opaque token such as a hash, actor ID, UUID, URL, date, or address.
fn is_machine_token(s: &str) -> bool {
    if s.contains(char::is_whitespace) {
        return false;
    }
    if (s.starts_with("user-") && s.len() >= 16)
        || (s.len() >= 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || is_uuid(s)
        || s.starts_with("http://")
        || s.starts_with("https://")
        || is_iso_date(s)
        || is_address(s)
        || matches!(s, "true" | "false" | "null")
        || s.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}

fn is_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 36
        && [8, 13, 18, 23].into_iter().all(|i| bytes[i] == b'-')
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| [8, 13, 18, 23].contains(&i) || b.is_ascii_hexdigit())
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && (b.len() == 10 || matches!(b[10], b'T' | b't'))
}

fn is_address(s: &str) -> bool {
    let Some((left, right)) = s.split_once(':') else {
        return false;
    };
    !left.is_empty()
        && !right.is_empty()
        && !right.contains(':')
        && left
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && right
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
#[path = "search_text_tests.rs"]
mod tests;
