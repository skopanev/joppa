use super::{db, list_addrs, seed_bind_workspace};
use anyhow::{Context, Result, ensure};
use joppa::node_counts::Aggregate;
use joppa::node_filter::NodeFilter;
use joppa::store;
use serde_json::json;
use std::collections::BTreeSet;

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

async fn stat_calls(conn: &deadpool_postgres::Object, pat: &str) -> Result<i64> {
    let sql = format!(
        "SELECT COALESCE(SUM(calls),0)::bigint FROM pg_stat_statements WHERE query LIKE '{pat}' AND query NOT LIKE '%pg_stat_statements%'"
    );
    Ok(conn.query_one(&sql, &[]).await?.get(0))
}

// ac:qtoqt4of
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pg_stat_statements"]
async fn tiers_pre_narrow_direct_clauses_inherit_kinds_and_handle_aliases() -> Result<()> {
    let pool = db().await?;
    let ws = format!("tier5-{}", uuid::Uuid::new_v4().simple());
    seed_bind_workspace(&pool, &ws).await?;

    let conn = pool.get().await?;
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .context("pg_stat_statements extension required")?;
    conn.batch_execute("SELECT pg_stat_statements_reset()")
        .await?;

    // Direct clause returning 0 rows short-circuits secondary filters completely.
    let empty_filter = json!({
        "kind": "ac",
        "data": {"stage": "missing_stage"},
        "has_tests": true,
        "comment_prefix": "rev-",
        "empty": ["tags"],
        "has_child": {"kind": "test"}
    });
    ensure!(
        list_addrs(&pool, &ws, &empty_filter, false)
            .await?
            .is_empty()
    );
    ensure!(stat_calls(&conn, "%board_cache b%jsonb_each%").await? == 0);
    ensure!(stat_calls(&conn, "%FROM joppa.state_entries%jsonb_each%").await? == 0);

    // Tiered read on a fresh workspace inherits outer kind, skips disjoint kind tier,
    // memoizes envelope (1 board_cache read across 2 data tiers), and skips alias joins.
    let ws_tier = format!("tier5b-{}", uuid::Uuid::new_v4().simple());
    seed_bind_workspace(&pool, &ws_tier).await?;
    conn.batch_execute("SELECT pg_stat_statements_reset()")
        .await?;
    let tiered_json = json!({
        "parent": "domain:d1",
        "depth": 4,
        "kind": "ac",
        "tiers": [
            {"data": {"stage": "done"}, "has_tests": true},
            {"data": {"stage": "done"}, "empty": ["tags"]},
            {"kind": "requirement"}
        ]
    });
    let tiered = NodeFilter::parse(&tiered_json)?;
    let out = store::compact_list(&pool, &ws_tier, "bot", &tiered, 50, None, false).await?;
    let cnt =
        store::count_objects(&pool, &ws_tier, "bot", &tiered, &Aggregate::Count, false).await?;
    let addrs: Vec<&str> = out["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["address"].as_str())
        .collect();
    ensure!(
        addrs == vec!["ac:a1", "ac:a2"] && cnt["total"] == 2,
        "got {addrs:?} cnt={cnt}"
    );
    let env_calls = stat_calls(
        &conn,
        "%COALESCE(first_view->%COALESCE(first_view->%FROM joppa.board_cache%",
    )
    .await?;
    ensure!(
        env_calls == 1,
        "expected 1 board_cache envelope read, got {env_calls}"
    );
    let alias_join_calls = stat_calls(&conn, "%LEFT JOIN joppa.object_aliases%").await?;
    ensure!(
        alias_join_calls == 0,
        "expected 0 alias joins without aliases, got {alias_join_calls}"
    );

    // Medium scope (250..=1000) stays PK-narrowed in empty/filled instead of scanning workspace.
    let ws_scope = format!("scope5-{}", uuid::Uuid::new_v4().simple());
    seed_bind_workspace(&pool, &ws_scope).await?;
    conn.execute(
        "INSERT INTO joppa.objects(workspace,address,kind,local_id,revision,present,title,owner,description,document_at,document,signal,process,computed,parent)
         SELECT $1,'ac:m'||g,'ac','m'||g,1,true,'M'||g,'owner','','2026-01-01T00:00:00Z',jsonb_build_object('data',jsonb_build_object('title','M'||g,'stage','todo')),'{}'::jsonb,'{}'::jsonb,'{}'::jsonb,'requirement:r2'
         FROM generate_series(1,300) g",
        &[&ws_scope],
    )
    .await?;
    conn.batch_execute("SELECT pg_stat_statements_reset()")
        .await?;
    let scoped_f =
        NodeFilter::parse(&json!({"parent":"requirement:r2","depth":2,"empty":["tags"]}))?;
    let scoped_cnt =
        store::count_objects(&pool, &ws_scope, "bot", &scoped_f, &Aggregate::Count, false).await?;
    ensure!(scoped_cnt["total"] == 300, "scoped_cnt={scoped_cnt}");
    let narrow_ef = stat_calls(&conn, "%o.address=ANY(%COALESCE(%").await?;
    ensure!(
        narrow_ef >= 1,
        "expected PK-narrowed empty/filled SQL for 300-node scope, got {narrow_ef}"
    );

    // Workspace with an alias keeps identical items, order, and totals across walk and child/parent filters.
    let ws2 = format!("alias5-{}", uuid::Uuid::new_v4().simple());
    seed_bind_workspace(&pool, &ws2).await?;
    conn.execute(
        "INSERT INTO joppa.object_aliases(workspace,address,target) VALUES ($1,'requirement:old_r1','requirement:r1')",
        &[&ws2],
    )
    .await?;
    conn.execute(
        "UPDATE joppa.objects SET parent='requirement:old_r1' WHERE workspace=$1 AND address='ac:a1'",
        &[&ws2],
    )
    .await?;
    let out2 = store::compact_list(&pool, &ws2, "bot", &tiered, 50, None, false).await?;
    let cnt2 = store::count_objects(&pool, &ws2, "bot", &tiered, &Aggregate::Count, false).await?;
    let addrs2: Vec<&str> = out2["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["address"].as_str())
        .collect();
    ensure!(
        addrs2 == addrs && cnt2["total"] == cnt["total"],
        "alias parity: {addrs2:?} vs {addrs:?}"
    );
    let via_has_child = list_addrs(
        &pool,
        &ws2,
        &json!({"kind":"requirement","has_child":{"kind":"ac","data":{"stage":"done"}}}),
        false,
    )
    .await?;
    ensure!(
        via_has_child == set(&["requirement:r1"]),
        "alias has_child: {via_has_child:?}"
    );
    let via_has_parent = list_addrs(
        &pool,
        &ws2,
        &json!({"kind":"ac","has_parent":{"kind":"requirement","data":{"stage":"done"}}}),
        false,
    )
    .await?;
    ensure!(
        via_has_parent == set(&["ac:a1", "ac:a2"]),
        "alias has_parent: {via_has_parent:?}"
    );
    Ok(())
}
