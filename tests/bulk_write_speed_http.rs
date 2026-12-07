//! The speed of a bulk record over POST /api/write: 64 criteria with 100 test nodes each,
//! 150 earlier reports of every test, and one record of 6500 results (6400 bound, 100 names
//! of no present test node), with the env dimension of the production profile. The reply
//! comes in less than 500 ms, and the statuses of the record follow it.
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::time::Instant;

const CRITERIA: usize = 64;
const TESTS: usize = 100;
const HISTORY: i64 = 150;

/// 64 criteria under requirement:r with 100 test nodes each, saved in batches of 100.
async fn tree(w: &record_world::World) -> Result<Vec<String>> {
    let mut ops: Vec<Value> = (0..CRITERIA).map(|c| json!({"command":{"op":"save_object","kind":"ac","id":format!("c{c:02}"),"revision":0,"parent":"requirement:r","data":{"title":format!("Criterion {c}"),"owner":"owner"},"reason":"Seed"}})).collect();
    for c in 0..CRITERIA {
        for t in 0..TESTS {
            ops.push(json!({"command":{"op":"save_object","kind":"test","id":format!("t{c:02}x{t:03}"),"revision":0,"parent":format!("ac:c{c:02}"),"data":{"title":format!("Test {c} {t}"),"owner":"owner"},"reason":"Seed"}}));
        }
    }
    for (n, part) in ops.chunks(100).enumerate() {
        let args = json!({"request_id":format!("seed-{n}"),"operations":part});
        w.mcp(&w.bot, "joppa_batch", args)
            .await?
            .map_err(anyhow::Error::msg)?;
    }
    Ok((0..CRITERIA)
        .flat_map(|c| (0..TESTS).map(move |t| format!("test:t{c:02}x{t:03}")))
        .collect())
}

/// 150 earlier default-branch reports with a pass of every test node, on env dev, prod or
/// staging in turn.
async fn history(w: &record_world::World, tests: &[String]) -> Result<()> {
    let client = w.pool.get().await?;
    let sql = "WITH r AS (INSERT INTO joppa.test_reports(workspace,commit_sha,commit_time,commit_order,branch,default_branch,dirty,full_run,uploader,stamp_hash,junit,recorded) SELECT $1,lpad(to_hex(g),40,'0'),NULL,g,'record',true,false,false,'bot',md5(g::text),'',true FROM generate_series(1,$2::bigint) g RETURNING id) INSERT INTO joppa.test_results(report_id,address,status,fields) SELECT r.id,t,'pass',jsonb_build_object('env',(ARRAY['dev','prod','staging'])[1+r.id%3]) FROM r, unnest($3::text[]) t";
    client.execute(sql, &[&w.ws, &HISTORY, &tests]).await?;
    Ok(())
}

/// Turn on key writes and the env dimension of the production profile, and give a write key.
async fn key(w: &record_world::World) -> Result<String> {
    let tree = joppa::store::tree_schema(&w.pool, &w.ws, "owner", None).await?;
    let mut rules = tree["schema"]["test_results"].clone();
    rules["key_write"] = json!(true);
    // The env dimension of the production profile: every result reads its env field.
    let env = json!({"name":"env","type":"enum","values":["dev","prod","staging"]});
    rules["fields"].as_array_mut().context("fields")?.push(env);
    let enable = json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"filters":["env"],
        "reason":"Key write and env","test_results":rules});
    w.command(&w.owner, enable)
        .await?
        .map_err(anyhow::Error::msg)?;
    let secret = format!(
        "{}{}{}",
        joppa::write_key::KEY_PREFIX,
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let digest = joppa::digest_hex::sha256_hex(secret.as_bytes());
    joppa::store::set_write_key(&w.pool, &w.ws, "alex", &digest).await?;
    Ok(secret)
}

/// Remove the workspace and every row of it, so the 966500 rows of a run do not slow the
/// next tests of the database.
async fn purge(w: &record_world::World) -> Result<()> {
    let client = w.pool.get().await?;
    client
        .execute("SELECT joppa.purge_workspace($1)", &[&w.ws])
        .await?;
    Ok(())
}

/// POST /api/write with the write key `secret`.
async fn post(w: &record_world::World, secret: &str, body: &Value) -> Result<Value> {
    let url = format!("{}/api/write", w.root);
    Ok(w.http
        .post(url)
        .bearer_auth(secret)
        .json(body)
        .send()
        .await?
        .json()
        .await?)
}

