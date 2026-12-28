//! The HTTP server: configuration and the router.
use super::*;

pub async fn serve(pool: Pool, host: &str, port: u16) -> Result<()> {
    let path = std::env::var("JOPPA_TOKENS_FILE").map_err(|_| {
        anyhow::anyhow!(
            "set JOPPA_TOKENS_FILE to a private JSON file mapping bearer tokens to actor IDs"
        )
    })?;
    let identities: BTreeMap<String, String> =
        serde_json::from_str(&std::fs::read_to_string(path)?)?;
    ensure!(!identities.is_empty(), "identity file is empty");
    for (token, actor) in &identities {
        ensure!(token.len() >= 24, "tokens must have at least 24 characters");
        // A read or write key never names an actor in the private token file.
        for prefix in [
            joppa::data_request::KEY_PREFIX,
            joppa::write_key::KEY_PREFIX,
        ] {
            ensure!(
                !token.starts_with(prefix),
                "a token must not start with {prefix}"
            );
        }
        joppa::commands::identifier(actor)?;
    }
    let login = web_auth::Login::from_env()?;
    for identity in login.users.values() {
        ensure!(
            identities.values().any(|a| a == identity),
            "login identity needs a configured API actor"
        );
    }
    let oauth_origin = login.public_origin()?;
    // The upload links of joppa_attach name this origin.
    joppa::public_origin::configure(oauth_origin.clone());
    // Search is always hybrid: without the provider key the server does not start.
    let embedder = joppa::embeddings::Embedder::from_env()?;
    // The status projection of an older code version catches up after the start.
    tokio::spawn(joppa::store::status_projection_loop(pool.clone()));
    // The expired manual checks turn blue at the start and every 600 seconds.
    tokio::spawn(joppa::store::manual_check_loop(pool.clone()));
    tokio::spawn(joppa::store::search_indexer::run(
        pool.clone(),
        embedder.clone(),
    ));
    let embedder = Some(embedder);
    // Attachments live in Spaces: without its variables the server does not start.
    joppa::spaces::configure(joppa::spaces::Spaces::from_env()?)?;
    let state = App {
        pool,
        identities: Arc::new(identities),
        login,
        oauth_origin,
        embedder,
    };
    let app = Router::new()
        .merge(oauth::routes())
        .merge(mcp::routes())
        .route("/", get(public_page))
        .route(
            "/social-preview.png",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/png")],
                    include_bytes!("social-preview.png").as_slice(),
                )
            }),
        )
        .route(
            "/favicon.svg",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/svg+xml")],
                    include_str!("favicon.svg"),
                )
            }),
        )
        .route(
            "/vendor/markdown.js",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
                        (header::CACHE_CONTROL, "public, max-age=86400"),
                    ],
                    concat!(
                        include_str!("vendor/marked.umd.js"),
                        "\n",
                        include_str!("vendor/purify.min.js")
                    ),
                )
            }),
        )
        .route("/board/{name}", get(board_module))
        .route("/tree", get(tree_page))
        .route("/guide", get(guide_page))
        .route("/health", get(health))
        .route("/auth/login", post(login_user))
        .route("/auth/poll", post(poll_login))
        .route("/auth/google/callback", get(google_callback))
        .route("/auth/logout", post(logout))
        .route("/api/me", get(me))
        .route("/settings", get(settings_page))
        .route("/api/workspaces", get(list_route).post(create_workspace))
        .route(
            "/api/email-grants",
            get(list_email_grants).post(grant_email_role),
        )
        .route("/api/access", get(list_owned_access))
        .route("/api/access/remove", post(remove_access))
        .route("/api/access/role", post(change_role))
        .route(
            "/api/domain-grants",
            get(list_domain_grants).post(grant_domain),
        )
        .route("/api/workspaces/{workspace}", get(read))
        .route("/api/workspaces/{workspace}/rename", post(rename_workspace))
        .route("/api/workspaces/{workspace}/hide", post(hide_workspace))
        .route("/api/workspaces/{workspace}/delete", post(delete_workspace))
        .route(
            "/api/workspaces/{workspace}/read-key",
            get(read_key).post(create_read_key),
        )
        .route(
            "/api/workspaces/{workspace}/read-key/revoke",
            post(revoke_read_key),
        )
        .route(
            "/api/workspaces/{workspace}/write-key",
            get(write_key).post(create_write_key),
        )
        .route(
            "/api/workspaces/{workspace}/write-key/revoke",
            post(revoke_write_key),
        )
        .route("/api/data", post(data))
        .route(
            "/api/write",
            post(write_route).layer(axum::extract::DefaultBodyLimit::max(
                joppa::spaces::REQUEST_MAX,
            )),
        )
        .route(
            "/api/workspaces/{workspace}/references",
            get(workspace_references),
        )
        .route("/api/workspaces/{workspace}/board", get(board))
        .route("/api/workspaces/{workspace}/objects", get(objects))
        .route("/api/workspaces/{workspace}/search", get(search))
        .route("/api/workspaces/{workspace}/history", get(history))
        .route("/api/workspaces/{workspace}/tree", get(tree_schema))
        .route("/api/workspaces/{workspace}/commands", post(command))
        .route("/api/workspaces/{workspace}/batch", post(batch))
        .route("/api/workspaces/{workspace}/order", post(reorder))
        .route("/api/workspaces/{workspace}/dependencies", post(dependency))
        // The axum default is 2 MB. The upload checks the 50 MiB limit itself.
        .route(
            "/api/workspaces/{workspace}/blobs",
            post(upload).layer(axum::extract::DefaultBodyLimit::max(
                joppa::spaces::REQUEST_MAX,
            )),
        )
        .route("/api/workspaces/{workspace}/blobs/{hash}", get(download))
        // The signed link is the credential. The route counts the 50 MiB itself, after the
        // checks of the link and the access.
        .route(
            "/api/uploads/{token}",
            axum::routing::put(put_upload).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .with_state(state)
        .layer(axum::middleware::from_fn(no_store));
    let listener = tokio::net::TcpListener::bind((host, port)).await?;
    eprintln!("joppa: http://{host}:{port}");
    axum::serve(listener, app).await?;
    Ok(())
}
