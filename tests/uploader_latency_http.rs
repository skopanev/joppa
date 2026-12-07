//! Regression suite for Finik test uploader latency and projection parity (ac:uploader-sub5s).
#[path = "common/dims_tree.rs"]
mod dims_tree;
#[path = "common/fake_spaces.rs"]
mod fake_spaces;
#[path = "common/serve.rs"]
mod serve;

use anyhow::{Context, Result, ensure};
use dims_tree::{Pool, batch, node, stored, tree};
use joppa::{probe, store};
use serde_json::{Value, json};
use std::time::Instant;

type Row5 = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn test_pool() -> Result<(Pool, String)> {
    let url = std::env::var("JOPPA_TEST_DATABASE_URL")?;
    let pool = store::pool(&url)?;
    let db: String = pool
        .get()
        .await?
        .query_one("SELECT current_database()", &[])
        .await?
        .get(0);
    ensure!(
        db.starts_with("joppa_test"),
        "isolated test database required"
    );
    store::migrate(&pool).await?;
    Ok((pool, url))
}

async fn enable_key_write_and_mint(pool: &Pool, ws: &str) -> Result<String> {
    let schema = store::tree_schema(pool, ws, "owner", None).await?;
    let mut rules = schema["schema"]["test_results"].clone();
    rules["key_write"] = json!(true);
    let op = json!({
        "op": "set_tree_schema", "revision": schema["schema"]["revision"],
        "filters": ["env"], "test_results": rules, "reason": "Enable write key uploads"
    });
    batch(pool, ws, vec![op]).await?;
    let a = uuid::Uuid::new_v4().simple();
    let b = uuid::Uuid::new_v4().simple();
    let secret = format!("{}{a}{b}", joppa::write_key::KEY_PREFIX);
    let digest = joppa::digest_hex::sha256_hex(secret.as_bytes());
    store::set_write_key(pool, ws, "owner", &digest).await?;
    Ok(secret)
}

async fn all_projected(pool: &Pool, ws: &str) -> Result<Vec<Row5>> {
    let sql = "SELECT o.address,o.dims::text,o.dim_tones::text,o.test_status::text,o.rollup::text
        FROM joppa.objects o
        WHERE o.workspace=COALESCE((SELECT workspace FROM joppa.workspace_aliases WHERE name=$1),$1)
        ORDER BY o.address";
    let rows = pool.get().await?.query(sql, &[&ws]).await?;
    Ok(rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect())
}

async fn mcp_call(
    http: &reqwest::Client,
    root: &str,
    token: &str,
    name: &str,
    args: Value,
) -> Result<(Value, u128)> {
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
    let start = Instant::now();
    let req = http
        .post(format!("{root}/mcp"))
        .bearer_auth(token)
        .json(&body);
    let reply: Value = req.send().await?.error_for_status()?.json().await?;
    let ms = start.elapsed().as_millis();
    ensure!(reply["result"]["isError"] != true, "{name} failed: {reply}");
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .context("missing text")?;
    Ok((serde_json::from_str(text)?, ms))
}

