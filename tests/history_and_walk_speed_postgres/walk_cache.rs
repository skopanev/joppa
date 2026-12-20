use super::{db, exec, op};
use anyhow::{Context, Result, ensure};
use joppa::node_counts::{Aggregate, Key};
use joppa::node_filter::NodeFilter;
use joppa::store;
use serde_json::json;

async fn plan_generic(
    conn: &mut deadpool_postgres::Object,
    prepare_sql: &str,
    execute_sql: &str,
) -> Result<String> {
    let tx = conn.build_transaction().read_only(true).start().await?;
    tx.batch_execute(
        "SET LOCAL enable_seqscan = off; SET LOCAL plan_cache_mode = force_generic_plan",
    )
    .await?;
    tx.batch_execute(&format!("PREPARE p_walk AS {prepare_sql}"))
        .await?;
    let rows = tx
        .query(&format!("EXPLAIN EXECUTE p_walk{execute_sql}"), &[])
        .await?;
    tx.batch_execute("DEALLOCATE p_walk").await?;
    tx.commit().await?;
    Ok(rows
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>()
        .join("\n"))
}

// ac:kz1ucbbu
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pg_stat_statements"]
async fn parent_walk_uses_index_only_scan_and_list_and_group_by_share_bind_cache() -> Result<()> {
    let pool = db().await?;
    let ws = format!("walkc-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"WalkCache"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;
    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["domain"] =
        json!({"title":"Domains","role":"group","status":"children","root":true,"parents":[]});
    types["requirement"]["parents"] = json!(["domain"]);
    types["requirement"]["root"] = json!(false);
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] = json!({"stage":{"type":"enum","values":["todo","done"],"from":"own"}});
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Tree","types":types}),
    )
    .await?;

    // Seed domain -> requirement -> 15 ACs (8 todo, 7 done).
    let mut seed = vec![
        op(
            json!({"op":"save_object","kind":"domain","id":"d1","revision":0,"parent":null,"data":{"title":"D1","owner":"owner"},"reason":"Seed"}),
        ),
        op(
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":"domain:d1","data":{"title":"R1","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
    ];
    for i in 0..15 {
        let stage = if i < 8 { "todo" } else { "done" };
        seed.push(op(json!({"op":"save_object","kind":"ac","id":format!("a{i}"),"revision":0,"parent":"requirement:r1","data":{"title":format!("AC {i}"),"owner":"owner","body":"B","stage":stage},"reason":"Seed"})));
    }
    store::execute_batch(&pool, &ws, "owner", "seed", &seed).await?;

    // Seed 1,500 test rows (300 archived) spread across 300 parents so planner uses Index Only Scan on parent.
    let mut conn = pool.get().await?;
    conn.execute(
        "INSERT INTO joppa.objects(workspace,address,kind,local_id,revision,present,title,owner,description,document_at,document,signal,process,computed,parent)
         SELECT $1,'test:pad'||g,'test','pad'||g,1,g>300,'T'||g,'owner','','2026-01-01T00:00:00Z',jsonb_build_object('data',jsonb_build_object('title','T'||g)),'{}'::jsonb,'{}'::jsonb,'{}'::jsonb,CASE WHEN g<=30 THEN 'ac:a0' ELSE 'ac:other'||(g%300) END
         FROM generate_series(1,1500) g",
        &[&ws],
    )
    .await?;
    conn.batch_execute("VACUUM ANALYZE joppa.objects").await?;

    // Under force_generic_plan, WALK_PRESENT must use Index Only Scan with Index Cond on parent.
    let walk_sql = "WITH RECURSIVE node(address) AS (SELECT COALESCE(t.target,p) FROM unnest($2::text[]) p LEFT JOIN joppa.object_aliases t ON t.workspace=$1 AND t.address=p), sub(address,depth) AS (SELECT c.address,1 FROM node n LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=n.address CROSS JOIN LATERAL (VALUES (n.address),(a.address)) k(key) JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND c.present WHERE k.key IS NOT NULL UNION SELECT c.address,s.depth+1 FROM sub s LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=s.address CROSS JOIN LATERAL (VALUES (s.address),(a.address)) k(key) JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND c.present WHERE k.key IS NOT NULL AND ($3::int IS NULL OR s.depth<$3) AND ($4::text[] IS NULL OR split_part(s.address,':',1)=ANY($4::text[]))) SELECT DISTINCT address FROM sub WHERE $5::text[] IS NULL OR split_part(address,':',1)=ANY($5::text[])";
    let plan = plan_generic(
        &mut conn,
        walk_sql,
        &format!("('{ws}', ARRAY['domain:d1'], 4, ARRAY['domain','requirement'], ARRAY['ac'])"),
    )
    .await?;
    ensure!(
        plan.contains("Index Only Scan")
            && plan.contains("Index Cond:")
            && plan.contains("parent =")
            && !plan.contains("Seq Scan on objects"),
        "expected Index Only Scan on parent: {plan}"
    );

    // Same parent + tiers filter (outer kind unset, inferred from tiers) across list, count, and group_by runs 1 walk SQL.
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .context(
            "pg_stat_statements extension requires shared_preload_libraries=pg_stat_statements",
        )?;
    conn.batch_execute("SELECT pg_stat_statements_reset()")
        .await?;

    let filter = NodeFilter::parse(&json!({
        "parent": "domain:d1",
        "depth": 4,
        "tiers": [
            {"kind": "ac", "data": {"stage": "todo"}},
            {"kind": "ac", "data": {"stage": "done"}}
        ]
    }))?;
    let list = store::compact_list(&pool, &ws, "bot", &filter, 50, None, false).await?;
    let count = store::count_objects(&pool, &ws, "bot", &filter, &Aggregate::Count, false).await?;
    let grp = store::count_objects(
        &pool,
        &ws,
        "bot",
        &filter,
        &Aggregate::GroupBy(vec![Key::Kind]),
        false,
    )
    .await?;

    let items = list["items"].as_array().context("items")?;
    ensure!(
        items.len() == 15 && count["total"] == 15 && grp["total"] == 15,
        "list={} count={count} grp={grp}",
        items.len()
    );
    let mut got: Vec<&str> = items.iter().filter_map(|i| i["address"].as_str()).collect();
    got.sort();
    let mut want: Vec<String> = (0..15).map(|i| format!("ac:a{i}")).collect();
    want.sort();
    ensure!(
        got == want.iter().map(String::as_str).collect::<Vec<_>>(),
        "unexpected addresses: {got:?}"
    );
    let walk_calls: i64 = conn
        .query_one(
            "SELECT COALESCE(SUM(calls),0)::bigint FROM pg_stat_statements WHERE query LIKE '%WITH RECURSIVE%sub(address,depth)%' AND query NOT LIKE '%pg_stat_statements%'",
            &[],
        )
        .await?
        .get(0);
    ensure!(
        walk_calls == 1,
        "expected 1 walk SQL across list, count, and group_by, got {walk_calls}"
    );
    Ok(())
}
