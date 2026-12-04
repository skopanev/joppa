//! Black-box PostgreSQL and MCP integration tests for requirement:archive-gate,
//! ac:archive-gate-schema, and ac:archive-gate-check.
#[path = "common/search_world.rs"]
mod world;

use anyhow::{Result, ensure};
use joppa::{probe, store};
use serde_json::json;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn db() -> Result<(deadpool_postgres::Pool, String)> {
    let url = std::env::var("JOPPA_TEST_DATABASE_URL")?;
    let pool = store::pool(&url)?;
    let name: String = pool
        .get()
        .await?
        .query_one("SELECT current_database()", &[])
        .await?
        .get(0);
    ensure!(
        name.starts_with("joppa_test"),
        "isolated test database required"
    );
    store::migrate(&pool).await?;
    Ok((pool, url))
}

async fn setup_base_workspace(pool: &deadpool_postgres::Pool) -> Result<String> {
    let ws = format!("gate-{}", uuid::Uuid::new_v4().simple());
    store::execute_input(
        pool,
        &ws,
        "owner",
        "ws-create",
        &json!({"op":"workspace","title":"Archive Gate"}),
    )
    .await?;
    let tree = store::tree_schema(pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["requirement"]["fields"] = json!({"retire":{"type":"text"}});
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] = json!({"retire":{"type":"text"}});
    types["task"]["fields"] = json!({"stage":{"type":"enum","values":["todo","done"]}});
    types["task"]["done"] = json!({"stage":"done"});
    store::execute_input(
        pool,
        &ws,
        "owner",
        "schema-fields",
        &json!({
            "op":"set_tree_schema",
            "revision":tree["schema"]["revision"],
            "reason":"Add retire fields and task done rule",
            "types":types
        }),
    )
    .await?;
    Ok(ws)
}

async fn enable_gate(pool: &deadpool_postgres::Pool, ws: &str) -> Result<()> {
    let tree = store::tree_schema(pool, ws, "owner", None).await?;
    let mut ac = tree["schema"]["types"]["ac"].clone();
    ac["archive_gate"] = json!("retire");
    store::execute_input(
        pool,
        ws,
        "owner",
        "schema-gate",
        &json!({
            "op":"set_tree_schema",
            "revision":tree["schema"]["revision"],
            "reason":"Enable archive_gate on ac",
            "put_types":{"ac":ac}
        }),
    )
    .await?;
    Ok(())
}

// ac:archive-gate-schema
// test:agate-sch-nom
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn enabling_retirement_gate_field_saves_without_rebuilding_workspace_statuses() -> Result<()>
{
    let _serial = SERIAL.lock().await;
    let (pool, _) = db().await?;
    let ws = setup_base_workspace(&pool).await?;
    let before = store::tree_schema(&pool, &ws, "owner", None).await?;
    let rev0 = before["schema"]["revision"].as_u64().unwrap();
    let reb0 = probe::read(&probe::REBUILD);
    enable_gate(&pool, &ws).await?;
    ensure!(
        probe::read(&probe::REBUILD) == reb0,
        "enabling archive_gate triggered a full status rebuild"
    );
    let after = store::tree_schema(&pool, &ws, "owner", None).await?;
    ensure!(
        after["schema"]["revision"].as_u64() == Some(rev0 + 1)
            && after["schema"]["types"]["ac"]["archive_gate"] == "retire",
        "unexpected schema after enabling archive_gate: {after}"
    );
    Ok(())
}

// ac:archive-gate-check
// test:agate-nom
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL with pgvector"]
async fn archiving_criterion_with_completed_task_succeeds_after_ancestor_retirement_and_replays()
-> Result<()> {
    let _serial = SERIAL.lock().await;
    let (pool, url) = db().await?;
    let ws = setup_base_workspace(&pool).await?;
    let (_fake, endpoint) = world::provider().await?;
    let server = world::serve(&url, &["owner"], &endpoint).await?;

    // Archive ac:old with a completed task BEFORE enabling archive_gate to prove replay keeps it.
    world::mcp(
        &server.root,
        "owner",
        "joppa_batch",
        json!({
            "workspace":ws,
            "request_id":"seed-pre-gate",
            "operations":[
                {"command":{"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"R1","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"ac","id":"old","revision":0,"parent":"requirement:r1","data":{"title":"Old","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"task","id":"kold","revision":0,"parent":"ac:old","data":{"title":"Kold","owner":"owner","body":"B","stage":"done"},"reason":"Seed"}},
                {"command":{"op":"archive_object","target":"task:kold","revision":1,"reason":"Done"}},
                {"command":{"op":"archive_object","target":"ac:old","revision":1,"reason":"Pre-gate archive"}},
                {"command":{"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"B"},"reason":"Seed"}},
                {"command":{"op":"save_object","kind":"task","id":"k1","revision":0,"parent":"ac:a1","data":{"title":"K1","owner":"owner","body":"B","stage":"done"},"reason":"Seed"}}
            ]
        }),
    )
    .await?;
    enable_gate(&pool, &ws).await?;

    // Replay from events after enabling archive_gate keeps historical ac:old archived.
    pool.get()
        .await?
        .execute("DELETE FROM joppa.board_cache WHERE workspace=$1", &[&ws])
        .await?;
    store::backfill_board(&pool).await?;

    // Normal PR landing archives task:k1 while ac:a1 stays live, then ac:a1 is blocked until retired.
    world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"arch-task","command":{"op":"archive_object","target":"task:k1","revision":1,"reason":"Task merged"}}),
    )
    .await?;
    let err = world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"arch-ac-blocked","command":{"op":"archive_object","target":"ac:a1","revision":1,"reason":"Try retire"}}),
    )
    .await
    .expect_err("unretired ac:a1 must be refused");
    ensure!(
        format!("{err:#}")
            .contains("ac:a1 has done work below it: fill retire, remove the code, then archive"),
        "unexpected refusal: {err:#}"
    );

    world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"retire-r1","command":{"op":"save_object","kind":"requirement","id":"r1","revision":1,"data":{"retire":"Removed in PR 42"},"reason":"Mark retired"}}),
    )
    .await?;
    world::mcp(
        &server.root,
        "owner",
        "joppa_command",
        json!({"workspace":ws,"request_id":"arch-ac-ok","command":{"op":"archive_object","target":"ac:a1","revision":2,"reason":"Code removed"}}),
    )
    .await?;
    let read = world::mcp(
        &server.root,
        "owner",
        "joppa_objects",
        json!({"workspace":ws,"address":"ac:a1,ac:old","all_versions":true}),
    )
    .await?;
    ensure!(
        read["items"][0]["present"] == false && read["items"][1]["present"] == false,
        "expected both criteria archived: {read}"
    );
    Ok(())
}

include!("archive_gate_http/part01.rs");
