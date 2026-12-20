//! The search query. Full-text and vector candidates come from the current documents of the
//! workspaces in scope, and with all_versions also from each object revision. Reciprocal
//! rank with the constant 60 fuses them. An exact item ID, address or generated 8-character
//! local ID gives only its matches, and a match of that form sends no provider request.
//! A candidate key is (workspace, kind, id, revision), where revision -1 is the current
//! document. A revision row that the current document already covers is not a candidate.
use super::*;
use crate::embeddings::{self, Embedder};
use std::collections::BTreeMap;

/// The scope of a search. Both flags are false by default. `offset` skips that many ranked
/// results, so a cursor continues the same ranking. `lean` is the MCP read (ac:5za7xuyp): it
/// counts no index rows, cuts each excerpt at 200 characters and gives the status tone.
#[derive(Clone, Copy, Debug, Default)]
pub struct Flags {
    pub all_versions: bool,
    pub all_workspaces: bool,
    pub offset: usize,
    pub lean: bool,
}

pub async fn find(
    pool: &Pool,
    actor: &str,
    workspace: &str,
    query: &str,
    kind: Option<&str>,
    limit: i64,
    embedder: Option<&Embedder>,
) -> Result<Value> {
    let filter = crate::node_filter::NodeFilter {
        kinds: kind.map(|k| vec![k.to_owned()]),
        ..Default::default()
    };
    find_with(
        pool,
        actor,
        workspace,
        query,
        &filter,
        limit,
        embedder,
        Flags::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn find_with(
    pool: &Pool,
    actor: &str,
    workspace: &str,
    query: &str,
    filter: &crate::node_filter::NodeFilter,
    limit: i64,
    embedder: Option<&Embedder>,
    flags: Flags,
) -> Result<Value> {
    check(query, limit)?;
    // Authorization precedes any query embedding or provider traffic.
    let home = readable(pool, workspace, Some(actor)).await?;
    let scope = scope(pool, actor, home, flags.all_workspaces).await?;
    let words = (query, Within::Filter(filter), limit, flags);
    rank(pool, Some(actor), &scope, words, embedder).await
}

/// The workspaces of a search: `home` first, and with `all` each other workspace that the
/// actor can read, with its search rows brought up to its journal.
async fn scope(pool: &Pool, actor: &str, home: String, all: bool) -> Result<Vec<String>> {
    let mut scope = vec![home];
    if all {
        let listed = super::list(pool, actor).await?;
        for item in listed.as_array().into_iter().flatten() {
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            if let Ok(other) = readable(pool, id, Some(actor)).await
                && !scope.contains(&other)
            {
                scope.push(other);
            }
        }
    }
    Ok(scope)
}

/// The search of a read key: no actor, and only the addresses of `within` are candidates. It
/// gives the addresses of at most `limit` results in the ranking of find_with. It skips the
/// access check, so only the crate calls it.
pub(crate) async fn find_within(
    pool: &Pool,
    workspace: &str,
    query: &str,
    within: &[String],
    limit: i64,
    embedder: Option<&Embedder>,
) -> Result<Vec<String>> {
    check(query, limit)?;
    let home = readable(pool, workspace, None).await?;
    let flags = Flags {
        lean: true,
        ..Flags::default()
    };
    let words = (query, Within::Addresses(within), limit, flags);
    let reply = rank(pool, None, &[home], words, embedder).await?;
    let items = reply["items"].as_array().into_iter().flatten();
    let address = |i: &Value| Some(format!("{}:{}", i["kind"].as_str()?, i["id"].as_str()?));
    Ok(items.filter_map(address).collect())
}

/// Refuse an empty query, a query over 2000 characters and a limit outside 1 to 50.
fn check(query: &str, limit: i64) -> Result<()> {
    ensure!(
        !query.trim().is_empty() && query.chars().count() <= 2000,
        "query must contain 1–2000 characters"
    );
    ensure!((1..=50).contains(&limit), "limit must be 1–50");
    Ok(())
}

/// The candidates of a search: the node filters of a read, or a fixed set of addresses.
#[derive(Clone, Copy)]
pub(super) enum Within<'a> {
    Filter(&'a crate::node_filter::NodeFilter),
    Addresses(&'a [String]),
}

/// Maximum wait for query embedding (slot and HTTP) before falling back to word search.
pub const QUERY_EMBED_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1000);

/// The ranked reply of one search in `scope`. Without an actor the caller checked the access.
async fn rank(
    pool: &Pool,
    actor: Option<&str>,
    scope: &[String],
    words: (&str, Within<'_>, i64, Flags),
    embedder: Option<&Embedder>,
) -> Result<Value> {
    let query = words.0;
    // A query in the form of an ID or an address reads its exact matches first: a match
    // answers with no provider request.
    if exact_form(query)
        && let Some(reply) = answer(pool, actor, scope, words, None, "exact_match", 0).await?
    {
        return Ok(reply);
    }
    let prompt = format!(
        "Instruct: Given a product question, retrieve product requirements and acceptance criteria that answer it.\nQuery: {query}"
    );
    let t_embed = std::time::Instant::now();
    let (vector, semantic) = match embedder {
        Some(embedder) => match embedder.embed_query(&prompt, QUERY_EMBED_TIMEOUT).await? {
            Some(v) => (Some(embeddings::literal(&v)?), "ready"),
            None => (None, "unavailable"),
        },
        None => (None, "not_configured"),
    };
    let embed_ms = t_embed.elapsed().as_millis();
    let reply = answer(pool, actor, scope, words, vector, semantic, embed_ms).await?;
    reply.context("a search without the exact form always answers")
}

/// The query may be an address, a generated 8-character local ID or a public item ID.
fn exact_form(query: &str) -> bool {
    let local = query.len() == 8
        && query
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    !query.contains(char::is_whitespace) && (local || query.contains([':', '-']))
}

#[path = "search_answer.rs"]
mod reply;
use reply::answer;
#[path = "search_candidates.rs"]
mod candidates;
#[path = "search_read.rs"]
mod read_state;
#[path = "search_similar.rs"]
mod similar_search;
pub use read_state::build_now;
use read_state::readable;
pub use similar_search::{score, similar};
#[path = "search_excerpt.rs"]
mod excerpt_text;
use excerpt_text::{EXCERPT, LEAN_EXCERPT, excerpt};
