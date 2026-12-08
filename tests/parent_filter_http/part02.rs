use crate::{fixture, mcp_ok};
use anyhow::{Result, ensure};
use serde_json::json;

// ac:sdu3g7o7
// test:kt15w6t8
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn group_by_the_parent_stage_and_the_nearest_ancestor() -> Result<()> {
    let w = fixture().await?;
    let by = |keys: serde_json::Value| json!({"kind":"task","group_by":keys});
    let stage = mcp_ok(&w, "joppa_objects", by(json!(["parent.data.stage"]))).await?;
    let want = json!([{"parent.data.stage":"done","count":1},{"parent.data.stage":"to_implement","count":3}]);
    ensure!(stage["groups"] == want && stage["total"] == 4, "{stage}");
    let up = mcp_ok(&w, "joppa_objects", by(json!(["ancestor:requirement"]))).await?;
    let want = json!([{"ancestor:requirement":"requirement:r","count":3},{"ancestor:requirement":"requirement:r2","count":1}]);
    ensure!(up["groups"] == want, "{up}");
    let both = by(json!(["ancestor:requirement", "parent.data.stage"]));
    let both = mcp_ok(&w, "joppa_objects", both).await?;
    ensure!(
        both["groups"].as_array().is_some_and(|g| g.len() == 3),
        "{both}"
    );
    // A root has no parent and no ancestor: both keys group as null.
    let roots =
        json!({"kind":"requirement","group_by":["ancestor:requirement","parent.data.stage"]});
    let roots = mcp_ok(&w, "joppa_objects", roots).await?;
    let want = json!([{"ancestor:requirement":null,"parent.data.stage":null,"count":2}]);
    ensure!(roots["groups"] == want, "{roots}");
    let err = w
        .mcp(&w.bot, "joppa_objects", by(json!(["ancestor:"])))
        .await?
        .unwrap_err();
    ensure!(err.contains("group_by key ancestor: is unknown"), "{err}");
    Ok(())
}
