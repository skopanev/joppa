//! The 8192-byte MCP reply budget and lossless page packers (requirement:pzmhl4nq).
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

/// The largest byte length of an MCP tool reply and of an auto-paged JSON-RPC body.
pub const REPLY_MAX: usize = 8_192;

/// The refusal message when an unpageable tool reply exceeds REPLY_MAX.
pub const REFUSAL: &str =
    "reply exceeds 8 KB: narrow the request with fields, fewer addresses or cursor";

/// Space reserved for `{"jsonrpc":"2.0","id":...,"result":{"content":[{"type":"text","text":...}]}}`.
const ENVELOPE_OVERHEAD: usize = 128;

/// Estimated HTTP JSON-RPC wire byte length of `value` when wrapped as MCP text content.
pub fn wire_len(value: &Value) -> usize {
    let text = value.to_string();
    let escaped = serde_json::to_string(&text).map_or(text.len() + 2, |s| s.len());
    ENVELOPE_OVERHEAD + escaped
}

/// True when both the inner JSON text and the outer JSON-RPC HTTP body stay within REPLY_MAX.
pub fn wire_fits(value: &Value) -> bool {
    let text = value.to_string();
    if text.len() > REPLY_MAX {
        return false;
    }
    let escaped = serde_json::to_string(&text).map_or(text.len() + 2, |s| s.len());
    ENVELOPE_OVERHEAD + escaped <= REPLY_MAX
}

/// Pack `reply[key]` to the longest prefix that fits `wire_fits`, updating `next_cursor` via
/// `cursor_at(last_kept_index)` when items are deferred. If even the first item exceeds the
/// budget, `reply` is returned unchanged so `mcp_lean::text` refuses it cleanly.
pub fn pack_array(mut reply: Value, key: &str, cursor_at: impl Fn(usize) -> String) -> Value {
    if wire_fits(&reply) {
        return reply;
    }
    let orig_next = reply.get("next_cursor").cloned();
    let Some(all) = reply
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
    else {
        return reply;
    };
    if all.is_empty() {
        reply[key] = Value::Array(all);
        return reply;
    }
    let build = |kept: usize| {
        let mut candidate = reply.clone();
        candidate[key] = Value::Array(all[..kept].to_vec());
        if kept < all.len() {
            candidate["next_cursor"] = json!(cursor_at(kept - 1));
        } else if let Some(next) = &orig_next {
            candidate["next_cursor"] = next.clone();
        } else if let Some(map) = candidate.as_object_mut() {
            map.remove("next_cursor");
        }
        candidate
    };
    if !wire_fits(&build(1)) {
        reply[key] = Value::Array(all);
        return reply;
    }
    let (mut lo, mut hi) = (1usize, all.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if wire_fits(&build(mid)) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    while lo > 1 && !wire_fits(&build(lo)) {
        lo -= 1;
    }
    build(lo)
}

fn set_map(target: &mut Value, path: &[&str], map: Map<String, Value>) {
    match path {
        [] => *target = Value::Object(map),
        [only] => target[*only] = Value::Object(map),
        [first, rest @ ..] => set_map(&mut target[*first], rest, map),
    }
}

/// Pack ordered `(key, value)` map entries into `base` at `path`, starting after `cursor` when
/// given, while keeping the outer JSON-RPC body within REPLY_MAX.
pub fn pack_map(
    base: &Value,
    path: &[&str],
    entries: Vec<(String, Value)>,
    cursor: Option<&str>,
    cursor_err: &str,
) -> Result<Value> {
    let start = match cursor {
        None => 0,
        Some(key) => {
            let pos = entries
                .iter()
                .position(|(k, _)| k == key)
                .ok_or_else(|| anyhow::anyhow!("{cursor_err}"))?;
            pos + 1
        }
    };
    if start >= entries.len() && cursor.is_some() {
        bail!("{cursor_err}");
    }
    let mut kept = Map::new();
    let mut last_key = String::new();
    for (idx, (k, v)) in entries.iter().enumerate().skip(start) {
        kept.insert(k.clone(), v.clone());
        let mut candidate = base.clone();
        set_map(&mut candidate, path, kept.clone());
        if idx + 1 < entries.len() {
            candidate["next_cursor"] = json!(k);
        }
        if kept.len() > 1 && !wire_fits(&candidate) {
            kept.remove(k);
            let mut out = base.clone();
            set_map(&mut out, path, kept);
            out["next_cursor"] = json!(last_key);
            return Ok(out);
        }
        last_key.clone_from(k);
    }
    let mut out = base.clone();
    set_map(&mut out, path, kept);
    Ok(out)
}

/// Return the longest non-empty UTF-8 slice of `s` starting at `start` that satisfies `fits`.
pub fn utf8_chunk(
    s: &str,
    start: usize,
    fits: impl Fn(&str, Option<usize>) -> bool,
) -> Result<(&str, Option<usize>)> {
    if start >= s.len() || !s.is_char_boundary(start) {
        bail!("invalid cursor, start again without cursor");
    }
    let rest = &s[start..];
    if fits(rest, None) {
        return Ok((rest, None));
    }
    let mut ends: Vec<usize> = rest
        .char_indices()
        .skip(1)
        .map(|(i, _)| start + i)
        .collect();
    ends.push(s.len());
    let (mut lo, mut hi) = (0usize, ends.len() - 1);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let end = ends[mid];
        let next = (end < s.len()).then_some(end);
        if fits(&s[start..end], next) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let end = ends[lo];
    Ok((&s[start..end], (end < s.len()).then_some(end)))
}

/// Compact a large joppa_batch receipt so 100 operations fit within 8192 wire bytes.
pub fn compact_batch(reply: &mut Value) {
    if let Some(results) = reply.get_mut("results").and_then(Value::as_array_mut) {
        for r in results.iter_mut() {
            if let Some(map) = r.as_object_mut()
                && map.get("object") == Some(&Value::Null)
            {
                map.remove("object");
            }
            if let Some(cmd) = r["command"].as_object_mut() {
                cmd.remove("reason");
            }
            if r["object"]["address"].is_string() {
                if let Some(map) = r.as_object_mut() {
                    map.remove("command");
                }
                if let Some(obj) = r["object"].as_object_mut() {
                    obj.remove("parent_revision");
                }
            }
        }
    }
    if !wire_fits(reply)
        && let Some(results) = reply.get_mut("results").and_then(Value::as_array_mut)
    {
        let first = results.first().and_then(|r| r["position"].as_i64());
        let last = results.last().and_then(|r| r["position"].as_i64());
        for r in results.iter_mut() {
            r.as_object_mut().map(|m| m.remove("position"));
        }
        if let (Some(f), Some(l)) = (first, last) {
            reply["first_position"] = json!(f);
            reply["last_position"] = json!(l);
        }
    }
    if !wire_fits(reply)
        && let Some(results) = reply.get_mut("results").and_then(Value::as_array_mut)
    {
        for r in results.iter_mut() {
            if r["command"].is_object() {
                r["command"] = json!({"op": r["command"]["op"]});
            }
        }
    }
}

/// Page an oversized `unbound` list in joppa_record_results via `cursor` and `next_cursor`.
pub fn page_record(reply: &mut Value, offset: usize) {
    if offset == 0 && wire_fits(reply) {
        return;
    }
    let Some(all) = reply
        .get_mut("unbound")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
    else {
        return;
    };
    let total = all.len();
    reply["unbound"] = Value::Array(all.into_iter().skip(offset).collect());
    reply["unbound_total"] = json!(total);
    let current = std::mem::take(reply);
    *reply = pack_array(current, "unbound", |i| (offset + i + 1).to_string());
}
