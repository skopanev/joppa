//! range over a real server (ac:zcbgpi5g): joppa_objects lists, count, group_by, tiers, child
//! filters, joppa_search and HTTP objects and search keep the same nodes.
#[path = "common/record_world.rs"]
mod record_world;

use anyhow::{Result, ensure};
use record_world::World;
use serde_json::{Value, json};

async fn cmd(w: &World, token: &str, body: Value) -> Result<()> {
    w.command(token, body).await?.map_err(anyhow::Error::msg)?;
    Ok(())
}

/// ac:a holds the tasks t08, t09, t15, empty ("" due), none (no due) and num (due 5). ac:b
/// holds t16. The tasks t08, t09, t15 and t16 have points 1, 3, 8 and "3".
async fn fixture() -> Result<World> {
    let w = record_world::world(&[]).await?;
    let tree = joppa::store::tree_schema(&w.pool, &w.ws, "owner", None).await?;
    let task = json!({"title":"Tasks","role":"task","status":"none","parents":["ac"]});
    let body = json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],
        "reason":"Add a type","put_types":{"task":task}});
    cmd(&w, &w.owner, body).await?;
    let b = json!({"op":"save_object","kind":"ac","id":"b","revision":0,"parent":"requirement:r",
        "data":{"title":"B","owner":"owner"},"reason":"Fixture"});
    cmd(&w, &w.bot, b).await?;
    for (id, parent, extra) in [
        ("t08", "ac:a", json!({"due_date":"2026-12-08","points":1})),
        ("t09", "ac:a", json!({"due_date":"2026-12-09","points":3})),
        ("t15", "ac:a", json!({"due_date":"2026-12-15","points":8})),
        ("t16", "ac:b", json!({"due_date":"2026-12-16","points":"3"})),
        ("empty", "ac:a", json!({"due_date":""})),
        ("none", "ac:a", json!({})),
        ("num", "ac:a", json!({"due_date":5})),
    ] {
        let mut data = json!({"title":format!("rangeprobe {id}"),"owner":"owner"});
        data.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let save = json!({"op":"save_object","kind":"task","id":id,"revision":0,
            "parent":parent,"data":data,"reason":"Fixture"});
        cmd(&w, &w.bot, save).await?;
    }
    Ok(w)
}

