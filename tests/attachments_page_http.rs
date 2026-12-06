//! requirement:read-contract over a real server: joppa_attachments pages signed files within
//! 8192 wire bytes by limit and cursor, and refuses limit 0 and 101.
#[path = "common/http_command.rs"]
mod http_command;
#[path = "common/record_world.rs"]
mod record_world;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

const CEILING: &str =
    "reply exceeds 8 KB: narrow the request with fields, fewer addresses or cursor";

async fn files(w: &record_world::World, hash: &Value, size: &Value) -> Result<()> {
    let long = "evidence-".repeat(27);
    for i in 0..300 {
        let op = json!({"op":"attach","target":"ac:a","id":format!("f{i:03}"),
            "name":format!("{long}{i:03}.txt"),"content_type":"text/plain","size":size,
            "hash":hash});
        http_command::ok(w, &w.bot, op).await?;
    }
    Ok(())
}

fn at(file: &Value) -> String {
    let at = if file["at"].is_null() {
        &file["created_at"]
    } else {
        &file["at"]
    };
    at.as_str().unwrap_or_default().to_owned()
}

async fn walk_attachments(w: &record_world::World, limit: Option<u64>) -> Result<Vec<Value>> {
    let (mut seen, mut cursor) = (Vec::new(), Value::Null);
    for _ in 0..100 {
        let mut args = json!({"workspace":w.ws,"target":"ac:a"});
        if let Some(n) = limit {
            args["limit"] = json!(n);
        }
        if !cursor.is_null() {
            args["cursor"] = cursor.clone();
        }
        let (code, rpc) = w.mcp_raw(Some(&w.bot), "joppa_attachments", args).await?;
        let wire = rpc.to_string();
        ensure!(
            code == 200 && rpc["result"]["isError"] != true && wire.len() <= 8192,
            "{} bytes: {rpc}",
            wire.len()
        );
        let page: Value = serde_json::from_str(
            rpc["result"]["content"][0]["text"]
                .as_str()
                .context("text")?,
        )?;
        let list = page["files"].as_array().cloned().context("files")?;
        ensure!(!list.is_empty(), "empty page: {page}");
        seen.extend(list);
        match page.get("next_cursor") {
            Some(next) if next.is_string() => cursor = next.clone(),
            _ => return Ok(seen),
        }
    }
    anyhow::bail!("attachment cursor did not terminate")
}

// ac:jn3hjrnu
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn joppa_attachments_pages_files_and_refuses_a_reply_above_256_kb() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let save = json!({"op":"save_object","kind":"ac","id":"b","revision":0,"parent":"requirement:r",
        "data":{"title":"B","owner":"owner"},"reason":"Create"});
    w.command(&w.bot, save).await?.map_err(anyhow::Error::msg)?;
    let mut stored = Value::Null;
    for name in ["one.txt", "two.txt"] {
        let file = json!({"target":"ac:b","filename":name,"content":format!("Evidence {name}")});
        stored = w
            .mcp(&w.bot, "joppa_attach", file)
            .await?
            .map_err(anyhow::Error::msg)?;
    }
    files(&w, &stored["file"]["hash"], &stored["file"]["size"]).await?;
    let (_, b_rpc) = w
        .mcp_raw(
            Some(&w.bot),
            "joppa_attachments",
            json!({"workspace":w.ws,"target":"ac:b"}),
        )
        .await?;
    ensure!(b_rpc.to_string().len() <= 8192, "{b_rpc}");
    let b: Value = serde_json::from_str(b_rpc["result"]["content"][0]["text"].as_str().unwrap())?;
    ensure!(
        b["files"].as_array().map(Vec::len) == Some(2) && b.get("next_cursor").is_none(),
        "{b}"
    );
    for limit in [None, Some(100)] {
        let seen = walk_attachments(&w, limit).await?;
        let times: Vec<String> = seen.iter().map(at).collect();
        ensure!(
            seen.len() == 300 && times.windows(2).all(|t| t[0] >= t[1]),
            "limit {limit:?}: {}",
            seen.len()
        );
        let mut ids: Vec<&str> = seen.iter().filter_map(|f| f["id"].as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        ensure!(ids.len() == 300, "{} distinct files", ids.len());
    }
    for limit in [0, 101] {
        let reply = w
            .mcp(
                &w.bot,
                "joppa_attachments",
                json!({"target":"ac:a","limit":limit}),
            )
            .await?;
        ensure!(reply.is_err(), "limit {limit}: {reply:?}");
    }
    Ok(())
}

// ac:jn3hjrnu
#[test]
fn a_reply_text_with_a_files_list_above_256_kb_is_refused() {
    let file = json!({"name":"x".repeat(1000)});
    let files = json!({"files": vec![file.clone(); 10]});
    let items = json!({"items": vec![file; 10]});
    for reply in [files, items] {
        let refused = joppa::mcp_lean::text(&reply).map_err(|e| e.to_string());
        assert_eq!(refused, Err(CEILING.to_owned()));
    }
    let small = json!({"files":[{"name":"a.txt"}]});
    assert!(joppa::mcp_lean::text(&small).is_ok());
}
