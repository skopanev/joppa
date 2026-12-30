use crate::web_auth;
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Html,
    routing::{get, post},
};
use deadpool_postgres::Pool;
use joppa::{commands::Command, sessions, store};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
#[path = "mcp_http.rs"]
mod mcp;
#[path = "mcp_oauth.rs"]
mod oauth;

#[derive(Clone)]
struct App {
    pool: Pool,
    identities: Arc<BTreeMap<String, String>>,
    login: web_auth::Login,
    oauth_origin: Option<String>,
    embedder: Option<joppa::embeddings::Embedder>,
}
type ApiResult = std::result::Result<Json<Value>, (StatusCode, Json<Value>)>;
/// A request that takes this many milliseconds or more writes one line to the log.
pub(crate) const SLOW_REQUEST_MS: u128 = 500;

/// Redact single-use signed upload tokens before writing request paths to server logs.
fn log_path(path: &str) -> std::borrow::Cow<'_, str> {
    if path.starts_with("/api/uploads/") {
        std::borrow::Cow::Borrowed("/api/uploads/<redacted>")
    } else {
        std::borrow::Cow::Borrowed(path)
    }
}

async fn no_store(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    // The path has no query, so the log holds no token and no search text. The MCP route
    // writes its own line with the tool and the workspace.
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let start = std::time::Instant::now();
    let mut response = next.run(request).await;
    let ms = start.elapsed().as_millis();
    if path != "/mcp" {
        let status = response.status().as_u16();
        let logged = log_path(&path);
        if status >= 400 {
            eprintln!("joppa: http error method={method} path={logged} status={status} ms={ms}");
        } else if ms >= SLOW_REQUEST_MS {
            eprintln!("joppa: slow http method={method} path={logged} status={status} ms={ms}");
        }
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    request_id: String,
    command: Value,
}
/// The actor of a request: a private service credential or a browser session. The browser
/// write restriction is require_write_credential.
async fn authenticate(
    app: &App,
    headers: &HeaderMap,
) -> std::result::Result<String, (StatusCode, Json<Value>)> {
    let actor = if headers.contains_key(header::AUTHORIZATION) {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "));
        token.and_then(|t| app.identities.get(t)).cloned()
    } else if let Some(token) = web_auth::cookie(headers, "joppa_session") {
        let session = sessions::actor(&app.pool, token).await.map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error":"Could not check your session. Please retry."})),
            )
        })?;
        // A grant made after sign-in takes effect on the next page load, without a new sign-in.
        // A domain grant needs the hd of this session's own sign-in.
        if let Some((actor, hd)) = &session {
            let configured = app.login.users.iter().find(|(_, id)| *id == actor);
            let configured = configured.map(|(email, _)| email.as_str());
            // A grant fault answers a fixed error; the server log keeps the cause.
            store::enroll_granted(&app.pool, actor, configured, hd.as_deref())
                .await
                .map_err(|e| {
                    if e.is::<store::AccessDenied>() {
                        return failure(e);
                    }
                    eprintln!("joppa: sign-in grants failed: {e:#}");
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"error":"sign-in grants are not available, try again"})),
                    )
                })?;
        }
        session.map(|(actor, _)| actor)
    } else {
        None
    };
    actor.ok_or((
        StatusCode::UNAUTHORIZED,
        Json(json!({"error":"Please sign in to continue"})),
    ))
}
fn result(value: Result<Value>) -> ApiResult {
    value.map(Json).map_err(failure)
}
fn failure(e: anyhow::Error) -> (StatusCode, Json<Value>) {
    // A database fault stays in the server log; the browser gets no database text.
    if e.chain()
        .any(|cause| cause.downcast_ref::<tokio_postgres::Error>().is_some())
    {
        eprintln!("joppa: request failed: {e:#}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"The server could not complete the request. Try again later."})),
        );
    }
    (
        if e.is::<store::AccessDenied>() {
            StatusCode::NOT_FOUND
        } else if e.is::<store::ReadOnly>() {
            StatusCode::FORBIDDEN
        } else if e.is::<joppa::commands::ClientField>() || e.is::<joppa::objects::RequiredField>()
        {
            StatusCode::UNPROCESSABLE_ENTITY
        } else if e
            .chain()
            .any(|cause| cause.downcast_ref::<serde_json::Error>().is_some())
        {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::CONFLICT
        },
        Json(json!({"error":format!("{e:#}")})),
    )
}
/// A write route refuses a Read-only member first, then a browser session.
async fn require_write(
    app: &App,
    headers: &HeaderMap,
    workspace: &str,
) -> std::result::Result<(), (StatusCode, Json<Value>)> {
    if let Ok(actor) = authenticate(app, headers).await {
        store::check_writer(&app.pool, workspace, &actor)
            .await
            .map_err(failure)?;
    }
    require_write_credential(headers)
}
/// Browser sessions can read product data; writes require service credentials.
fn require_write_credential(
    headers: &HeaderMap,
) -> std::result::Result<(), (StatusCode, Json<Value>)> {
    if !headers.contains_key(header::AUTHORIZATION) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error":"The portal is read-only. Use Joppa MCP to make changes."})),
        ));
    }
    Ok(())
}

#[path = "web_files.rs"]
mod files;
use files::*;
#[path = "web_uploads.rs"]
mod uploads;
use uploads::*;
#[path = "web_workspaces.rs"]
mod workspaces;
use workspaces::*;
#[path = "web_roles.rs"]
mod roles;
use roles::*;
#[path = "web_reads.rs"]
mod reads;
use reads::*;
#[path = "web_search.rs"]
mod search_route;
use search_route::*;
#[path = "web_commands.rs"]
mod commands;
use commands::*;
#[path = "web_login.rs"]
mod login;
use login::*;
#[path = "web_read_keys.rs"]
mod read_keys;
use read_keys::*;
#[path = "web_data.rs"]
mod data_route;
use data_route::*;
#[path = "web_write.rs"]
mod write_api;
use write_api::*;
#[path = "web_server.rs"]
mod server;
pub use server::serve;
#[path = "web_board.rs"]
mod board_script;
use board_script::*;
#[path = "web_pages.rs"]
mod pages;
use pages::*;

#[cfg(test)]
#[path = "web_tests.rs"]
mod tests;
