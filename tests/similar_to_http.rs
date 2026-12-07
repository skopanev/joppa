//! requirement:11o57fww over a real server and a test provider: joppa_search with
//! similar_to gives the live nodes nearest to one node, with a score, a threshold, pages and
//! node filters, and refuses a wrong mode. The provider gives each text a unit vector on the
//! dimension of its first keyword, so a score is 1 for the same keyword and 0 otherwise. The
//! tests run one at a time, because each server indexes every pending row of the database.
#[path = "common/similar_world.rs"]
mod similar_world;
use anyhow::{Result, ensure};
use serde_json::json;
use similar_world::{SERIAL, hits, setup, world};
use std::sync::atomic::Ordering;

// ac:sy5rrllu test:rcjruqcu
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn similar_to_a_renewal_plan_ranks_the_12_month_extension_first_with_score_1() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let s = setup().await?;
    let reply = s.similar(json!({"similar_to":"domain:plans"})).await?;
    let got = hits(&reply);
    // The node itself and the archived gift are not results. The same keyword scores 1.
    let want = vec![
        ("domain:extend".to_owned(), 1.0),
        ("domain:bill".to_owned(), 0.0),
    ];
    ensure!(got == want, "{reply}");
    let first = &reply["items"][0];
    let mut keys: Vec<&String> = first
        .as_object()
        .map(|m| m.keys().collect())
        .unwrap_or_default();
    keys.sort();
    ensure!(keys == ["address", "score", "title"], "{reply}");
    ensure!(
        first["title"] == "Extend membership for 12 months",
        "{reply}"
    );
    ensure!(reply.get("next_cursor").is_none(), "{reply}");
    // The public item ID of plans names its workspace, so no workspace is needed, also with
    // all_workspaces: the bot reads many workspaces of the shared database.
    let found = world::http_search(&s.server.root, "bot", &s.ws, &[("q", "domain:plans")]).await?;
    let item = found["items"][0]["system_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let root = &s.server.root;
    let by_id = json!({"similar_to":item,"min_score":1});
    let reply = world::mcp(root, "bot", "joppa_search", by_id).await?;
    ensure!(
        hits(&reply) == vec![("domain:extend".to_owned(), 1.0)],
        "{item}: {reply}"
    );
    // Every page of the renewal twins of this run: the own plans never shows, the own extend
    // does. The run filter keeps the pages small in a shared database that grows.
    let mut own = vec![];
    let mut cursor = json!(null);
    loop {
        let args = json!({"similar_to":item,"all_workspaces":true,"min_score":1,
            "data":{"run":s.ws},"cursor":cursor});
        let page = world::mcp(root, "bot", "joppa_search", args).await?;
        let items = page["items"].as_array().cloned().unwrap_or_default();
        own.extend(
            items
                .into_iter()
                .filter(|i| i["workspace"] == s.ws.as_str()),
        );
        cursor = page["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    let own: Vec<&serde_json::Value> = own.iter().map(|i| &i["address"]).collect();
    ensure!(own == ["domain:extend"], "{own:?}");
    Ok(())
}

// ac:sy5rrllu test:vbm8ttuo
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn min_score_1_keeps_only_the_equal_renewal_and_a_page_of_1_gives_a_cursor() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let s = setup().await?;
    let exact = s
        .similar(json!({"similar_to":"domain:plans","min_score":1}))
        .await?;
    ensure!(
        hits(&exact) == vec![("domain:extend".to_owned(), 1.0)],
        "{exact}"
    );
    let none = s
        .similar(json!({"similar_to":"domain:bill","min_score":0.5}))
        .await?;
    ensure!(none == json!({"items":[]}), "{none}");
    let first = s
        .similar(json!({"similar_to":"domain:plans","limit":1}))
        .await?;
    ensure!(
        hits(&first).len() == 1 && first["next_cursor"] == "1",
        "{first}"
    );
    let next = s
        .similar(json!({"similar_to":"domain:plans","limit":1,"cursor":"1"}))
        .await?;
    ensure!(
        hits(&next) == vec![("domain:bill".to_owned(), 0.0)],
        "{next}"
    );
    ensure!(next.get("next_cursor").is_none(), "{next}");
    Ok(())
}

// ac:sy5rrllu test:ij0xyvie
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn a_kind_filter_and_fields_shape_the_hits_of_the_invoice_node() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let s = setup().await?;
    let other = s
        .similar(json!({"similar_to":"domain:bill","kind":"capability"}))
        .await?;
    ensure!(other == json!({"items":[]}), "{other}");
    // The sorted keys of each hit of a reply.
    let keys = |reply: &serde_json::Value| -> Vec<Vec<String>> {
        let items = reply["items"].as_array().cloned().unwrap_or_default();
        let sorted = |i: &serde_json::Value| {
            let mut k: Vec<String> = i
                .as_object()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            k.sort();
            k
        };
        items.iter().map(sorted).collect()
    };
    let cases = [
        (
            json!({"kind":["domain"],"fields":[]}),
            vec!["address", "score"],
        ),
        (
            json!({"fields":["excerpt","revision","status"]}),
            vec!["address", "excerpt", "revision", "score", "status"],
        ),
    ];
    for (mut args, want) in cases {
        args["similar_to"] = json!("domain:bill");
        let reply = s.similar(args.clone()).await?;
        ensure!(hits(&reply).len() == 2, "{args}: {reply}");
        ensure!(keys(&reply).iter().all(|k| *k == want), "{args}: {reply}");
    }
    // Every readable workspace: the shared test database holds others with the same texts,
    // so the shape counts, and the node itself stays out while its twins elsewhere count.
    let args = json!({"similar_to":"domain:bill","all_workspaces":true,"limit":25});
    let all = s.similar(args).await?;
    let want = ["address", "score", "title", "workspace"];
    ensure!(keys(&all).iter().all(|k| *k == want), "{all}");
    let items = all["items"].as_array().cloned().unwrap_or_default();
    let own =
        |i: &&serde_json::Value| i["workspace"] == s.ws.as_str() && i["address"] == "domain:bill";
    ensure!(items.len() >= 2 && !items.iter().any(|i| own(&i)), "{all}");
    let revision = s
        .similar(json!({"similar_to":"domain:bill","fields":["revision"]}))
        .await?;
    ensure!(revision["items"][0]["revision"] == 1, "{revision}");
    Ok(())
}

