//! ac:kov2g7y8 (requirement:board-graph): joppa_help with section objects names the Flow link of
//! one flow and the node parameter that picks one node, next to the board link of an object.
#[path = "common/record_world.rs"]
mod record_world;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

// ac:kov2g7y8
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn joppa_help_teaches_the_flow_link_of_a_node() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let (mut objects, mut cursor) = (String::new(), Value::Null);
    loop {
        let mut args = json!({"section":"objects"});
        if !cursor.is_null() {
            args["cursor"] = cursor.clone();
        }
        let (_, rpc) = w.mcp_raw(Some(&w.bot), "joppa_help", args).await?;
        ensure!(rpc.to_string().len() <= 8192, "help reply over 8 KB: {rpc}");
        let page: Value = serde_json::from_str(
            rpc["result"]["content"][0]["text"]
                .as_str()
                .context("help text")?,
        )?;
        objects.push_str(page["objects"].as_str().unwrap_or_default());
        match page.get("next_cursor") {
            Some(next) if next.is_string() => cursor = next.clone(),
            _ => break,
        }
    }
    ensure!(!objects.is_empty(), "joppa_help gives no objects text");
    for text in [
        "/?workspace=WORKSPACE&view=flow&relation=KEY",
        "&node=ADDRESS",
        "public item ID",
        "/?workspace=WORKSPACE&object=ADDRESS",
    ] {
        ensure!(
            objects.contains(text),
            "joppa_help does not give {text:?}: {objects}"
        );
    }
    Ok(())
}
