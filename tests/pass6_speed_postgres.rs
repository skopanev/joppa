//! Postgres integration tests for Pass 6 search overlap, LRU query cache, and narrow pending builds.
#[path = "pass6_speed_postgres/part01.rs"]
mod part01;
#[path = "pass6_speed_postgres/part02.rs"]
mod part02;
#[path = "common/pg_plan.rs"]
mod pg_plan;
#[path = "common/search_world.rs"]
mod world;

use anyhow::{Result, ensure};
use joppa::embeddings::{Embedder, PROFILE};
use joppa::node_filter::NodeFilter;
use joppa::store;
use joppa::store::search::Flags;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Instant;

pub(crate) async fn set_unit_vector(
    pool: &pg_plan::Pool,
    ws: &str,
    kind: &str,
    id: &str,
    dim: usize,
) -> Result<()> {
    let mut vec = vec![0.0_f32; 1024];
    vec[dim] = 1.0;
    let lit = serde_json::to_string(&vec)?;
    pool.get()
        .await?
        .execute(
            "UPDATE joppa.search_documents SET embedding=$4::text::vector, embedding_profile=$5 WHERE workspace=$1 AND kind=$2 AND local_id=$3",
            &[&ws, &kind, &id, &lit, &PROFILE],
        )
        .await?;
    Ok(())
}

pub(crate) fn item_keys(reply: &Value) -> Vec<(String, String, i64)> {
    reply["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            (
                i["kind"].as_str().unwrap_or_default().to_owned(),
                i["id"].as_str().unwrap_or_default().to_owned(),
                i["revision"].as_i64().unwrap_or(-1),
            )
        })
        .collect()
}

pub(crate) async fn save_domain(
    pool: &pg_plan::Pool,
    ws: &str,
    req: &str,
    id: &str,
    title: &str,
    body: &str,
) -> Result<()> {
    let op = json!({
        "op": "save_object",
        "kind": "domain",
        "id": id,
        "revision": 0,
        "parent": null,
        "data": {"title": title, "owner": "owner", "body": body},
        "reason": "Seed"
    });
    store::execute_input(pool, ws, "owner", req, &op).await?;
    Ok(())
}

// ac:kvw67swp
#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pgvector"]
async fn embed_overlaps_db_and_reuses_query_cache() -> Result<()> {
    let pool = pg_plan::db().await?;
    let ws = pg_plan::workspace(&pool, "pass6-overlap").await?;
    save_domain(
        &pool,
        &ws,
        "s-plans",
        "plans",
        "Renewal of a paid plan",
        "Paid subscription rules",
    )
    .await?;
    save_domain(
        &pool,
        &ws,
        "s-word",
        "word",
        "Passkey overlapword guide",
        "Passkey sign in overlapword",
    )
    .await?;
    store::search::build_now(&pool, &ws).await?;
    set_unit_vector(&pool, &ws, "domain", "plans", 4).await?;
    set_unit_vector(&pool, &ws, "domain", "word", 0).await?;

    // Seed 25k revision rows so all_versions word search takes measurable DB time.
    let conn = pool.get().await?;
    conn.execute(
        "INSERT INTO joppa.search_revisions(workspace,address,kind,local_id,revision,title,content,content_hash)
         SELECT $1, 'domain:rev' || (g % 500), 'domain', 'rev' || (g % 500), (g / 500) + 10,
                'History ' || g, 'overlapword repeated history payload ' || repeat('term ', 15) || g,
                md5($1 || ':' || g)
         FROM generate_series(1, 25000) g",
        &[&ws],
    )
    .await?;
    conn.batch_execute("ANALYZE joppa.search_revisions, joppa.search_documents")
        .await?;

    let (fake, endpoint) = world::provider().await?;
    let embedder = Embedder::new("test-key".into(), endpoint)?;
    let filter = NodeFilter::default();
    let all_flags = Flags {
        all_versions: true,
        ..Flags::default()
    };

    // Warm up query plan, then time DB-only all_versions search.
    let _ = store::search::find_with(
        &pool,
        "bot",
        &ws,
        "overlapword",
        &filter,
        10,
        None,
        all_flags,
    )
    .await?;
    let t_db = Instant::now();
    let _ = store::search::find_with(
        &pool,
        "bot",
        &ws,
        "overlapword",
        &filter,
        10,
        None,
        all_flags,
    )
    .await?;
    let db_ms = t_db.elapsed().as_millis();

    // Run hybrid search with 350ms provider delay on the same query: overlap stays below db_ms + delay.
    let delay_ms = 350u64;
    fake.delay_ms.store(delay_ms, Ordering::SeqCst);
    let t_par = Instant::now();
    let first = store::search::find_with(
        &pool,
        "bot",
        &ws,
        "overlapword",
        &filter,
        10,
        Some(&embedder),
        all_flags,
    )
    .await?;
    let par_ms = t_par.elapsed().as_millis();
    ensure!(
        first["mode"] == "hybrid" && first["semantic_status"] == "ready",
        "{first}"
    );
    ensure!(
        item_keys(&first).iter().any(|(_, id, _)| id == "plans"),
        "hybrid search missed vector match plans: {first}"
    );
    println!("pass6 overlap: db_ms={db_ms} delay_ms={delay_ms} par_ms={par_ms}");
    if db_ms >= 80 {
        ensure!(
            par_ms < db_ms + u128::from(delay_ms) - 40,
            "expected overlap: par_ms={par_ms} >= db_ms({db_ms}) + delay({delay_ms}) - 40"
        );
    }

    // Repeated prompt hits QueryCache with 0 provider calls and returns identical items.
    let calls_before = fake.calls.load(Ordering::SeqCst);
    let second = store::search::find_with(
        &pool,
        "bot",
        &ws,
        "overlapword",
        &filter,
        10,
        Some(&embedder),
        all_flags,
    )
    .await?;
    ensure!(
        fake.calls.load(Ordering::SeqCst) == calls_before,
        "repeated prompt must hit query cache with 0 provider calls"
    );
    ensure!(
        item_keys(&first) == item_keys(&second) && first["total"] == second["total"],
        "cached reply differed"
    );
    Ok(())
}
