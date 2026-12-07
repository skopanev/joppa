mod common;
use anyhow::Result;
use axum::{Json, Router, extract::State, routing::post};
use joppa::{embeddings::Embedder, store};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::Notify;

/// A search after the rows of the earlier writes: a search read builds no row
/// (requirement:hybrid-search), so the test builds them first.
async fn find(
    pool: &deadpool_postgres::Pool,
    actor: &str,
    ws: &str,
    query: &str,
    kind: Option<&str>,
    limit: i64,
    embedder: Option<&Embedder>,
) -> Result<Value> {
    store::search::build_now(pool, ws).await?;
    store::search::find(pool, actor, ws, query, kind, limit, embedder).await
}

include!("search/part01.rs");
include!("search/part02.rs");
include!("search/part02b.rs");
