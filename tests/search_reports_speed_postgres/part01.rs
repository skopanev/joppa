use super::{db, exec, save};
use anyhow::{Context, Result, ensure};
use joppa::node_counts::{Aggregate, Key};
use joppa::node_filter::NodeFilter;
use joppa::store::{self, search_query::Flags};
use serde_json::{Value, json};

async fn find_ids(
    pool: &deadpool_postgres::Pool,
    ws: &str,
    q: &str,
    all_versions: bool,
) -> Result<Vec<String>> {
    let flags = Flags {
        all_versions,
        ..Default::default()
    };
    let f = NodeFilter::default();
    let v = store::search_query::find_with(pool, "bot", ws, q, &f, 10, None, flags).await?;
    Ok(v["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["id"].as_str().map(str::to_owned))
        .collect())
}

async fn plan_lines(
    conn: &mut deadpool_postgres::Object,
    sql: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Result<String> {
    let tx = conn.build_transaction().read_only(true).start().await?;
    tx.batch_execute("SET LOCAL enable_seqscan = off").await?;
    let rows = tx.query(&format!("EXPLAIN {sql}"), params).await?;
    tx.commit().await?;
    Ok(rows
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>()
        .join("\n"))
}

// ac:hnn1gsxa
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn search_exact_branches_all_versions_trgm_and_ancestor_group_by() -> Result<()> {
    let pool = db().await?;
    let ws = format!("srch-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"SearchSpeed"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let mut conn = pool.get().await?;
    let idx_q = "SELECT EXISTS(SELECT 1 FROM pg_indexes WHERE schemaname='joppa' AND indexname=$1)";
    for idx in ["search_revisions_title_trgm", "search_documents_local_id"] {
        ensure!(conn.query_one(idx_q, &[&idx]).await?.get::<_, bool>(0));
    }

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["domain"] =
        json!({"title":"Domains","role":"group","status":"children","root":true,"parents":[]});
    types["requirement"]["parents"] = json!(["domain"]);
    types["requirement"]["root"] = json!(false);
    types["ac"]["references"] = json!({});
    let rev = &tree["schema"]["revision"];
    let schema_op = json!({"op":"set_tree_schema","revision":rev,"reason":"Tree","types":types});
    exec(&pool, &ws, schema_op).await?;

    let seed: [(&str, &str, Option<&str>, Value); 6] = [
        (
            "domain",
            "d1",
            None,
            json!({"title":"Payments","owner":"owner"}),
        ),
        (
            "domain",
            "d2",
            None,
            json!({"title":"Ledger","owner":"owner"}),
        ),
        (
            "requirement",
            "r1",
            Some("domain:d1"),
            json!({"title":"Merchant onboarding","owner":"owner","body":"Rule"}),
        ),
        (
            "requirement",
            "r2",
            Some("domain:d2"),
            json!({"title":"Ledger entry","owner":"owner","body":"Rule"}),
        ),
        (
            "ac",
            "ab12cd34",
            Some("requirement:r1"),
            json!({"title":"Legacy refund rule","owner":"owner","body":"V1"}),
        ),
        (
            "ac",
            "ef56gh78",
            Some("requirement:r2"),
            json!({"title":"Balance check","owner":"owner","body":"V1"}),
        ),
    ];
    for (k, id, p, d) in seed {
        save(&pool, &ws, (k, id, 0), p, d).await?;
    }
    let rename = json!({"title":"Current payout rule","body":"V2"});
    save(
        &pool,
        &ws,
        ("ac", "ab12cd34", 1),
        Some("requirement:r1"),
        rename,
    )
    .await?;
    store::search::build_now(&pool, &ws).await?;

    // Seed enough revision rows for planner stats so EXPLAIN picks search_revisions_title_trgm.
    conn.execute(
        "INSERT INTO joppa.search_revisions(workspace,address,kind,local_id,revision,title,content,content_hash)
         SELECT $1,'ac:pad'||g,'ac','pad'||g,1,'Padding item '||g,'filler','h'||g FROM generate_series(1,300) g",
        &[&ws],
    )
    .await?;
    conn.batch_execute("ANALYZE joppa.search_revisions, joppa.search_documents")
        .await?;

    // EXPLAIN confirms both new indexes are used without Seq Scan on search tables.
    let scope = vec![ws.clone()];
    let rev_plan = plan_lines(
        &mut conn,
        "SELECT workspace,kind,local_id FROM joppa.search_revisions WHERE (workspace||'')=ANY($1) AND lower(title) LIKE $2",
        &[&scope, &"%legacy refund%"],
    )
    .await?;
    ensure!(
        rev_plan.contains("search_revisions_title_trgm") && !rev_plan.contains("Seq Scan"),
        "{rev_plan}"
    );
    let local_plan = plan_lines(
        &mut conn,
        "SELECT workspace,kind,local_id FROM joppa.search_documents WHERE workspace=ANY($1) AND local_id=$2",
        &[&scope, &"ab12cd34"],
    )
    .await?;
    ensure!(
        local_plan.contains("search_documents_local_id") && !local_plan.contains("Seq Scan"),
        "{local_plan}"
    );
    conn.execute(
        "DELETE FROM joppa.search_revisions WHERE workspace=$1 AND address LIKE 'ac:pad%'",
        &[&ws],
    )
    .await?;

    // Verify exact order and items across single-word, 8-char word, local_id, address, item ID,
    // and all_versions historical title queries.
    let id_q =
        "SELECT id FROM joppa.item_ids WHERE workspace=$1 AND kind='ac' AND local_id='ab12cd34'";
    let public_id: String = conn.query_one(id_q, &[&ws]).await?.get(0);
    for (q, all, expect) in [
        ("payout", false, vec!["ab12cd34"]),
        ("merchant", false, vec!["r1", "ab12cd34"]),
        ("ab12cd34", false, vec!["ab12cd34"]),
        ("ac:ab12cd34", false, vec!["ab12cd34"]),
        (public_id.as_str(), false, vec!["ab12cd34"]),
        ("legacy refund", true, vec!["ab12cd34"]),
    ] {
        let got = find_ids(&pool, &ws, q, all).await?;
        ensure!(
            got == expect,
            "{q} (all={all}): got {got:?}, want {expect:?}"
        );
    }

    // Verify ancestor group_by produces the same groups and counts.
    let filter = NodeFilter {
        kinds: Some(vec!["ac".into()]),
        ..Default::default()
    };
    let agg = Aggregate::GroupBy(vec![
        Key::Ancestor {
            kind: "domain".into(),
            sent: "ancestor:domain".into(),
        },
        Key::Status,
    ]);
    let counts = store::count_objects(&pool, &ws, "bot", &filter, &agg, false).await?;
    let g = counts["groups"].as_array().context("groups")?;
    ensure!(
        counts["total"] == 2
            && g.len() == 2
            && g[0]["ancestor:domain"] == "domain:d1"
            && g[0]["count"] == 1
            && g[1]["ancestor:domain"] == "domain:d2"
            && g[1]["count"] == 1,
        "{counts}"
    );
    Ok(())
}
