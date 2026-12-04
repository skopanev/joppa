//! Black-box MCP and HTTP tests for multi-value parent, owner, and assignee filters
//! plus joppa_search filter parity and tools/list ceiling (ac:vqru4rkb).
#[allow(dead_code)]
#[path = "common/node_filter_world.rs"]
mod node_filter_world;
#[path = "common/record_world.rs"]
mod record_world;
use anyhow::{Context, Result, ensure};
use node_filter_world::http as http_ok;
use record_world::World;
use serde_json::{Value, json};
use std::time::Duration;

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

async fn mcp_bare(w: &World, method: &str, name: &str, args: Value) -> Result<Value> {
    let body = if method == "tools/list" {
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})
    } else {
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})
    };
    let res = w
        .http
        .post(format!("{}/mcp", w.root))
        .bearer_auth(&w.bot)
        .json(&body)
        .send()
        .await?;
    ensure!(res.status().is_success(), "HTTP {}", res.status());
    Ok(res.json().await?)
}

/// Configure domain + tech roots and seed 4 branches with priorities, owners, and assignees.
async fn seed_multi(w: &World) -> Result<String> {
    let tree = w
        .mcp(&w.owner, "joppa_tree", json!({}))
        .await?
        .map_err(anyhow::Error::msg)?;
    let schema = json!({
        "op": "set_tree_schema",
        "revision": tree["schema"]["revision"],
        "priorities": ["p0", "p1", "p2"],
        "put_types": {
            "domain": {"title": "Domain", "role": "group", "root": true, "status": "children", "parents": []},
            "tech": {"title": "Tech", "role": "group", "root": true, "status": "children", "parents": []},
            "requirement": {"title": "Requirement", "role": "requirement", "root": true, "status": "children", "parents": ["domain", "tech"]},
            "ac": {
                "title": "AC",
                "role": "ac",
                "status": "children",
                "parents": ["requirement"],
                "fields": {"priority": {"type": "text"}, "tags": {"type": "list"}, "stage": {"type": "text"}}
            }
        },
        "reason": "Configure multi-root schema"
    });
    w.command(&w.owner, schema)
        .await?
        .map_err(anyhow::Error::msg)?;

    for (kind, id, parent, title) in [
        ("domain", "d1", Value::Null, "Wallet"),
        ("domain", "d2", Value::Null, "Earn"),
        ("domain", "d3", Value::Null, "Excluded"),
        ("tech", "t1", Value::Null, "Database"),
        ("requirement", "r1", json!("domain:d1"), "Wallet req"),
        ("requirement", "r2", json!("domain:d2"), "Earn req"),
        ("requirement", "r3", json!("domain:d3"), "Excluded req"),
        ("requirement", "rt", json!("tech:t1"), "Database req"),
    ] {
        let save = json!({
            "op": "save_object", "kind": kind, "id": id, "revision": 0, "parent": parent,
            "data": {"title": title, "owner": "owner", "body": format!("Root fixture {id}")},
            "reason": "Seed multi-root tree"
        });
        w.command(&w.bot, save).await?.map_err(anyhow::Error::msg)?;
    }

    tokio::time::sleep(Duration::from_millis(20)).await;
    let stamp: String = w
        .pool
        .get()
        .await?
        .query_one(
            "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
            &[],
        )
        .await?
        .get(0);
    tokio::time::sleep(Duration::from_millis(15)).await;

    for (id, parent, prio, tag, owner, assignee) in [
        ("d1", "requirement:r1", "p1", "stale", "alex", json!(null)),
        (
            "d2",
            "requirement:r2",
            "p2",
            "stale",
            "owner",
            json!("lane2"),
        ),
        (
            "t1",
            "requirement:rt",
            "p0",
            "normal",
            "owner",
            json!("lane1"),
        ),
        (
            "d3",
            "requirement:r3",
            "p0",
            "stale",
            "another-member",
            json!("lane1"),
        ),
    ] {
        let mut data = json!({
            "title": format!("Multiroot {id}"),
            "owner": owner,
            "body": format!("Shared keyword multirootprobe for {id}"),
            "priority": prio,
            "tags": [tag],
            "stage": "to_decide"
        });
        if !assignee.is_null() {
            data["assignee"] = assignee;
        }
        let save = json!({
            "op": "save_object", "kind": "ac", "id": id, "revision": 0, "parent": parent,
            "data": data, "reason": "Seed multi-root AC"
        });
        w.command(&w.bot, save).await?.map_err(anyhow::Error::msg)?;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(stamp)
}

include!("multi_filters_http/part01.rs");
include!("multi_filters_http/part02.rs");
