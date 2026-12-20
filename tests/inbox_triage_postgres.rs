//! Postgres integration test for ac:xvnyldkz: Inbox triage with `data.status: "processed"` +
//! `relations.related`, hidden from `note_status: "unprocessed"`, visible in `related_to`,
//! search, and count, edge-only save keeps `processed`, and editing body reopens to `unprocessed`.
use anyhow::{Result, ensure};
use joppa::{node_counts::Aggregate, node_filter::NodeFilter, store};
use serde_json::{Value, json};

async fn db() -> Result<deadpool_postgres::Pool> {
    let pool = store::pool(&std::env::var("JOPPA_TEST_DATABASE_URL")?)?;
    let name: String = pool
        .get()
        .await?
        .query_one("SELECT current_database()", &[])
        .await?
        .get(0);
    ensure!(name.starts_with("joppa_test"), "isolated test DB required");
    store::migrate(&pool).await?;
    Ok(pool)
}

async fn exec(pool: &deadpool_postgres::Pool, ws: &str, cmd: Value) -> Result<Value> {
    let id = uuid::Uuid::new_v4().to_string();
    store::execute_input(pool, ws, "owner", &id, &cmd).await
}

#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn inbox_triage_processed_keeps_related_search_count_and_reopens_on_body_edit() -> Result<()>
{
    let pool = db().await?;
    let ws = format!("inbox-triage-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"InboxTriage"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["parents"] = json!([]);
    types["ac"]["references"] = json!({});
    types["bug"] = json!({"title":"Bugs","role":"document","status":"none","root":true,"inbox":true,"parents":[]});
    let rev = tree["schema"]["revision"].clone();
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":rev,"reason":"Add bug inbox type","types":types}),
    )
    .await?;

    exec(&pool, &ws, json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"Req","owner":"owner","body":"Rule"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"AC1","owner":"owner","body":"Rule 1"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"ac","id":"a2","revision":0,"parent":"requirement:r1","data":{"title":"AC2","owner":"owner","body":"Rule 2"},"reason":"Seed"})).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"bug","id":"b1","revision":0,"parent":null,"data":{"title":"Login glitch","owner":"owner","body":"UniqueTokenGlitch42 happens on sign-in"},"reason":"Record bug"})).await?;

    // Triage save: set status=processed and related edges in one save without editing other data fields.
    exec(&pool, &ws, json!({"op":"save_object","kind":"bug","id":"b1","revision":1,"data":{"status":"processed"},"relations":{"related":{"edges":[{"to":"ac:a1"}]}},"reason":"Triaged to AC1"})).await?;

    // Hidden from note_status=unprocessed, visible in note_status=processed.
    let open_bugs = store::read_objects(
        &pool,
        &ws,
        "bot",
        &store::ObjectScope {
            filter: NodeFilter::of(None, Some("bug")),
            note_status: Some("unprocessed"),
            limit: 50,
            ..Default::default()
        },
    )
    .await?;
    ensure!(open_bugs["items"].as_array().unwrap().is_empty());

    let processed_bugs = store::read_objects(
        &pool,
        &ws,
        "bot",
        &store::ObjectScope {
            filter: NodeFilter::of(None, Some("bug")),
            note_status: Some("processed"),
            limit: 50,
            ..Default::default()
        },
    )
    .await?;
    ensure!(
        processed_bugs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["address"] == "bug:b1")
    );

    // Visible in related_to on ac:a1, count, and joppa_search.
    let related = store::read_objects(
        &pool,
        &ws,
        "bot",
        &store::ObjectScope {
            related_to: Some("ac:a1"),
            limit: 50,
            ..Default::default()
        },
    )
    .await?;
    ensure!(
        related["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["address"] == "bug:b1")
    );

    let cnt = store::count_objects(
        &pool,
        &ws,
        "bot",
        &NodeFilter::of(None, Some("bug")),
        &Aggregate::Count,
        false,
    )
    .await?;
    ensure!(cnt["total"] == 1);

    store::search::build_now(&pool, &ws).await?;
    let found =
        store::search_query::find(&pool, "bot", &ws, "UniqueTokenGlitch42", None, 10, None).await?;
    ensure!(
        found["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "bug" && i["id"] == "b1")
    );

    // Edge-only save keeps status=processed.
    exec(&pool, &ws, json!({"op":"save_object","kind":"bug","id":"b1","revision":2,"relations":{"related":{"edges":[{"to":"ac:a1"},{"to":"ac:a2"}]}},"reason":"Link second AC"})).await?;
    let b1 = store::read_objects(
        &pool,
        &ws,
        "bot",
        &store::ObjectScope {
            address: Some("bug:b1"),
            ..Default::default()
        },
    )
    .await?;
    ensure!(b1["document"]["data"]["status"] == "processed");

    // Editing body reopens processed item back to unprocessed.
    exec(&pool, &ws, json!({"op":"save_object","kind":"bug","id":"b1","revision":3,"data":{"body":"Updated symptom details"},"reason":"New symptom"})).await?;
    let b1 = store::read_objects(
        &pool,
        &ws,
        "bot",
        &store::ObjectScope {
            address: Some("bug:b1"),
            ..Default::default()
        },
    )
    .await?;
    ensure!(b1["document"]["data"]["status"] == "unprocessed");
    Ok(())
}
