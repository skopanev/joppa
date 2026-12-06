//! Single-address MCP shaping and lossless cursor pagination within 8192 wire bytes
//! (requirement:pzmhl4nq).
use anyhow::{Context, Result, bail, ensure};
use joppa::mcp_budget::{pack_array, utf8_chunk, wire_fits};
use serde_json::{Map, Value, json};

const SMALL_KEYS: [&str; 4] = ["title", "owner", "assignee", "status"];
const CURSOR_ERR: &str = "invalid cursor, start again without cursor";

fn small_val(v: &Value) -> bool {
    !v.is_null() && v.to_string().len() <= 512
}

fn omitted_entries(full_data: &Value) -> (Map<String, Value>, Vec<(String, Value)>) {
    let (mut small, mut omitted) = (Map::new(), Vec::new());
    for (k, v) in full_data.as_object().into_iter().flatten() {
        if SMALL_KEYS.contains(&k.as_str()) && small_val(v) {
            small.insert(k.clone(), v.clone());
        } else {
            omitted.push((k.clone(), v.clone()));
        }
    }
    (small, omitted)
}

fn all_data_keys(full_data: &Value, computed: &Value) -> Vec<String> {
    let mut keys: Vec<String> = full_data
        .as_object()
        .into_iter()
        .flatten()
        .chain(computed.as_object().into_iter().flatten())
        .map(|(k, _)| k.clone())
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

fn stream_string(
    key: &str,
    s: &str,
    byte_start: usize,
    tail_cursor: Option<&str>,
) -> Result<Value> {
    let char_offset = s[..byte_start.min(s.len())].chars().count();
    let total_chars = s.chars().count();
    let (chunk, next_byte) = utf8_chunk(s, byte_start, |slice, more| {
        let mut probe = json!({
            "field": key,
            "offset": char_offset,
            "length": total_chars,
            "value": slice,
        });
        if let Some(end) = more {
            probe["next_cursor"] = json!(format!("field:{key}:{end}"));
        } else if let Some(tail) = tail_cursor {
            probe["next_cursor"] = json!(tail);
        }
        wire_fits(&probe)
    })?;
    let mut out = json!({
        "field": key,
        "offset": char_offset,
        "length": total_chars,
        "value": chunk,
    });
    if let Some(end) = next_byte {
        out["next_cursor"] = json!(format!("field:{key}:{end}"));
    } else if let Some(tail) = tail_cursor {
        out["next_cursor"] = json!(tail);
    }
    Ok(out)
}

/// Shape or page a default single-address card (`fields` is None and `revision` is None).
pub(super) fn card(mut item: Value, cursor: Option<&str>) -> Result<Value> {
    if cursor.is_none() && wire_fits(&item) {
        return Ok(item);
    }
    let full_data = item["data"].clone();
    let computed = item.get("computed").cloned().unwrap_or(Value::Null);
    if let Some(cur) = cursor {
        let (_, omitted) = omitted_entries(&full_data);
        if let Some(idx_s) = cur.strip_prefix("data:") {
            let idx: usize = idx_s.parse().ok().context(CURSOR_ERR)?;
            ensure!(idx < omitted.len(), "{CURSOR_ERR}");
            let (ref first_k, ref first_v) = omitted[idx];
            if let Some(s) = first_v.as_str() {
                let tail = (idx + 1 < omitted.len()).then(|| format!("data:{}", idx + 1));
                let mut single = json!({"data": {first_k: first_v}});
                if let Some(t) = &tail {
                    single["next_cursor"] = json!(t);
                }
                if !wire_fits(&single) {
                    return stream_string(first_k, s, 0, tail.as_deref());
                }
            }
            let mut packed = Map::new();
            let mut end = idx;
            for (i, (k, v)) in omitted.iter().enumerate().skip(idx) {
                packed.insert(k.clone(), v.clone());
                let mut probe = json!({"data": packed.clone()});
                if i + 1 < omitted.len() {
                    probe["next_cursor"] = json!(format!("data:{}", i + 1));
                }
                if wire_fits(&probe) {
                    end = i + 1;
                } else {
                    packed.remove(k);
                    break;
                }
            }
            ensure!(!packed.is_empty(), "{CURSOR_ERR}");
            let mut out = json!({"data": packed});
            if end < omitted.len() {
                out["next_cursor"] = json!(format!("data:{end}"));
            }
            return Ok(out);
        }
        if let Some(rest) = cur.strip_prefix("field:") {
            let (key, off_s) = rest.rsplit_once(':').context(CURSOR_ERR)?;
            let byte_off: usize = off_s.parse().ok().context(CURSOR_ERR)?;
            let pos = omitted
                .iter()
                .position(|(k, _)| k == key)
                .context(CURSOR_ERR)?;
            let s = omitted[pos].1.as_str().context(CURSOR_ERR)?;
            let tail = (pos + 1 < omitted.len()).then(|| format!("data:{}", pos + 1));
            return stream_string(key, s, byte_off, tail.as_deref());
        }
        bail!("{CURSOR_ERR}");
    }
    if item.get("relations").is_some() {
        if let Some(map) = item.as_object_mut() {
            map.remove("relations");
            map.insert("relations_paged".into(), json!(true));
        }
        if wire_fits(&item) {
            return Ok(item);
        }
    }
    let keys = all_data_keys(&full_data, &computed);
    let (small, omitted) = omitted_entries(&full_data);
    item["data"] = Value::Object(small);
    item["data_keys"] = json!(keys);
    if !omitted.is_empty() {
        item["next_cursor"] = json!("data:0");
    }
    if !wire_fits(&item)
        && let Some(map) = item.as_object_mut()
    {
        map.remove("computed");
        map.remove("remote_links");
    }
    Ok(item)
}

/// Shape or page a single-address read with `fields` (or `revision`).
pub(super) fn fields_or_revision(
    mut item: Value,
    cursor: Option<&str>,
    comments_cursor: Option<&str>,
) -> Result<Value> {
    if let Some(cur) = cursor {
        if let Some(rest) = cur.strip_prefix("field:") {
            let (key, off_s) = rest.rsplit_once(':').context(CURSOR_ERR)?;
            let byte_off: usize = off_s.parse().ok().context(CURSOR_ERR)?;
            let s = item[key]
                .as_str()
                .or_else(|| {
                    (key == "data.body")
                        .then(|| item["data"]["body"].as_str())
                        .flatten()
                })
                .context(CURSOR_ERR)?
                .to_owned();
            let total_chars = s.chars().count();
            let (chunk, next_byte) = utf8_chunk(&s, byte_off, |slice, more| {
                let mut probe = json!({key: slice, "field_length": total_chars});
                if let Some(end) = more {
                    probe["next_cursor"] = json!(format!("field:{key}:{end}"));
                }
                wire_fits(&probe)
            })?;
            let mut out = json!({key: chunk, "field_length": total_chars});
            if let Some(end) = next_byte {
                out["next_cursor"] = json!(format!("field:{key}:{end}"));
            }
            return Ok(out);
        }
        if let Some(files) = item.get_mut("files").and_then(Value::as_array_mut) {
            let pos = files
                .iter()
                .position(|f| f["id"].as_str() == Some(cur))
                .context("invalid file cursor, start again without cursor")?;
            files.drain(..=pos);
            let ids: Vec<String> = files
                .iter()
                .map(|f| f["id"].as_str().unwrap_or_default().to_owned())
                .collect();
            return Ok(pack_array(item, "files", |i| ids[i].clone()));
        }
        bail!("{CURSOR_ERR}");
    }
    if wire_fits(&item) {
        return Ok(item);
    }
    let c_start = comments_cursor
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    item = super::pack::trim_nested(item, c_start);
    if wire_fits(&item) {
        return Ok(item);
    }
    let big_key = item
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.len())))
        .max_by_key(|(_, len)| *len)
        .filter(|(_, len)| *len > 1024)
        .map(|(k, _)| k);
    if let Some(key) = big_key {
        let s = item[&key].as_str().unwrap_or_default().to_owned();
        let total_chars = s.chars().count();
        let (chunk, next_byte) = utf8_chunk(&s, 0, |slice, more| {
            let mut probe = item.clone();
            probe[&key] = json!(slice);
            probe["field_length"] = json!(total_chars);
            if let Some(end) = more {
                probe["next_cursor"] = json!(format!("field:{key}:{end}"));
            }
            wire_fits(&probe)
        })?;
        item[&key] = json!(chunk);
        item["field_length"] = json!(total_chars);
        if let Some(end) = next_byte {
            item["next_cursor"] = json!(format!("field:{key}:{end}"));
        }
    }
    Ok(item)
}
