use super::{db, exec, plan_lines, save};
use anyhow::{Result, ensure};
use joppa::node_filter::NodeFilter;
use joppa::store::{self, search_query::Flags};
use serde_json::{Value, json};

async fn search_all(pool: &deadpool_postgres::Pool, ws: &str, q: &str) -> Result<Value> {
    let flags = Flags {
        all_versions: true,
        ..Default::default()
    };
    let f = NodeFilter::default();
    store::search_query::find_with(pool, "bot", ws, q, &f, 20, None, flags).await
}

// ac:utgu7va6
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn all_versions_keeps_exact_rank_up_to_250_and_skips_terms_rank_above_250() -> Result<()> {
    let pool = db().await?;
    let ws = format!("allv-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"AllVersions"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["ac"]["references"] = json!({});
    let rev = &tree["schema"]["revision"];
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":rev,"reason":"Search","types":types}),
    )
    .await?;

    save(
        &pool,
        &ws,
        ("requirement", "r1", 0),
        None,
        json!({"title":"Core rule","owner":"owner","body":"Main spec"}),
    )
    .await?;
    // Two <=250 historical docs for exact ts_rank_cd ordering: rare_hi has denser term hits.
    save(
        &pool,
        &ws,
        ("ac", "rare_lo", 0),
        Some("requirement:r1"),
        json!({"title":"Old alpha","owner":"owner","body":"One rareterm mention in long unrelated filler text"}),
    )
    .await?;
    save(
        &pool,
        &ws,
        ("ac", "rare_lo", 1),
        Some("requirement:r1"),
        json!({"title":"Current alpha","owner":"owner","body":"Updated"}),
    )
    .await?;
    save(
        &pool,
        &ws,
        ("ac", "rare_hi", 0),
        Some("requirement:r1"),
        json!({"title":"Old rareterm alpha","owner":"owner","body":"rareterm rareterm rareterm"}),
    )
    .await?;
    save(
        &pool,
        &ws,
        ("ac", "rare_hi", 1),
        Some("requirement:r1"),
        json!({"title":"Current alpha high","owner":"owner","body":"Updated"}),
    )
    .await?;
    save(
        &pool,
        &ws,
        ("ac", "common1", 0),
        Some("requirement:r1"),
        json!({"title":"Old signalterm headline","owner":"owner","body":"Historical signalterm"}),
    )
    .await?;
    save(
        &pool,
        &ws,
        ("ac", "common1", 1),
        Some("requirement:r1"),
        json!({"title":"Current beta","owner":"owner","body":"Updated"}),
    )
    .await?;
    save(
        &pool,
        &ws,
        ("ac", "body1", 0),
        Some("requirement:r1"),
        json!({"title":"Plain historical card","owner":"owner","body":"Contains bodyonlyterm inside text"}),
    )
    .await?;
    save(
        &pool,
        &ws,
        ("ac", "body1", 1),
        Some("requirement:r1"),
        json!({"title":"Current gamma","owner":"owner","body":"Updated"}),
    )
    .await?;
    store::search::build_now(&pool, &ws).await?;

    // Seed 260 matching revision rows (> 250 threshold) for signalterm and bodyonlyterm.
    let mut conn = pool.get().await?;
    conn.execute(
        "INSERT INTO joppa.search_revisions(workspace,address,kind,local_id,revision,title,content,content_hash)
         SELECT $1,'ac:zpad'||g,'ac','zpad'||g,1,'Filler card '||g,'signalterm bodyonlyterm filler','h'||g
         FROM generate_series(1,260) g",
        &[&ws],
    )
    .await?;

    // 1. <= 250 revisions: exact ts_rank_cd ranks rare_hi above rare_lo and marks historical=true.
    let rare = search_all(&pool, &ws, "rareterm").await?;
    let rare_items = rare["items"].as_array().expect("rare items");
    let rare_ids: Vec<&str> = rare_items.iter().filter_map(|i| i["id"].as_str()).collect();
    ensure!(
        rare["total"] == 2 && rare_ids == vec!["rare_hi", "rare_lo"],
        "{rare}"
    );
    ensure!(rare_items.iter().all(|i| i["historical"] == true), "{rare}");

    // 2. > 250 revisions: rev_fts fast path skips r.terms in ranking, keeps exact total and
    //    ranks title match first while preserving historical=true.
    let common = search_all(&pool, &ws, "signalterm").await?;
    let common_items = common["items"].as_array().expect("common items");
    ensure!(
        common["total"] == 261
            && common_items[0]["id"] == "common1"
            && common_items[0]["historical"] == true,
        "{common}"
    );
    for item in common_items {
        let id = item["id"].as_str().expect("id");
        let hits: i64 = conn
            .query_one(
                "SELECT count(*) FROM joppa.search_revisions WHERE workspace=$1 AND local_id=$2 AND terms @@ websearch_to_tsquery('simple','signalterm')",
                &[&ws, &id],
            )
            .await?
            .get(0);
        ensure!(hits >= 1, "item {id} does not hold signalterm");
    }

    // 3. > 250 revisions with body-only match still returns positive rank and historical=true.
    let body = search_all(&pool, &ws, "bodyonlyterm").await?;
    let found_body = body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| i["id"] == "body1");
    ensure!(
        body["total"] == 261 && found_body.is_some_and(|i| i["historical"] == true),
        "{body}"
    );

    // 4. Confirm the >250 rev_fts branch projects no r.terms column from the materialized CTE.
    let scope = vec![ws.clone()];
    let rank_sql = "WITH rev_fts AS MATERIALIZED (SELECT r.workspace,r.kind,r.local_id,r.revision,r.title FROM joppa.search_revisions r WHERE r.workspace=ANY($1) AND r.terms @@ websearch_to_tsquery('simple',$2)) SELECT x.workspace,x.kind,x.local_id,0.001::real+ts_rank_cd(to_tsvector('simple',x.title),websearch_to_tsquery('simple',$2)) FROM rev_fts x WHERE (SELECT count(*) FROM rev_fts)>250";
    let plan = plan_lines(&mut conn, rank_sql, &[&scope, &"signalterm"]).await?;
    ensure!(
        plan.contains("CTE rev_fts") && !plan.contains("ts_rank_cd(r.terms"),
        "{plan}"
    );
    Ok(())
}
