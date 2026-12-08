use crate::{addrs, fixture, mcp_ok};
use anyhow::{Result, ensure};
use reqwest::StatusCode;
use serde_json::json;

// ac:0kxvvtql
// test:3sx70meq
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn has_parent_and_no_parent_select_by_the_direct_parent_across_reads() -> Result<()> {
    let w = fixture().await?;
    let busy = json!({"kind":"ac","data":{"stage":"to_implement"}});
    let dolber = json!({"kind":"task","data":{"stage":"to_implement"},"has_parent":busy});
    let picked = mcp_ok(&w, "joppa_objects", dolber.clone()).await?;
    assert_eq!(
        addrs(&picked),
        ["task:t1", "task:t4"],
        "the alias parent of t4 resolves"
    );
    let orphans = json!({"kind":"task","no_parent":busy});
    assert_eq!(
        addrs(&mcp_ok(&w, "joppa_objects", orphans).await?),
        ["task:t2"]
    );
    let mut count = dolber.clone();
    count["count"] = json!(true);
    assert_eq!(mcp_ok(&w, "joppa_objects", count).await?["total"], 2);
    // A root has no parent: has_parent never keeps it, no_parent always does.
    let roots = |key: &str| json!({"kind":"requirement", key: {}});
    assert!(addrs(&mcp_ok(&w, "joppa_objects", roots("has_parent")).await?).is_empty());
    let kept = addrs(&mcp_ok(&w, "joppa_objects", roots("no_parent")).await?);
    assert_eq!(kept, ["requirement:r", "requirement:r2"]);
    // Two levels together: tasks whose parent criterion has a done task.
    let nested = json!({"kind":"task","has_parent":{"kind":"ac","has_child":{"kind":"task","data":{"stage":"done"}}}});
    assert_eq!(
        addrs(&mcp_ok(&w, "joppa_objects", nested).await?),
        ["task:t1", "task:t3"]
    );
    let tiered = json!({"kind":"task","tiers":[{"has_parent":busy},{}],"fields":["address"]});
    let tiered = mcp_ok(&w, "joppa_objects", tiered).await?;
    let first: Vec<&str> = tiered["items"]
        .as_array()
        .unwrap()
        .iter()
        .take(3)
        .filter_map(|i| i["address"].as_str())
        .collect();
    ensure!(
        first == ["task:t1", "task:t3", "task:t4"],
        "tiers: {tiered}"
    );
    joppa::store::search::build_now(&w.pool, &w.ws).await?;
    let mut search = dolber.clone();
    search["query"] = json!("Item");
    let found = mcp_ok(&w, "joppa_search", search).await?;
    ensure!(addrs(&found) == ["task:t1", "task:t4"], "search: {found}");
    let q = busy.to_string();
    let url = format!("{}/api/workspaces/{}/objects", w.root, w.ws);
    let resp = w
        .http
        .get(&url)
        .bearer_auth(&w.bot)
        .query(&[("kind", "task"), ("no_parent", q.as_str())])
        .send()
        .await?;
    ensure!(resp.status() == StatusCode::OK, "http {}", resp.status());
    let body: serde_json::Value = resp.json().await?;
    ensure!(addrs(&body) == ["task:t2"], "http: {body}");
    Ok(())
}

// ac:0kxvvtql
// test:217yn3di
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn invalid_parent_filters_are_refused() -> Result<()> {
    let w = fixture().await?;
    for (args, expected) in [
        (
            json!({"has_parent":[]}),
            "has_parent takes a filter object or 1 to 10 filter objects",
        ),
        (
            json!({"no_parent":{"parent":"ac:ac1"}}),
            "no_parent cannot set parent",
        ),
        (
            json!({"has_parent":{"depth":2}}),
            "has_parent cannot set depth",
        ),
        (
            json!({"has_parent":{"tiers":[{}]}}),
            "has_parent cannot set tiers",
        ),
        (
            json!({"has_parent":{"has_parent":{"has_child":{}}}}),
            "parent filters nest at most 2 levels",
        ),
    ] {
        let err = w.mcp(&w.bot, "joppa_objects", args).await?.unwrap_err();
        ensure!(err.contains(expected), "expected `{expected}`, got `{err}`");
    }
    Ok(())
}
