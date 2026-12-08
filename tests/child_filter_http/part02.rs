use crate::{addrs, fixture, mcp_ok};
use anyhow::{Result, ensure};
use serde_json::json;

// test:oarr19vt
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn child_filter_lists_empty_object_and_two_level_nesting_work() -> Result<()> {
    let w = fixture().await?;
    let both = mcp_ok(
        &w,
        "joppa_objects",
        json!({"kind":"ac","has_child":[{"kind":"task"},{"kind":"test"}]}),
    )
    .await?;
    assert_eq!(addrs(&both), vec!["ac:ac3"]);

    let neither = mcp_ok(
        &w,
        "joppa_objects",
        json!({"kind":"ac","no_child":[{"kind":"task"},{"kind":"test"}]}),
    )
    .await?;
    assert_eq!(addrs(&neither), vec!["ac:ac1", "ac:ac2"]);

    let leaves = mcp_ok(&w, "joppa_objects", json!({"kind":"ac","no_child":{}})).await?;
    assert_eq!(addrs(&leaves), vec!["ac:ac1", "ac:ac2"]);

    let reqs = mcp_ok(
        &w,
        "joppa_objects",
        json!({"kind":"requirement","has_child":{"kind":"ac","no_child":{"kind":"task"}}}),
    )
    .await?;
    assert_eq!(addrs(&reqs), vec!["requirement:r"]);
    Ok(())
}

// test:pr5kgqmm
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn invalid_child_filters_and_incompatible_read_modes_are_refused() -> Result<()> {
    let w = fixture().await?;
    for (args, expected) in [
        (
            json!({"has_child":[]}),
            "has_child takes a filter object or 1 to 10 filter objects",
        ),
        (
            json!({"no_child":vec![json!({}); 11]}),
            "no_child takes a filter object or 1 to 10 filter objects",
        ),
        (
            json!({"has_child":["task"]}),
            "each has_child item must be a filter object",
        ),
        (
            json!({"has_child":{"parent":"ac:ac1"}}),
            "has_child cannot set parent",
        ),
        (json!({"no_child":{"depth":2}}), "no_child cannot set depth"),
        (
            json!({"has_child":{"tiers":[{}]}}),
            "has_child cannot set tiers",
        ),
        (
            json!({"has_child":{"has_child":{"no_child":{}}}}),
            "child filters nest at most 2 levels",
        ),
        (
            json!({"address":"ac:ac1","no_child":{"kind":"task"}}),
            "address cannot be combined with list filters",
        ),
        (
            json!({"in_relation":"related","has_child":{"kind":"task"}}),
            "in_relation takes only fields, limit and cursor",
        ),
    ] {
        let err = w.mcp(&w.bot, "joppa_objects", args).await?.unwrap_err();
        ensure!(err.contains(expected), "expected `{expected}`, got `{err}`");
    }
    Ok(())
}
