//! Write routes: commands, batches, dependencies and the tree order.
use super::*;

fn unprocessable(error: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": error.to_string()})),
    )
}

fn take_alias(
    body: &mut Value,
    headers: &HeaderMap,
) -> std::result::Result<Option<String>, (StatusCode, Json<Value>)> {
    let header_alias = headers
        .get(joppa::actor_alias::HEADER)
        .and_then(|v| v.to_str().ok());
    joppa::actor_alias::take(body, header_alias).map_err(unprocessable)
}

pub(super) async fn command(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(mut request): Json<Value>,
) -> ApiResult {
    require_write(&app, &headers, &workspace).await?;
    let actor = authenticate(&app, &headers).await?;
    let alias = take_alias(&mut request, &headers)?;
    if let Err(error) = joppa::commands::reject_actor_field(&request)
        .and_then(|()| joppa::commands::reject_actor_field(&request["command"]))
    {
        return result(Err(error));
    }
    let request: Request = serde_json::from_value(request).map_err(unprocessable)?;
    let work = store::execute_remote_input(
        &app.pool,
        &workspace,
        &actor,
        &request.request_id,
        &request.command,
    );
    result(joppa::actor_alias::scope(alias, work).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchRequest {
    request_id: String,
    #[serde(default)]
    defaults: Value,
    operations: Value,
}

/// Atomic batch of 1 to 100 operations with `$ref`, optional `defaults`, `request_id` receipt,
/// and optional `alias` / `X-Joppa-Alias`.
pub(super) async fn batch(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(mut request): Json<Value>,
) -> ApiResult {
    require_write(&app, &headers, &workspace).await?;
    let actor = authenticate(&app, &headers).await?;
    let alias = take_alias(&mut request, &headers)?;
    if let Err(error) = joppa::commands::reject_actor_field(&request) {
        return result(Err(error));
    }
    if let Some(ops) = request["operations"].as_array() {
        for op in ops {
            if let Err(error) = joppa::commands::reject_actor_field(op)
                .and_then(|()| joppa::commands::reject_actor_field(&op["command"]))
            {
                return result(Err(error));
            }
        }
    }
    let mut parsed: BatchRequest = serde_json::from_value(request).map_err(unprocessable)?;
    let Some(len) = parsed.operations.as_array().map(Vec::len) else {
        return Err(unprocessable("operations must be a JSON array"));
    };
    if !(1..=100).contains(&len) {
        return Err(unprocessable("operations requires 1 to 100 items"));
    }
    joppa::batch_defaults::apply(&parsed.defaults, &mut parsed.operations)
        .map_err(unprocessable)?;
    let operations: Vec<store::BatchOperation> =
        serde_json::from_value(parsed.operations).map_err(unprocessable)?;
    let work = store::execute_remote_batch(
        &app.pool,
        &workspace,
        &actor,
        &parsed.request_id,
        &operations,
    );
    result(joppa::actor_alias::scope(alias, work).await)
}
/// The board is read-only, and dependency changes go through Joppa MCP. A Read-only member gets
/// the Read-only refusal.
pub(super) async fn dependency(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    if let Ok(actor) = authenticate(&app, &headers).await {
        store::check_writer(&app.pool, &workspace, &actor)
            .await
            .map_err(failure)?;
    }
    Err((
        StatusCode::FORBIDDEN,
        Json(json!({"error":"The portal is read-only. Use Joppa MCP to make changes."})),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OrderRequest {
    request_id: String,
    kind: String,
    parent: Option<String>,
    expected: Vec<String>,
    ids: Vec<String>,
}
pub(super) async fn reorder(
    State(app): State<App>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(request): Json<OrderRequest>,
) -> ApiResult {
    require_write(&app, &headers, &workspace).await?;
    let actor = authenticate(&app, &headers).await?;
    // Legacy integration endpoint; browser sessions cannot reorder the tree.
    web_auth::check_origin(&headers).map_err(auth_error)?;
    let command = Command::ReorderTree {
        kind: request.kind,
        parent: request.parent,
        expected: request.expected,
        ids: request.ids,
    };
    result(store::execute(&app.pool, &workspace, &actor, &request.request_id, &command).await)
}
