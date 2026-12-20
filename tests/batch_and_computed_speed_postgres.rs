//! Postgres integration test for `ac:o497p549`: scoped `objects_computed::update` delta (all
//! 4 rule sources), scoped `Plan::Scoped` sync/reset, and in-place `unchanged_in_place` saves.
use anyhow::{Result, ensure};
use joppa::commands::{self, Command};
use joppa::model::Workspace;
use joppa::probe;
use joppa::store::{self, BatchOperation};
use serde_json::{Value, json};

async fn db() -> Result<deadpool_postgres::Pool> {
    static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    let pool = store::pool(&std::env::var("JOPPA_TEST_DATABASE_URL")?)?;
    let name: String = pool
        .get()
        .await?
        .query_one("SELECT current_database()", &[])
        .await?
        .get(0);
    ensure!(name.starts_with("joppa_test"), "isolated test DB required");
    MIGRATED
        .get_or_try_init(|| async { store::migrate(&pool).await })
        .await?;
    Ok(pool)
}

async fn exec(pool: &deadpool_postgres::Pool, ws: &str, cmd: Value) -> Result<Value> {
    store::execute_input(pool, ws, "owner", &uuid::Uuid::new_v4().to_string(), &cmd).await
}

async fn read_computed(
    pool: &deadpool_postgres::Pool,
    ws: &str,
) -> Result<Vec<(String, Option<String>)>> {
    let sql =
        "SELECT address, computed::text FROM joppa.objects WHERE workspace=$1 ORDER BY address";
    let rows = pool.get().await?.query(sql, &[&ws]).await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

async fn read_field_changes(
    pool: &deadpool_postgres::Pool,
    ws: &str,
) -> Result<Vec<(String, String, String)>> {
    let sql = "SELECT address, field, at::text FROM joppa.field_changes WHERE workspace=$1 ORDER BY address, field";
    let rows = pool.get().await?.query(sql, &[&ws]).await?;
    Ok(rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

fn op(command: Value) -> BatchOperation {
    BatchOperation {
        reference: None,
        command,
    }
}

// ac:o497p549
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn scoped_computed_and_inplace_batch_save_match_full_rebuild() -> Result<()> {
    let pool = db().await?;
    let ws = format!("comp-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"CompSpeed"})).await?;
    store::enroll_service(&pool, &ws, "owner", "bot", "agent").await?;

    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["domain"] = json!({
        "title":"Domains","role":"group","status":"children","root":true,"parents":[],
        "fields":{
            "lane":{"type":"enum","values":["core","edge"],"from":"own"},
            "stage":{"type":"enum","values":["todo","done"],"from":"children"}
        }
    });
    types["requirement"]["parents"] = json!(["domain"]);
    types["requirement"]["root"] = json!(false);
    types["requirement"]["fields"] = json!({
        "lane":{"type":"enum","values":["core","edge"],"from":"parent"},
        "stage":{"type":"enum","values":["todo","done"],"from":"children"}
    });
    types["ac"]["references"] = json!({});
    types["ac"]["fields"] = json!({
        "lane":{"type":"enum","values":["core","edge"],"from":"parent"},
        "stage":{"type":"enum","values":["todo","done"],"from":"status","map":{"green":"done","blue":"todo","red":"todo"}}
    });
    types["flow"] = json!({
        "title":"Flows","role":"group","status":"none","root":true,"parents":[],
        "fields":{"stage":{"type":"enum","values":["todo","done"],"from":"links"}}
    });
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Rules","types":types}),
    )
    .await?;

    // Batch 1: create domain, requirement, 2 ACs, test, and a flow linked to both ACs.
    let copies_before = probe::read(&probe::SAVE_COPY);
    let seed_ops = vec![
        op(
            json!({"op":"save_object","kind":"domain","id":"d1","revision":0,"parent":null,"data":{"title":"D1","owner":"owner","lane":"core"},"reason":"Seed"}),
        ),
        op(
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":"domain:d1","data":{"title":"R1","owner":"owner","body":"B"},"reason":"Seed"}),
        ),
        op(
            json!({"op":"save_object","kind":"ac","id":"a1","revision":0,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"B1"},"reason":"Seed"}),
        ),
        op(
            json!({"op":"save_object","kind":"ac","id":"a2","revision":0,"parent":"requirement:r1","data":{"title":"A2","owner":"owner","body":"B2"},"reason":"Seed"}),
        ),
        op(
            json!({"op":"save_object","kind":"test","id":"t1","revision":0,"parent":"ac:a1","data":{"title":"tests/c.rs > t1","owner":"owner"},"reason":"Seed"}),
        ),
        op(
            json!({"op":"save_object","kind":"flow","id":"f1","revision":0,"parent":null,"data":{"title":"F1","owner":"owner"},"relations":{"related":{"edges":[{"to":"ac:a1"},{"to":"ac:a2"}]}},"reason":"Seed"}),
        ),
    ];
    store::execute_batch(&pool, &ws, "owner", "b1", &seed_ops).await?;

    // Batch 2: edit ac:a1 + noop ac:a1, edit requirement:r1 + noop r1, update domain:d1 lane.
    let max_pos = "SELECT MAX(position) FROM joppa.events WHERE workspace=$1";
    let pos_before: i64 = pool.get().await?.query_one(max_pos, &[&ws]).await?.get(0);
    let edit_ops = vec![
        op(
            json!({"op":"save_object","kind":"ac","id":"a1","revision":1,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"B1 v2"},"reason":"Edit"}),
        ),
        op(
            json!({"op":"save_object","kind":"ac","id":"a1","revision":2,"parent":"requirement:r1","data":{"title":"A1","owner":"owner","body":"B1 v2"},"reason":"Noop"}),
        ),
        op(
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":1,"parent":"domain:d1","data":{"title":"R1","owner":"owner","body":"B v2"},"reason":"Edit"}),
        ),
        op(
            json!({"op":"save_object","kind":"requirement","id":"r1","revision":2,"parent":"domain:d1","data":{"title":"R1","owner":"owner","body":"B v2"},"reason":"Noop"}),
        ),
        op(
            json!({"op":"save_object","kind":"domain","id":"d1","revision":1,"parent":null,"data":{"title":"D1","owner":"owner","lane":"edge"},"reason":"Move lane"}),
        ),
    ];
    store::execute_batch(&pool, &ws, "owner", "b2", &edit_ops).await?;
    let pos_after: i64 = pool.get().await?.query_one(max_pos, &[&ws]).await?.get(0);
    ensure!(
        pos_after - pos_before == 3,
        "got {} events",
        pos_after - pos_before
    );
    ensure!(
        probe::read(&probe::SAVE_COPY) == copies_before,
        "in-place saves copied workspace"
    );

    // Batch 3: invalid save after valid save rolls back cleanly.
    let bad_ops = vec![
        op(
            json!({"op":"save_object","kind":"ac","id":"a2","revision":2,"parent":"requirement:r1","data":{"title":"A2","owner":"owner","body":"Temp"},"reason":"Edit"}),
        ),
        op(
            json!({"op":"save_object","kind":"ac","id":"a2","revision":99,"parent":"requirement:r1","data":{"title":"Bad","owner":"owner","body":"Bad"},"reason":"Stale"}),
        ),
    ];
    ensure!(
        store::execute_batch(&pool, &ws, "owner", "b3", &bad_ops)
            .await
            .is_err()
    );

    let rec = json!({"workspace":&ws,"commit":"0000001","results":[{"test":"tests/c.rs > t1","status":"pass"}]});
    store::record_results(&pool, &ws, "owner", &rec).await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"flow","id":"f1","revision":1,"parent":null,"data":{"title":"F1","owner":"owner"},"relations":{"related":{"edges":[{"to":"ac:a1"}]}},"reason":"Drop a2"})).await?;
    exec(
        &pool,
        &ws,
        json!({"op":"archive_object","target":"ac:a2","revision":2,"reason":"Archive"}),
    )
    .await?;

    let inc_comp = read_computed(&pool, &ws).await?;
    let inc_fc = read_field_changes(&pool, &ws).await?;
    let map: std::collections::BTreeMap<String, Value> = inc_comp
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                serde_json::from_str(v.as_deref().unwrap_or("{}")).unwrap(),
            )
        })
        .collect();
    ensure!(
        map["ac:a1"]["lane"] == "edge"
            && map["ac:a1"]["stage"] == "done"
            && map["requirement:r1"]["lane"] == "edge"
            && map["requirement:r1"]["stage"] == "done"
            && map["domain:d1"]["stage"] == "done"
            && map["flow:f1"]["stage"] == "done",
        "{map:?}"
    );

    // Full clean-slate backfill_board rebuild must match live computed values and field_changes.
    let conn = pool.get().await?;
    let reset = "DELETE FROM joppa.field_changes WHERE workspace=$1";
    conn.execute(reset, &[&ws]).await?;
    conn.execute("DELETE FROM joppa.objects WHERE workspace=$1", &[&ws])
        .await?;
    conn.execute(
        "UPDATE joppa.board_cache SET first_view='{}'::jsonb WHERE workspace=$1",
        &[&ws],
    )
    .await?;
    store::backfill_board(&pool).await?;
    ensure!(
        read_computed(&pool, &ws).await? == inc_comp
            && read_field_changes(&pool, &ws).await? == inc_fc
    );

    // Journal replay (including full sync_with state) must match stored live documents.
    let ev_sql = "SELECT position, actor, recorded_at::text, command::text, alias FROM joppa.events WHERE workspace=$1 ORDER BY position";
    let mut replayed = Workspace::default();
    for r in conn.query(ev_sql, &[&ws]).await? {
        let (pos, actor, at): (i64, String, String) = (r.get(0), r.get(1), r.get(2));
        let cmd: Command = serde_json::from_str(r.get(3))?;
        replayed.alias = r.get(4);
        commands::apply_replay(&mut replayed, &actor, &cmd, pos as u64, &at)?;
    }
    let obj_sql =
        "SELECT address, revision, present FROM joppa.objects WHERE workspace=$1 ORDER BY address";
    let live: Vec<(String, i32, bool)> = conn
        .query(obj_sql, &[&ws])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let rep: Vec<(String, i32, bool)> = replayed
        .objects
        .iter()
        .map(|(k, o)| (k.clone(), o.current().revision as i32, o.current().present))
        .collect();
    ensure!(live == rep, "replay diverged: {live:?} vs {rep:?}");
    Ok(())
}
