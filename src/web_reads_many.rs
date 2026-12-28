//! Part of `reads`: the object read of up to 100 addresses in one request, separated by
//! commas, as the address read of joppa_objects. Flow view reads the facts of its steps with
//! it. The reply gives `items` in the order of the request, each the list item of one object:
//! address, kind, title, signal, item_id and present. `fields` keeps the named keys.
use super::*;

/// The most addresses of one read.
const MOST: usize = 100;

/// The read of the address list `list`. It takes no other key than `fields` and `all_versions`.
pub(super) async fn read(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    list: &str,
    other: &[&str],
    fields: Option<&[String]>,
    all_versions: bool,
) -> Result<Value> {
    ensure!(
        other
            .iter()
            .all(|key| *key == "address" || *key == "all_versions"),
        "an address list takes only fields"
    );
    let raw: Vec<String> = list.split(',').map(|s| s.trim().to_owned()).collect();
    ensure!(
        raw.iter().all(|a| !a.is_empty()),
        "empty address in the address list"
    );
    ensure!(raw.len() <= MOST, "at most {MOST} addresses in one call");
    let resolved = store::resolve_or_keep(pool, workspace, actor, &raw).await?;
    let mut items = Vec::with_capacity(resolved.len());
    let (mut archived, mut missing) = (vec![], vec![]);
    for (asked, address) in raw.iter().zip(&resolved) {
        let scope = store::ObjectScope {
            address: Some(address),
            all_versions: true,
            ..Default::default()
        };
        let reply = match store::read_objects(pool, workspace, actor, &scope).await {
            Ok(reply) => reply,
            Err(e) if e.to_string().starts_with("unknown object:") => {
                missing.push(asked.clone());
                continue;
            }
            Err(e) => return Err(e),
        };
        let document = &reply["document"];
        if document["present"] == false && !all_versions {
            archived.push(reply["address"].as_str().unwrap_or(address).to_owned());
            continue;
        }
        let mut item = json!({"address": reply["address"], "kind": reply["kind"],
            "title": document["data"]["title"], "signal": reply["signal"],
            "item_id": reply["item_id"], "present": document["present"] != false,
            "parent_hash": reply["parent_hash"], "parent_hash_current": reply["parent_hash_current"],
            "parent_changed": reply["parent_changed"], "contract_hash": reply["contract_hash"],
            "blocked": reply["blocked"], "dependents": reply["dependents"]});
        if let Some(fields) = fields {
            let needs_detail = fields.iter().any(|f| {
                joppa::read_compact::DETAIL_FIELDS.contains(&joppa::read_compact::head(f))
            });
            let detail = match needs_detail {
                true => Some(joppa::read_compact::detail_keys(
                    reply.clone(),
                    asked,
                    None,
                )?),
                false => None,
            };
            let named = joppa::read_compact::object_fields(&reply, detail.as_ref(), fields);
            for field in fields {
                if item.get(field.as_str()).is_none() {
                    item[field.as_str()] = match field.as_str() {
                        "archived" => json!(document["present"] == false),
                        "data" => merged_data(&reply),
                        _ => named[field.as_str()].clone(),
                    };
                }
            }
            joppa::read_shapes::keep_fields(&mut item, fields);
        }
        items.push(item);
    }
    let mut out = json!({"items": items});
    if !archived.is_empty() {
        out["archived"] = json!(archived);
    }
    if !missing.is_empty() {
        out["missing"] = json!(missing);
    }
    Ok(out)
}

/// Authored document data merged with computed fields, matching HTTP object reads.
fn merged_data(reply: &Value) -> Value {
    let mut data = reply["document"]["data"].clone();
    if let (Some(target), Some(computed)) = (data.as_object_mut(), reply["computed"].as_object()) {
        for (key, value) in computed {
            target.insert(key.clone(), value.clone());
        }
    }
    data
}

#[derive(Deserialize)]
pub(in crate::web) struct HistoryQuery {
    limit: Option<i64>,
    cursor: Option<String>,
    open: Option<bool>,
    order: Option<String>,
    after: Option<i64>,
    by_alias: Option<String>,
    op: Option<String>,
    kind: Option<String>,
    target: Option<String>,
    under: Option<String>,
}

/// History: one entry for each journal event, open until a member marks it processed.
pub(in crate::web) async fn history(
    State(app): State<App>,
    Path(workspace): Path<String>,
    Query(q): Query<HistoryQuery>,
    headers: HeaderMap,
) -> ApiResult {
    let actor = authenticate(&app, &headers).await?;
    let limit = q.limit.unwrap_or(store::HISTORY_LIMIT);
    let args = serde_json::json!({
        "limit": limit, "cursor": q.cursor, "open": q.open, "order": q.order, "after": q.after,
        "by_alias": q.by_alias, "op": q.op, "kind": q.kind, "target": q.target, "under": q.under,
    });
    result(store::read_history(&app.pool, &workspace, &actor, &args).await)
}