// ac:sy5rrllu test:phb5nx0a
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn similar_to_refuses_both_modes_no_mode_a_lone_threshold_and_the_archived_gift() -> Result<()>
{
    let _serial = SERIAL.lock().await;
    let s = setup().await?;
    let cases = [
        (
            json!({"similar_to":"domain:plans","query":"renewal"}),
            "send query or similar_to, not both",
        ),
        (json!({}), "send query or similar_to"),
        (
            json!({"query":"renewal","min_score":0.5}),
            "min_score needs similar_to",
        ),
        (
            json!({"similar_to":"domain:plans","all_versions":true}),
            "similar_to reads live nodes only: remove all_versions",
        ),
        (
            json!({"similar_to":"domain:plans","min_score":1.5}),
            "min_score must be a number from 0 to 1",
        ),
        (
            json!({"similar_to":"domain:gift"}),
            "similar_to domain:gift is not a live node",
        ),
        (
            json!({"similar_to":"domain:none"}),
            "similar_to domain:none is not a live node",
        ),
    ];
    for (args, error) in cases {
        let got = s
            .similar(args.clone())
            .await
            .expect_err("refused")
            .to_string();
        ensure!(got == format!("joppa_search: {error}"), "{args}: {got}");
        ensure!(!error.contains(';'), "{error}");
    }
    // Query mode keeps its default page and its hits without a score.
    let words = s.similar(json!({"query":"renewal"})).await?;
    ensure!(
        hits(&words).iter().all(|(_, score)| *score == -1.0),
        "{words}"
    );
    Ok(())
}

// ac:sy5rrllu test:im64bygp
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn a_new_node_without_a_vector_gets_one_at_once_or_a_retry_refusal() -> Result<()> {
    let _serial = SERIAL.lock().await;
    let s = setup().await?;
    s.fake.down.store(true, Ordering::SeqCst);
    s.save("fresh", "Renewal reminder 7 days before").await?;
    let got = s
        .similar(json!({"similar_to":"domain:fresh"}))
        .await
        .expect_err("down");
    let want = "joppa_search: no vector for domain:fresh yet: retry later";
    ensure!(got.to_string() == want, "{got}");
    s.fake.down.store(false, Ordering::SeqCst);
    let reply = s
        .similar(json!({"similar_to":"domain:fresh","min_score":1}))
        .await?;
    let want = vec![
        ("domain:extend".to_owned(), 1.0),
        ("domain:plans".to_owned(), 1.0),
    ];
    ensure!(hits(&reply) == want, "{reply}");
    Ok(())
}