/// The sorted addresses of the items. A search row over HTTP gives its kind and id.
fn addresses(reply: &Value) -> Vec<String> {
    let items = reply["items"].as_array().into_iter().flatten();
    let mut out: Vec<String> = items
        .filter_map(|i| match i["address"].as_str() {
            Some(address) => Some(address.to_owned()),
            None => Some(format!("{}:{}", i["kind"].as_str()?, i["id"].as_str()?)),
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

async fn mcp(w: &World, tool: &str, args: Value) -> Result<Value> {
    w.mcp(&w.bot, tool, args).await?.map_err(anyhow::Error::msg)
}

async fn http(w: &World, route: &str, pairs: &[(&str, String)]) -> Result<(u16, Value)> {
    let url = format!("{}/api/workspaces/{}/{route}", w.root, w.ws);
    let reply = w
        .http
        .get(url)
        .bearer_auth(&w.bot)
        .query(pairs)
        .send()
        .await?;
    Ok((reply.status().as_u16(), reply.json().await?))
}

// ac:zcbgpi5g
// test:1nbrsspn
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn range_keeps_the_same_nodes_in_each_read_and_drops_empty_and_other_typed_values()
-> Result<()> {
    let w = fixture().await?;
    let early = json!({"due_date":{"lte":"2026-12-09"}});
    let week = json!({"due_date":{"gte":"2026-12-09","lte":"2026-12-15"}});
    let list = |range: &Value| json!({"kind":"task","range":range});
    for (range, want) in [
        (early.clone(), vec!["task:t08", "task:t09"]),
        (week.clone(), vec!["task:t09", "task:t15"]),
        (
            json!({"points":{"gt":1,"lte":8}}),
            vec!["task:t09", "task:t15"],
        ),
        (json!({"due_date":{"gte":5}}), vec!["task:num"]),
        (
            json!({"due_date":{"gt":"2026-12-15"},"points":{"gte":"3"}}),
            vec!["task:t16"],
        ),
    ] {
        let got = addresses(&mcp(&w, "joppa_objects", list(&range)).await?);
        ensure!(got == want, "{range}: {got:?}");
    }
    let mut count = list(&early);
    count["count"] = json!(true);
    let reply = mcp(&w, "joppa_objects", count).await?;
    ensure!(reply == json!({"total":2}), "count: {reply}");
    let mut groups = list(&week);
    groups["group_by"] = json!(["due_date"]);
    let reply = mcp(&w, "joppa_objects", groups).await?;
    let want = json!([{"due_date":"2026-12-09","count":1},{"due_date":"2026-12-15","count":1}]);
    ensure!(reply["groups"] == want, "group_by: {reply}");
    // The later tasks come first, then the early tasks. The other tasks match no tier.
    let late = json!({"due_date":{"gte":"2026-12-15"}});
    let tiers = json!({"kind":"task","tiers":[{"range":late},{"range":early}]});
    let reply = mcp(&w, "joppa_objects", tiers).await?;
    let order: Vec<&str> = (reply["items"].as_array().into_iter().flatten())
        .filter_map(|i| i["address"].as_str())
        .collect();
    ensure!(order.len() == 4, "tiers: {reply}");
    let (mut first, mut rest) = (order[..2].to_vec(), order[2..].to_vec());
    first.sort();
    rest.sort();
    ensure!(first == ["task:t15", "task:t16"] && rest == ["task:t08", "task:t09"]);
    let child = |range: &Value| json!({"kind":"ac","has_child":{"kind":"task","range":range}});
    ensure!(addresses(&mcp(&w, "joppa_objects", child(&early)).await?) == ["ac:a"]);
    let last = json!({"due_date":{"gte":"2026-12-16"}});
    ensure!(addresses(&mcp(&w, "joppa_objects", child(&last)).await?) == ["ac:b"]);
    joppa::store::search::build_now(&w.pool, &w.ws).await?;
    let search = json!({"query":"rangeprobe","kind":"task","range":week,"limit":25});
    let found = addresses(&mcp(&w, "joppa_search", search).await?);
    ensure!(found == ["task:t09", "task:t15"], "joppa_search: {found:?}");
    let pairs = |range: &Value| vec![("kind", "task".to_owned()), ("range", range.to_string())];
    let (code, reply) = http(&w, "objects", &pairs(&early)).await?;
    ensure!(
        code == 200 && addresses(&reply) == ["task:t08", "task:t09"],
        "{reply}"
    );
    let mut query = pairs(&week);
    query.push(("q", "rangeprobe".to_owned()));
    let (code, reply) = http(&w, "search", &query).await?;
    ensure!(
        code == 200 && addresses(&reply) == ["task:t09", "task:t15"],
        "{reply}"
    );
    for bad in [
        json!({}),
        json!({"due_date":{}}),
        json!({"due_date":{"after":"2026-12-09"}}),
        json!({"due_date":{"gte":""}}),
        json!({"due_date":{"gte":"2026-12-09","lte":5}}),
        json!({"due_date":{"gte":true}}),
        json!({"due_date":{"gte":null}}),
        json!({"due date":{"gte":"2026-12-09"}}),
    ] {
        ensure!(
            w.mcp(&w.bot, "joppa_objects", list(&bad)).await?.is_err(),
            "{bad}"
        );
        let mut search = list(&bad);
        search["query"] = json!("rangeprobe");
        ensure!(
            w.mcp(&w.bot, "joppa_search", search).await?.is_err(),
            "search {bad}"
        );
        let (code, _) = http(&w, "objects", &pairs(&bad)).await?;
        ensure!(code >= 400, "HTTP {bad}: {code}");
    }
    Ok(())
}