/// The pending reports of the board row of the workspace.
async fn pending(w: &record_world::World) -> Result<Value> {
    let sql = "SELECT COALESCE(first_view->'pending_reports','null')::text FROM joppa.board_cache WHERE workspace=$1";
    let row = w.pool.get().await?.query_one(sql, &[&w.ws]).await?;
    Ok(serde_json::from_str(row.get::<_, &str>(0))?)
}

// ac:peog28xs
// test:6s7mzyhn
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn a_record_of_6500_results_answers_in_less_than_500_ms_and_the_statuses_follow() -> Result<()>
{
    let w = record_world::world(&["suite > t1"]).await?;
    let outcome = speed(&w).await;
    purge(&w).await?;
    outcome
}

async fn speed(w: &record_world::World) -> Result<()> {
    let tests = tree(w).await?;
    history(w, &tests).await?;
    let secret = key(w).await?;
    // The search rows of the 6464 new nodes come first, so no build runs during the measure.
    joppa::store::search::build_now(&w.pool, &w.ws).await?;
    // The last test of criterion c00 fails, every other bound test passes.
    let mut results: Vec<Value> = tests
        .iter()
        .map(|t| {
            let status = if t == "test:t00x099" { "fail" } else { "pass" };
            json!({"test":t,"status":status,"env":"prod"})
        })
        .collect();
    results.extend((0..100).map(|i| json!({"test":format!("test:gone{i:03}"),"status":"pass"})));
    let body = json!({"workspace":w.ws,"commit":"c".repeat(40),"results":results});
    let start = Instant::now();
    let reply: Value = w
        .http
        .post(format!("{}/api/write", w.root))
        .bearer_auth(&secret)
        .json(&body)
        .send()
        .await?
        .json()
        .await?;
    let took = start.elapsed().as_millis();
    println!("bulk-write-speed: 6500 results in {took} ms");
    ensure!(
        reply["tests"] == 6500 && reply["replayed"] == false,
        "{reply}"
    );
    let unbound = reply["unbound"].as_array().context("unbound")?;
    ensure!(unbound.len() == 100, "{reply}");
    ensure!(took < 500, "6500 results took {took} ms");
    // The statuses come after the reply: the projection of the record ends here.
    joppa::store::flush_reports(&w.pool, &w.ws).await?;
    let failed = w.object("ac:c00").await?;
    let passed = w.object("ac:c01").await?;
    ensure!(failed["status"]["tone"] == "red", "{failed}");
    ensure!(passed["status"]["tone"] == "green", "{passed}");
    Ok(())
}

// ac:peog28xs
// test:p3u8ea8u
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn a_write_and_the_catch_up_take_the_pending_statuses_of_a_record() -> Result<()> {
    let w = record_world::world(&["suite > t1"]).await?;
    let outcome = pending_taken(&w).await;
    purge(&w).await?;
    outcome
}

async fn pending_taken(w: &record_world::World) -> Result<()> {
    let secret = key(w).await?;
    let record = |commit: &str, status: &str| {
        let result = json!({"test":"suite > t1","status":status,"env":"prod"});
        json!({"workspace":w.ws,"commit":commit.repeat(40),"results":[result]})
    };
    // A failed record, then a write before any flush: the write projects the record too.
    post(w, &secret, &record("d", "fail")).await?;
    let save = json!({"op":"save_object","kind":"requirement","id":"q","revision":0,"parent":null,
        "data":{"title":"Q","owner":"owner","body":"Another rule"},"reason":"Write after a record"});
    w.command(&w.bot, save).await?.map_err(anyhow::Error::msg)?;
    let a = w.object("ac:a").await?;
    ensure!(
        a["status"]["tone"] == "red" && pending(w).await?.is_null(),
        "{a}"
    );
    // A passed record, then the catch-up of a server start projects it.
    post(w, &secret, &record("e", "pass")).await?;
    joppa::store::catch_up_statuses(&w.pool, false).await?;
    let a = w.object("ac:a").await?;
    ensure!(
        a["status"]["tone"] == "green" && pending(w).await?.is_null(),
        "{a}"
    );
    Ok(())
}
