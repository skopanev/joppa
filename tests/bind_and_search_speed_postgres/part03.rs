use super::{db, exec, plan_lines, save, seed_bind_workspace};
use anyhow::{Context, Result, ensure};
use joppa::node_filter::NodeFilter;
use joppa::store::{self, search_query::Flags};
use serde_json::{Value, json};

async fn search_all(
    pool: &deadpool_postgres::Pool,
    ws: &str,
    q: &str,
    limit: i64,
    offset: usize,
) -> Result<Value> {
    let flags = Flags {
        all_versions: true,
        offset,
        ..Default::default()
    };
    store::search_query::find_with(
        pool,
        "bot",
        ws,
        q,
        &NodeFilter::default(),
        limit,
        None,
        flags,
    )
    .await
}

async fn stat_calls(conn: &deadpool_postgres::Object, pat: &str) -> Result<i64> {
    let sql = format!(
        "SELECT COALESCE(SUM(calls),0)::bigint FROM pg_stat_statements WHERE query LIKE '{pat}' AND query NOT LIKE '%pg_stat_statements%'"
    );
    Ok(conn.query_one(&sql, &[]).await?.get(0))
}

async fn show(conn: &deadpool_postgres::Object, setting: &str) -> Result<String> {
    Ok(conn
        .query_one(&format!("SHOW {setting}"), &[])
        .await?
        .get(0))
}

// ac:utgu7va6
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pg_stat_statements"]
async fn all_versions_uses_gin_scans_dedups_title_and_fts_and_keeps_local_settings() -> Result<()> {
    let pool = db().await?;
    let ws = format!("allv5-{}", uuid::Uuid::new_v4().simple());
    seed_bind_workspace(&pool, &ws).await?;

    // Live historical revision matching both FTS and title, plus archived historical revision.
    save(
        &pool,
        &ws,
        ("ac", "livehit", 0),
        Some("requirement:r1"),
        json!({"title":"Old uniquekeyword title","owner":"owner","body":"Details uniquekeyword"}),
    )
    .await?;
    save(
        &pool,
        &ws,
        ("ac", "livehit", 1),
        Some("requirement:r1"),
        json!({"title":"New current title","owner":"owner","body":"Updated"}),
    )
    .await?;
    save(
        &pool,
        &ws,
        ("ac", "archhit", 0),
        Some("requirement:r1"),
        json!({"title":"Old uniquekeyword title","owner":"owner","body":"Details uniquekeyword"}),
    )
    .await?;
    exec(
        &pool,
        &ws,
        json!({"op":"archive_object","target":"ac:archhit","revision":1,"reason":"Archive"}),
    )
    .await?;
    store::search::build_now(&pool, &ws).await?;

    // Seed 1,500 unrelated revisions so GIN indexes are required over Seq Scan.
    let mut conn = pool.get().await?;
    conn.execute(
        "INSERT INTO joppa.search_revisions(workspace,address,kind,local_id,revision,title,content,content_hash)
         SELECT $1,'ac:noise'||g,'ac','noise'||g,1,'Noise card '||g,'noise filler body '||g,'nh'||g
         FROM generate_series(1,1500) g",
        &[&ws],
    )
    .await?;
    conn.batch_execute("ANALYZE joppa.search_revisions").await?;

    let scope = vec![ws.clone()];
    let fts_sql = "SELECT r.workspace,r.address FROM joppa.search_revisions r WHERE (r.workspace||'')=ANY($1) AND r.terms @@ websearch_to_tsquery('simple',$2)";
    let fts_plan = plan_lines(&mut conn, fts_sql, &[&scope, &"uniquekeyword"]).await?;
    ensure!(
        fts_plan.contains("search_revisions_terms")
            && !fts_plan.contains("Seq Scan on search_revisions"),
        "{fts_plan}"
    );
    let trgm_sql = "SELECT r.workspace,r.address FROM joppa.search_revisions r WHERE (r.workspace||'')=ANY($1) AND lower(r.title) LIKE $2";
    let trgm_plan = plan_lines(&mut conn, trgm_sql, &[&scope, &"%uniquekeyword%"]).await?;
    ensure!(
        trgm_plan.contains("search_revisions_title_trgm")
            && !trgm_plan.contains("Seq Scan on search_revisions"),
        "{trgm_plan}"
    );

    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .context("pg_stat_statements extension required")?;
    conn.batch_execute("SELECT pg_stat_statements_reset()")
        .await?;

    // Run on a 1-connection pool so we verify planner settings do not leak onto the connection.
    let mut cfg = deadpool_postgres::Config::new();
    cfg.url = Some(std::env::var("JOPPA_TEST_DATABASE_URL")?);
    cfg.pool = Some(deadpool_postgres::PoolConfig::new(1));
    let one = cfg.create_pool(
        Some(deadpool_postgres::Runtime::Tokio1),
        tokio_postgres::NoTls,
    )?;
    let (seq_before, jit_before, mem_before) = {
        let c = one.get().await?;
        (
            show(&c, "enable_seqscan").await?,
            show(&c, "jit").await?,
            show(&c, "work_mem").await?,
        )
    };
    let page1 = search_all(&one, &ws, "uniquekeyword", 1, 0).await?;
    let page2 = search_all(&one, &ws, "uniquekeyword", 1, 1).await?;
    let (seq_after, jit_after, mem_after) = {
        let c = one.get().await?;
        (
            show(&c, "enable_seqscan").await?,
            show(&c, "jit").await?,
            show(&c, "work_mem").await?,
        )
    };
    ensure!(
        (seq_after.as_str(), jit_after.as_str(), mem_after.as_str())
            == (
                seq_before.as_str(),
                jit_before.as_str(),
                mem_before.as_str()
            ),
        "session settings leaked: before=({seq_before},{jit_before},{mem_before}) after=({seq_after},{jit_after},{mem_after})"
    );
    // Live rev 1 + archived rev 1 and archive rev 2 = 3 hits (no duplicates from title + FTS).
    ensure!(
        page1["total"] == 3 && page2["total"] == 3,
        "{page1} {page2}"
    );
    ensure!(
        page1["next_cursor"] == "1" && page2["next_cursor"] == "2",
        "{page1} {page2}"
    );
    // Live historical hit ranks ahead of archived hit with identical content and score.
    ensure!(
        page1["items"][0]["id"] == "livehit" && page1["items"][0]["historical"] == true,
        "{page1}"
    );
    ensure!(
        page2["items"][0]["id"] == "archhit"
            && page2["items"][0]["historical"] == true
            && page2["items"][0]["present"] == false,
        "{page2}"
    );

    // Word hits carry presence directly, so the separate NOT o.present check stays at 0 calls.
    let present_calls = stat_calls(&conn, "%WHERE NOT o.present%").await?;
    ensure!(
        present_calls == 0,
        "unexpected NOT o.present calls: {present_calls}"
    );
    Ok(())
}
