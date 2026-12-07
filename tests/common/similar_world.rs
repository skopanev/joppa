//! The world of the similar_to tests: a server with a test provider and a new workspace that
//! holds domain plans (renewal), extend (renewal), bill (invoice) and gift (renewal,
//! archived), with the title as the body and the workspace as `run` of each node, and every
//! row embedded (tests/similar_to_http.rs).
#[path = "search_world.rs"]
pub mod world;
use anyhow::{Result, ensure};
use joppa::store;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn db() -> Result<(deadpool_postgres::Pool, String)> {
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

/// A server with a new workspace that holds domain plans (renewal), extend (renewal), bill
/// (invoice) and gift (renewal, archived), with every row embedded.
pub struct Setup {
    pub server: world::Server,
    /// The test provider. Only some tests stop it.
    #[allow(dead_code)]
    pub fake: world::Fake,
    pub ws: String,
    pub pool: deadpool_postgres::Pool,
}

pub async fn setup() -> Result<Setup> {
    let (pool, url) = db().await?;
    let ws = format!("similar-{}", uuid::Uuid::new_v4().simple());
    let open = json!({"op":"workspace","title":"Similar"});
    store::execute_input(&pool, &ws, "owner", "workspace", &open).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;
    let (fake, endpoint) = world::provider().await?;
    let server = world::serve(&url, &["owner", "bot"], &endpoint).await?;
    let s = Setup {
        server,
        fake,
        ws,
        pool,
    };
    s.save("plans", "Renewal of a paid plan").await?;
    s.save("extend", "Extend membership for 12 months").await?;
    s.save("bill", "Invoice of 49 EUR each month").await?;
    s.save("gift", "Renewal as a gift").await?;
    s.command(
        json!({"op":"archive_object","target":"domain:gift","revision":1,"reason":"Out of scope"}),
    )
    .await?;
    s.settled().await?;
    Ok(s)
}

impl Setup {
    pub async fn command(&self, command: Value) -> Result<Value> {
        let id = uuid::Uuid::new_v4().to_string();
        let args = json!({"workspace":self.ws,"request_id":id,"command":command});
        world::mcp(&self.server.root, "owner", "joppa_command", args).await
    }

    pub async fn save(&self, id: &str, title: &str) -> Result<Value> {
        self.command(
            json!({"op":"save_object","kind":"domain","id":id,"revision":0,"parent":null,
            "data":{"title":title,"owner":"owner","body":title,"run":self.ws},"reason":"Similar test text"}),
        )
        .await
    }

    pub async fn settled(&self) -> Result<()> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            let row = self.pool.get().await?.query_one("SELECT (SELECT count(*) FROM joppa.search_documents WHERE workspace=$1 AND embedding IS NULL) + (SELECT count(*) FROM joppa.search_pending WHERE workspace=$1)", &[&self.ws]).await?;
            if row.get::<_, i64>(0) == 0 {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        anyhow::bail!("rows still wait for a vector")
    }

    pub async fn similar(&self, mut args: Value) -> Result<Value> {
        args["workspace"] = json!(self.ws);
        world::mcp(&self.server.root, "bot", "joppa_search", args).await
    }
}

/// The address and the score of each hit, in reply order.
pub fn hits(reply: &Value) -> Vec<(String, f64)> {
    let items = reply["items"].as_array().cloned().unwrap_or_default();
    let hit = |i: &Value| {
        (
            i["address"].as_str().unwrap_or("").to_owned(),
            i["score"].as_f64().unwrap_or(-1.0),
        )
    };
    items.iter().map(hit).collect()
}