// test:upl01sub5
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn uploader_pages_1620_tests_and_records_200_results_over_6000_reports_under_5_seconds()
-> Result<()> {
    let (pool, url) = test_pool().await?;
    let (ws, _) = tree(&pool, 6, 9).await?;
    let write_key = enable_key_write_and_mint(&pool, &ws).await?;
    let seed = "INSERT INTO joppa.test_reports(workspace,commit_sha,commit_order,branch,default_branch,dirty,full_run,uploader,stamp_hash,junit,recorded)
        SELECT COALESCE((SELECT workspace FROM joppa.workspace_aliases WHERE name=$1),$1),
               lpad(to_hex(g),40,'0'), g, 'record', true, false, false, 'owner', lpad(to_hex(g),64,'a'), '', true
        FROM generate_series(1, 6000) g";
    pool.get().await?.execute(seed, &[&ws]).await?;

    let dir = std::env::temp_dir().join(format!("joppa-upl-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir)?;
    let tokens = dir.join("tokens.json");
    std::fs::write(
        &tokens,
        json!({ uuid::Uuid::new_v4().simple().to_string(): "owner" }).to_string(),
    )?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let root = format!("http://127.0.0.1:{port}");
    let _server = serve::start(&url, &tokens, port).await?;
    let http = reqwest::Client::new();

    let (mut addresses, mut cursor, mut pages) = (Vec::new(), None::<String>, 0usize);
    loop {
        let mut args = json!({"kind": "test", "fields": ["title", "status"], "limit": 100});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let (page, ms) = mcp_call(&http, &root, &write_key, "joppa_objects", args).await?;
        ensure!(ms < 5_000, "joppa_objects page {pages} took {ms} ms");
        ensure!(page["total"] == 1620, "unexpected total: {page}");
        for item in page["items"].as_array().context("items")? {
            addresses.push(item["address"].as_str().context("address")?.to_owned());
        }
        pages += 1;
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    ensure!(
        pages == 17 && addresses.len() == 1620,
        "pages={pages} len={}",
        addresses.len()
    );
    let mut sorted = addresses.clone();
    sorted.sort();
    sorted.dedup();
    ensure!(
        addresses == sorted,
        "paged addresses were neither sorted nor unique"
    );

    let envs = ["dev", "prod", "stage"];
    for (idx, chunk) in addresses.chunks(200).take(2).enumerate() {
        let results: Vec<Value> = chunk
            .iter()
            .enumerate()
            .map(|(i, a)| json!({"test":a,"status":if i % 19 == 0 {"fail"} else {"pass"},"env":envs[(i + idx) % 3]}))
            .collect();
        let args = json!({"commit": "abcdef1234567890", "results": results});
        let (reply, ms) = mcp_call(&http, &root, &write_key, "joppa_record_results", args).await?;
        ensure!(ms < 5_000, "joppa_record_results chunk {idx} took {ms} ms");
        ensure!(
            reply["tests"] == 200 && reply["unbound"] == json!([]),
            "reply: {reply}"
        );
    }

    let before = all_projected(&pool, &ws).await?;
    store::catch_up_statuses(&pool, true).await?;
    ensure!(
        before == all_projected(&pool, &ws).await?,
        "delta diverged from full rebuild"
    );
    Ok(())
}

// test:upl02delt
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn new_parent_and_child_batch_with_dimension_uses_delta_and_fail_wins_boundary_holds()
-> Result<()> {
    let (pool, _) = test_pool().await?;
    let (ws, _) = tree(&pool, 1, 2).await?;
    let (reb0, del0) = (probe::read(&probe::REBUILD), probe::read(&probe::DELTA));

    let mut ac = node("ac", "fresh1", Some("requirement:d0c0r0".into()));
    ac["data"]["env"] = json!("dev");
    ac["data"]["stage"] = json!("doing");
    let mut t = node("test", "fresh1t", Some("ac:fresh1".into()));
    t["data"]["title"] = json!("Fresh test scenario");
    batch(&pool, &ws, vec![ac, t]).await?;
    ensure!(probe::read(&probe::REBUILD) == reb0 && probe::read(&probe::DELTA) == del0 + 1);

    let fail =
        json!({"commit":"1111111","results":[{"test":"test:fresh1t","status":"fail","env":"dev"}]});
    let pass1 =
        json!({"commit":"1111111","results":[{"test":"test:fresh1t","status":"pass","env":"dev"}]});
    store::record_results(&pool, &ws, "owner", &fail).await?;
    store::record_results(&pool, &ws, "owner", &pass1).await?;
    ensure!(store::test_status(&pool, &ws, "owner", "ac:fresh1").await?["status"] == "red");

    let pass2 =
        json!({"commit":"2222222","results":[{"test":"test:fresh1t","status":"pass","env":"dev"}]});
    store::record_results(&pool, &ws, "owner", &pass2).await?;
    ensure!(store::test_status(&pool, &ws, "owner", "ac:fresh1").await?["status"] == "green");

    let written = stored(&pool, &ws).await?;
    store::catch_up_statuses(&pool, true).await?;
    ensure!(
        written == stored(&pool, &ws).await?,
        "dimension tones diverged"
    );
    Ok(())
}
