//! Black-box MCP and HTTP tests for changed, empty, and filled filters (ac:nj6lu2qg, ac:msaue4cc).
#[allow(dead_code)]
#[path = "common/node_filter_world.rs"]
mod node_filter_world;
#[path = "common/record_world.rs"]
mod record_world;
use anyhow::{Context, Result, ensure};
use joppa::store;
use node_filter_world::http as http_ok;
use record_world::World;
use serde_json::{Value, json};
use std::time::Duration;

fn pairs(args: &Value) -> Vec<(String, String)> {
    args.as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| match v {
            Value::String(s) => (k.clone(), s.clone()),
            Value::Array(a) if !a.is_empty() && a.iter().all(Value::is_string) => {
                let joined = a
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(",");
                (k.clone(), joined)
            }
            other => (k.clone(), other.to_string()),
        })
        .collect()
}

async fn http_err(w: &World, query: &[(&str, &str)]) -> Result<String> {
    let url = format!("{}/api/workspaces/{}/objects", w.root, w.ws);
    let reply = w
        .http
        .get(url)
        .bearer_auth(&w.bot)
        .query(query)
        .send()
        .await?;
    let (code, text) = (reply.status().as_u16(), reply.text().await?);
    ensure!(
        (400..500).contains(&code),
        "expected 4xx, got {code}: {text}"
    );
    Ok(text)
}

fn addrs(reply: &Value, ordered: bool) -> Vec<String> {
    let mut out: Vec<String> = reply["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            i["address"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| Some(format!("{}:{}", i["kind"].as_str()?, i["id"].as_str()?)))
        })
        .collect();
    if !ordered {
        out.sort();
    }
    out
}

async fn same_four(w: &World, filters: Value, word: &str) -> Result<Vec<String>> {
    let mcp_list = w
        .mcp(&w.bot, "joppa_objects", filters.clone())
        .await?
        .map_err(anyhow::Error::msg)?;
    let q = pairs(&filters);
    let web_list = http_ok(w, "objects", &q).await?;
    let mut sq = q;
    sq.push(("q".into(), word.into()));
    let web_search = http_ok(w, "search", &sq).await?;
    let all = [
        addrs(&mcp_list, false),
        addrs(&web_list, false),
        addrs(&web_search, false),
    ];
    ensure!(
        all.iter().all(|a| *a == all[0]) && mcp_list["total"] == all[0].len(),
        "{filters}: {all:?}"
    );
    Ok(all[0].clone())
}

async fn mark_time(w: &World) -> Result<String> {
    tokio::time::sleep(Duration::from_millis(30)).await;
    let sql =
        "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')";
    let stamp: String = w.pool.get().await?.query_one(sql, &[]).await?.get(0);
    tokio::time::sleep(Duration::from_millis(10)).await;
    Ok(stamp)
}

include!("read_filters_http/part01.rs");
include!("read_filters_http/part02.rs");
