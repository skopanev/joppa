use crate::{addrs, fixture, mcp_ok};
use anyhow::{Result, ensure};
use reqwest::StatusCode;
use serde_json::json;

// test:dnzhas45
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn has_child_and_no_child_select_parents_ignore_archived_children_and_resolve_aliases()
-> Result<()> {
    let w = fixture().await?;
    let active = json!({"kind":"task","data_any":{"stage":["in_progress","done"]}});
    let unclaimed = mcp_ok(&w, "joppa_objects", json!({"kind":"ac","no_child":active})).await?;
    assert_eq!(addrs(&unclaimed), vec!["ac:ac1", "ac:ac2", "ac:ac3"]);

    let claimed = mcp_ok(&w, "joppa_objects", json!({"kind":"ac","has_child":active})).await?;
    assert_eq!(addrs(&claimed), vec!["ac:ac4"]);

    let archived_child =
        json!({"kind":"task","status":"purple","data_any":{"stage":["in_progress"]}});
    let with_archived = mcp_ok(
        &w,
        "joppa_objects",
        json!({"kind":"ac","all_versions":true,"has_child":archived_child}),
    )
    .await?;
    assert_eq!(addrs(&with_archived), vec!["ac:ac2"]);
    Ok(())
}

// test:fpzxdc29
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn child_filters_compose_with_counts_tiers_search_and_http_queries() -> Result<()> {
    let w = fixture().await?;
    let active = json!({"kind":"task","data_any":{"stage":["in_progress","done"]}});
    let count = mcp_ok(
        &w,
        "joppa_objects",
        json!({"kind":"ac","no_child":active,"count":true}),
    )
    .await?;
    assert_eq!(count["total"], 3);

    let grouped = mcp_ok(
        &w,
        "joppa_objects",
        json!({"kind":"ac","no_child":active,"group_by":["kind"]}),
    )
    .await?;
    assert_eq!(grouped["total"], 3);

    let tiered = mcp_ok(
        &w,
        "joppa_objects",
        json!({"kind":"ac","tiers":[{"has_child":active},{}]}),
    )
    .await?;
    assert_eq!(addrs(&tiered), vec!["ac:ac4", "ac:ac1", "ac:ac2", "ac:ac3"]);

    joppa::store::search::build_now(&w.pool, &w.ws).await?;
    let search = mcp_ok(
        &w,
        "joppa_search",
        json!({"query":"Alpha criterion","kind":"ac","no_child":active}),
    )
    .await?;
    let mut hits = addrs(&search);
    hits.sort();
    assert_eq!(hits, vec!["ac:ac1", "ac:ac2", "ac:ac3"]);

    let active_q = active.to_string();
    let resp = w
        .http
        .get(format!("{}/api/workspaces/{}/objects", w.root, w.ws))
        .bearer_auth(&w.bot)
        .query(&[("kind", "ac"), ("no_child", active_q.as_str())])
        .send()
        .await?;
    ensure!(
        resp.status() == StatusCode::OK,
        "http objects status {}",
        resp.status()
    );
    assert_eq!(
        addrs(&resp.json().await?),
        vec!["ac:ac1", "ac:ac2", "ac:ac3"]
    );

    let sresp = w
        .http
        .get(format!("{}/api/workspaces/{}/search", w.root, w.ws))
        .bearer_auth(&w.bot)
        .query(&[
            ("q", "Alpha criterion"),
            ("kind", "ac"),
            ("has_child", active_q.as_str()),
        ])
        .send()
        .await?;
    ensure!(
        sresp.status() == StatusCode::OK,
        "http search status {}",
        sresp.status()
    );
    assert_eq!(addrs(&sresp.json().await?), vec!["ac:ac4"]);
    Ok(())
}
