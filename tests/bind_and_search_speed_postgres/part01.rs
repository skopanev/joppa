use super::{db, exec, list_addrs, plan_generic, plan_lines, save, seed_bind_workspace};
use anyhow::{Context, Result, ensure};
use joppa::node_filter::NodeFilter;
use joppa::store;
use serde_json::json;
use std::collections::BTreeSet;

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

// ac:yna72ccd
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn one_read_runs_each_filter_once_and_keeps_the_same_nodes() -> Result<()> {
    let pool = db().await?;
    let ws = format!("bind-{}", uuid::Uuid::new_v4().simple());
    seed_bind_workspace(&pool, &ws).await?;

    // Seed 3000 padding rows so EXPLAIN picks GIN and B-tree indexes, then clean up.
    let mut conn = pool.get().await?;
    conn.execute(
        "INSERT INTO joppa.objects(workspace,address,kind,local_id,revision,present,title,owner,description,document_at,document,signal,process,computed)
         SELECT $1,'ac:pad'||g,CASE WHEN g<=100 THEN 'ac' ELSE 'pad'||(g%20) END,'pad'||g,1,g>500,'P'||g,'owner','','2026-01-01T00:00:00Z',jsonb_build_object('data',jsonb_build_object('title','P'||g,'stage','other')),'{}'::jsonb,'{}'::jsonb,'{}'::jsonb
         FROM generate_series(1,3000) g",
        &[&ws],
    )
    .await?;
    conn.batch_execute("ANALYZE joppa.objects, joppa.board_cache")
        .await?;
    let assignee_sql = "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND (o.document->'data'->>'assignee')>''";
    let p1 = plan_lines(&mut conn, assignee_sql, &[&ws]).await?;
    ensure!(p1.contains("objects_data_assignee"), "{p1}");

    let has_tests_sql = "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND TRUE=EXISTS(SELECT 1 FROM joppa.objects t WHERE t.workspace=o.workspace AND t.parent=o.address AND t.present AND t.kind IN (SELECT k.key FROM joppa.board_cache b CROSS JOIN LATERAL jsonb_each(b.first_view->'object_types') k WHERE b.workspace=$1 AND k.value->>'role'='test'))";
    let p2 = plan_lines(&mut conn, has_tests_sql, &[&ws]).await?;
    ensure!(
        p2.contains("InitPlan") || p2.contains("hashed SubPlan") || p2.contains("Materialize"),
        "{p2}"
    );

    let not_data_sql = "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND (o.computed @> $2::text::jsonb OR o.document->'data' @> $2::text::jsonb)";
    let p3 = plan_lines(&mut conn, not_data_sql, &[&ws, &r#"{"stage":"done"}"#]).await?;
    ensure!(
        p3.contains("objects_computed_contains") && p3.contains("objects_data_contains"),
        "{p3}"
    );
    // Generic plan indexes (workspace, kind) without COMMON wrappers, and kids_all indexes parent.
    let ef_sql = "SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND o.kind=$2 AND COALESCE((o.document->'data' || o.computed) #> $3::text[],'null'::jsonb) IN ('null'::jsonb,'\"\"'::jsonb,'[]'::jsonb,'{}'::jsonb)";
    let p4 = plan_generic(&mut conn, ef_sql, &format!("('{ws}', 'ac', ARRAY['tags'])")).await?;
    ensure!(
        (p4.contains("Index Scan") || p4.contains("Bitmap Index Scan"))
            && p4.contains("Index Cond:")
            && p4.contains("kind = $2")
            && !p4.contains("Seq Scan on objects"),
        "{p4}"
    );
    let kids_sql = "WITH p AS MATERIALIZED (SELECT o.address FROM joppa.objects o WHERE o.workspace=$1 AND o.present AND o.kind=ANY($2::text[])), keys(key) AS (SELECT p.address FROM p UNION SELECT a.address FROM p JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=p.address) SELECT c.address FROM joppa.objects c JOIN keys k ON c.parent=k.key WHERE c.workspace=$1 AND c.present";
    let p5 = plan_lines(&mut conn, kids_sql, &[&ws, &vec!["requirement"]]).await?;
    ensure!(
        (p5.contains("Index Scan") || p5.contains("Bitmap Index Scan"))
            && p5.contains("on objects c")
            && p5.contains("Index Cond:")
            && p5.contains("parent =")
            && !p5.contains("Seq Scan on objects"),
        "{p5}"
    );
    // With >2000 rows present, repeated filters across tiers hit workspace memo and run SQL once.
    let rep_tiers = NodeFilter::parse(&json!({
        "tiers": [
            {"kind":"ac","not_data":{"stage":"todo"},"has_tests":true,"filled":["assignee"]},
            {"kind":"ac","not_data":{"stage":"todo"},"has_tests":true,"empty":["assignee"]}
        ]
    }))?;
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .context(
            "pg_stat_statements extension requires shared_preload_libraries=pg_stat_statements",
        )?;
    conn.batch_execute("SELECT pg_stat_statements_reset()")
        .await?;
    let _ = store::compact_list(&pool, &ws, "bot", &rep_tiers, 50, None, false).await?;
    for (label, pat) in [
        ("assignee", "%->>%COALESCE(o.document->%"),
        ("has_tests", "%board_cache b%jsonb_each%"),
        ("not_data", "%o.computed @>%"),
    ] {
        let sql = format!(
            "SELECT COALESCE(SUM(calls),0)::bigint FROM pg_stat_statements WHERE query LIKE '{pat}' AND query NOT LIKE '%pg_stat_statements%'"
        );
        let calls: i64 = conn.query_one(&sql, &[]).await?.get(0);
        ensure!(
            calls == 1,
            "{label} query ran {calls} times in one tiered read"
        );
    }
    conn.execute(
        "DELETE FROM joppa.objects WHERE workspace=$1 AND address LIKE 'ac:pad%'",
        &[&ws],
    )
    .await?;

    // Exact node sets across assignee fast paths, GIN not_data, has_tests, comment_prefix, changed.
    for (f, arch, want) in [
        (json!({"filled":["assignee"]}), false, vec!["ac:a1"]),
        (
            json!({"kind":"ac","empty":["assignee"]}),
            false,
            vec!["ac:a2"],
        ),
        (
            json!({"kind":"ac","empty":["assignee"]}),
            true,
            vec!["ac:a2", "ac:a3"],
        ),
        (
            json!({"kind":"ac","filled":["assignee","tags"]}),
            false,
            vec!["ac:a1"],
        ),
        (
            json!({"kind":"ac","empty":["assignee","tags"]}),
            false,
            vec!["ac:a2"],
        ),
        (
            json!({"kind":"ac","has_parent":{"kind":"requirement","data":{"stage":"done"}}}),
            false,
            vec!["ac:a1", "ac:a2"],
        ),
        (
            json!({"kind":"ac","not_data":{"stage":"done"}}),
            true,
            vec!["ac:a3"],
        ),
        (
            json!({"kind":"requirement","not_data":{"stage":"done","owner":"owner"}}),
            false,
            vec!["requirement:r2"],
        ),
        (json!({"not_data":{}}), false, vec![]),
        (
            json!({"kind":"ac","not_data":{"stage":"todo"},"has_tests":true}),
            false,
            vec!["ac:a1"],
        ),
        (json!({"kind":"ac","has_tests":false}), false, vec!["ac:a2"]),
        (json!({"comment_prefix":"rev-"}), false, vec!["ac:a2"]),
        (
            json!({"kind":"ac","changed":{"field":"stage","gte":"2020-01-01T00:00:00Z"}}),
            false,
            vec!["ac:a1", "ac:a2"],
        ),
    ] {
        let got = list_addrs(&pool, &ws, &f, arch).await?;
        ensure!(
            got == set(&want),
            "{f} ({arch}): got {got:?}, want {want:?}"
        );
    }

    // Tiered read on real nodes keeps exact tier order.
    let tiers_filter = NodeFilter::parse(&json!({
        "tiers": [
            {"kind":"ac","not_data":{"stage":"todo"},"filled":["assignee"],"has_tests":true},
            {"kind":"ac","not_data":{"stage":"todo"},"empty":["assignee"],"has_tests":false}
        ]
    }))?;
    let tiered = store::compact_list(&pool, &ws, "bot", &tiers_filter, 50, None, false).await?;
    let order: Vec<&str> = tiered["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["address"].as_str())
        .collect();
    ensure!(order == vec!["ac:a1", "ac:a2"], "tier order: {order:?}");

    // Computed assignee guard: inherited assignee still matches filled/empty.
    let ws2 = format!("bindc-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws2, json!({"op":"workspace","title":"CompAssign"})).await?;
    store::enroll_service(&pool, &ws2, "owner", "bot", "agent").await?;
    let t2 = store::tree_schema(&pool, &ws2, "owner", None).await?;
    let mut types2 = t2["schema"]["types"].clone();
    types2["requirement"]["root"] = json!(true);
    types2["requirement"]["fields"] = json!({"assignee":{"type":"text","from":"own"}});
    types2["ac"]["references"] = json!({});
    types2["ac"]["fields"] = json!({"assignee":{"type":"text","from":"parent"}});
    exec(
        &pool,
        &ws2,
        json!({"op":"set_tree_schema","revision":t2["schema"]["revision"],"reason":"Assign","types":types2}),
    )
    .await?;
    save(
        &pool,
        &ws2,
        ("requirement", "r1", 0),
        None,
        json!({"title":"R1","owner":"owner","body":"B","assignee":"owner"}),
    )
    .await?;
    save(
        &pool,
        &ws2,
        ("ac", "a1", 0),
        Some("requirement:r1"),
        json!({"title":"A1","owner":"owner","body":"B"}),
    )
    .await?;
    ensure!(
        list_addrs(
            &pool,
            &ws2,
            &json!({"kind":"ac","filled":["assignee"]}),
            false
        )
        .await?
            == set(&["ac:a1"])
    );
    ensure!(
        list_addrs(
            &pool,
            &ws2,
            &json!({"kind":"ac","empty":["assignee"]}),
            false
        )
        .await?
        .is_empty()
    );
    Ok(())
}
