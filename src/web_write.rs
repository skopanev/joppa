//! `POST /api/write`: the direct HTTP route of a workspace write key (`jpt_<64hex>`).
//! It authenticates only with `Authorization: Bearer jpt_<64hex>`, scopes every action to the
//! workspace of the key, records up to 10000 test results in one call when `test_results.key_write`
//! is `true`, updates `key_write: true` fields on present objects, or reads scoped workspace data.
use super::*;
use axum::response::{IntoResponse, Response};
use joppa::data_request::{Refusal, Request as DataRequest};

fn reply(status: StatusCode, error: impl std::fmt::Display) -> Response {
    (status, Json(json!({"error": error.to_string()}))).into_response()
}

async fn write_identity(
    app: &App,
    headers: &HeaderMap,
) -> std::result::Result<(String, String), Response> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|t| joppa::write_key::is_write_key(t));
    let refused = || {
        reply(
            StatusCode::UNAUTHORIZED,
            "a valid workspace write key is required",
        )
    };
    let token = token.ok_or_else(refused)?;
    let digest = joppa::digest_hex::sha256_hex(token);
    match store::write_key_identity(&app.pool, &digest).await {
        Ok(Some(found)) => Ok(found),
        Ok(None) => Err(refused()),
        Err(e) => Err(failure(e).into_response()),
    }
}

async fn check_workspace_match(
    pool: &Pool,
    key_workspace: &str,
    requested: Option<&Value>,
) -> std::result::Result<(), Response> {
    let Some(val) = requested.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let Some(sent) = val.as_str() else {
        return Err(reply(StatusCode::BAD_REQUEST, "workspace must be a string"));
    };
    if sent.is_empty() || sent == key_workspace {
        return Ok(());
    }
    match store::public_id(pool, key_workspace).await {
        Ok(public) if public == sent => Ok(()),
        Ok(_) => Err(reply(
            StatusCode::FORBIDDEN,
            "a workspace write key accesses only its own workspace",
        )),
        Err(e) => Err(failure(e).into_response()),
    }
}

fn map_write_error(e: anyhow::Error) -> Response {
    if e.chain()
        .any(|c| c.downcast_ref::<tokio_postgres::Error>().is_some())
    {
        return failure(e).into_response();
    }
    if e.is::<store::AccessDenied>() || e.is::<store::ReadOnly>() {
        return reply(StatusCode::FORBIDDEN, format!("{e:#}"));
    }
    reply(StatusCode::BAD_REQUEST, format!("{e:#}"))
}

pub(super) async fn write_route(
    State(app): State<App>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (key_workspace, actor) = match write_identity(&app, &headers).await {
        Ok(found) => found,
        Err(refusal) => return refusal,
    };
    let mut payload: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => v,
        Ok(_) => {
            return reply(
                StatusCode::BAD_REQUEST,
                "request body must be a JSON object",
            );
        }
        Err(e) => return reply(StatusCode::BAD_REQUEST, e),
    };
    let header_alias = headers
        .get(joppa::actor_alias::HEADER)
        .and_then(|v| v.to_str().ok());
    let alias = match joppa::actor_alias::take(&mut payload, header_alias) {
        Ok(alias) => alias,
        Err(e) => return reply(StatusCode::BAD_REQUEST, e),
    };
    if let Err(refusal) =
        check_workspace_match(&app.pool, &key_workspace, payload.get("workspace")).await
    {
        return refusal;
    }
    let has_results = payload.get("results").is_some();
    let has_ops = payload.get("operations").is_some();
    let has_cmd = payload.get("command").is_some();
    let has_read = payload.get("read").is_some();
    let modes = u8::from(has_results) + u8::from(has_ops) + u8::from(has_cmd) + u8::from(has_read);
    if modes != 1 {
        return reply(
            StatusCode::BAD_REQUEST,
            "supply exactly one of results, command, operations or read",
        );
    }
    let work = async {
        if has_read {
            let map = payload.as_object().unwrap();
            if map.keys().any(|k| k != "read" && k != "workspace") {
                return reply(StatusCode::BAD_REQUEST, "unexpected keys alongside read");
            }
            let req: DataRequest = match serde_json::from_value(payload["read"].clone()) {
                Ok(req) => req,
                Err(e) => return reply(StatusCode::BAD_REQUEST, e),
            };
            return match store::read_data(&app.pool, &key_workspace, req, app.embedder.as_ref())
                .await
            {
                Ok(text) => ([(header::CONTENT_TYPE, "application/json")], text).into_response(),
                Err(e) => match e.downcast_ref::<Refusal>() {
                    Some(r) => reply(
                        StatusCode::from_u16(r.status).unwrap_or(StatusCode::BAD_REQUEST),
                        r,
                    ),
                    None => failure(e).into_response(),
                },
            };
        }
        if has_results {
            return match store::record_results_bulk(&app.pool, &key_workspace, &actor, &payload)
                .await
            {
                Ok(val) => Json(val).into_response(),
                Err(e) => map_write_error(e),
            };
        }
        execute_key_write(&app.pool, &key_workspace, &actor, &payload, has_ops).await
    };
    joppa::write_key::scope(
        Some(key_workspace.clone()),
        joppa::actor_alias::scope(alias, work),
    )
    .await
}

async fn execute_key_write(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    payload: &Value,
    batch: bool,
) -> Response {
    let map = payload.as_object().unwrap();
    let allowed: &[&str] = if batch {
        &["workspace", "request_id", "defaults", "operations"]
    } else {
        &["workspace", "request_id", "command"]
    };
    if let Some(bad) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        return reply(StatusCode::BAD_REQUEST, format!("unknown field `{bad}`"));
    }
    let Some(request_id) = payload["request_id"].as_str() else {
        return reply(StatusCode::BAD_REQUEST, "missing string field request_id");
    };
    let ops: Vec<store::BatchOperation> = if batch {
        let mut raw_ops = payload["operations"].clone();
        let Some(len) = raw_ops.as_array().map(Vec::len) else {
            return reply(StatusCode::BAD_REQUEST, "operations must be a JSON array");
        };
        if !(1..=100).contains(&len) {
            return reply(
                StatusCode::BAD_REQUEST,
                "operations requires 1 to 100 items",
            );
        }
        if let Err(e) = joppa::batch_defaults::apply(&payload["defaults"], &mut raw_ops) {
            return reply(StatusCode::BAD_REQUEST, e);
        }
        match serde_json::from_value(raw_ops) {
            Ok(ops) => ops,
            Err(e) => return reply(StatusCode::BAD_REQUEST, e),
        }
    } else {
        vec![store::BatchOperation {
            reference: None,
            command: payload["command"].clone(),
        }]
    };
    match store::execute_mcp(pool, workspace, actor, request_id, &ops, batch).await {
        Ok(val) => Json(val).into_response(),
        Err(e) => map_write_error(e),
    }
}
