//! Multi-address packing and nested item trimming within 8192 wire bytes (requirement:pzmhl4nq).
use joppa::{
    mcp_budget::{pack_array, wire_fits},
    read_compact as rc,
};
use serde_json::{Value, json};

fn detail_key(field: &str) -> bool {
    rc::DETAIL_FIELDS.contains(&rc::head(field))
}

/// Trim nested `comments` / `comments_active` and `files` on an item when they overflow 8 KB.
pub(super) fn trim_nested(mut item: Value, c_start: usize) -> Value {
    if wire_fits(&item) {
        return item;
    }
    for key in ["comments", "comments_active"] {
        if let Some(arr) = item[key]["items"].as_array().cloned()
            && !arr.is_empty()
        {
            let total = item[key]["total"].clone();
            let sub = pack_array(json!({"items": arr, "total": total}), "items", |i| {
                (c_start + i + 1).to_string()
            });
            item[key] = sub;
        }
    }
    if !wire_fits(&item) && item["files"].is_array() {
        let ids: Vec<String> = item["files"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| f["id"].as_str().unwrap_or_default().to_owned())
            .collect();
        item = pack_array(item, "files", |i| ids[i].clone());
    }
    item
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pack_many(
    slice: &[&str],
    start: usize,
    found: Vec<(String, Value)>,
    archived: Vec<String>,
    missing: Vec<String>,
    fields: Option<&[String]>,
    size: usize,
) -> anyhow::Result<Value> {
    let mut found_it = found.into_iter().peekable();
    let (mut items, mut item_pos) = (Vec::new(), Vec::new());
    let (mut arch_pos, mut miss_pos) = (Vec::new(), Vec::new());
    for (rel, &asked) in slice.iter().enumerate() {
        let orig = start + rel;
        if found_it.peek().is_some_and(|(k, _)| k == asked) {
            let (_, reply) = found_it.next().unwrap();
            let address = reply["address"].clone();
            let mut item = match fields {
                Some(fields) => {
                    let detail = match fields.iter().any(|f| detail_key(f)) {
                        true => Some(rc::detail_keys_sized(reply.clone(), asked, (None, size))?),
                        false => None,
                    };
                    trim_nested(rc::object_fields(&reply, detail.as_ref(), fields), 0)
                }
                None => super::single::card(rc::detail(reply, asked, None)?, None)?,
            };
            item["address"] = address;
            items.push(item);
            item_pos.push(orig);
        } else if archived.iter().any(|k| k == asked) {
            arch_pos.push((orig, asked.to_owned()));
        } else if missing.iter().any(|k| k == asked) {
            miss_pos.push((orig, asked.to_owned()));
        }
    }
    let total_end = start + slice.len();
    let build = |kept: usize, upto: usize| {
        let mut out = json!({"items": items[..kept].to_vec()});
        let arch: Vec<&str> = arch_pos
            .iter()
            .filter(|(p, _)| *p < upto)
            .map(|(_, s)| s.as_str())
            .collect();
        let miss: Vec<&str> = miss_pos
            .iter()
            .filter(|(p, _)| *p < upto)
            .map(|(_, s)| s.as_str())
            .collect();
        if !arch.is_empty() {
            out["archived"] = json!(arch);
        }
        if !miss.is_empty() {
            out["missing"] = json!(miss);
        }
        if upto < total_end {
            out["next_cursor"] = json!(upto.to_string());
        }
        out
    };
    let full = build(items.len(), total_end);
    if wire_fits(&full) || items.is_empty() || !wire_fits(&build(1, item_pos[0] + 1)) {
        return Ok(full);
    }
    let mut best = 1usize;
    for k in 2..=items.len() {
        let upto = if k == items.len() {
            total_end
        } else {
            item_pos[k - 1] + 1
        };
        if wire_fits(&build(k, upto)) {
            best = k;
        } else {
            break;
        }
    }
    let upto = if best == items.len() {
        total_end
    } else {
        item_pos[best - 1] + 1
    };
    Ok(build(best, upto))
}
