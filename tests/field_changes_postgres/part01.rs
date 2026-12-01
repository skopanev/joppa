// Part 1 of tests/field_changes_postgres.rs: backfill and full rebuild parity (ac:atl6jufo).

// ac:atl6jufo
// test:y1lyfhoz
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn field_changes_backfill_and_rebuild_match_incremental_writes() -> Result<()> {
    let pool = pg_plan::db().await?;
    let ws = setup_ws(&pool).await?;

    exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":"t1","revision":0,"parent":null,"data":{"title":"T1","owner":"owner","stage":"todo","prio":"p1"},"reason":"Create"})).await?;
    let first = rows_of(&pool, &ws).await?;
    let find_at = |rows: &[(String, String, String)], f: &str| -> Result<String> {
        Ok(rows
            .iter()
            .find(|(a, k, _)| a == "task:t1" && k == f)
            .context("field")?
            .2
            .clone())
    };
    let (t1_stage_0, t1_prio_0) = (find_at(&first, "stage")?, find_at(&first, "prio")?);

    tokio::time::sleep(Duration::from_millis(20)).await;
    exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":"t1","revision":1,"parent":null,"data":{"stage":"done","prio":"p1"},"reason":"Advance stage"})).await?;
    let second = rows_of(&pool, &ws).await?;
    let (t1_stage_1, t1_prio_1) = (find_at(&second, "stage")?, find_at(&second, "prio")?);
    ensure!(
        t1_stage_1 > t1_stage_0 && t1_prio_1 == t1_prio_0,
        "unchanged prio must keep its time"
    );

    tokio::time::sleep(Duration::from_millis(20)).await;
    exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":"t1","revision":2,"parent":null,"clean":true,"data":{"title":"T1","owner":"owner","stage":"done"},"reason":"Remove prio"})).await?;
    let third = rows_of(&pool, &ws).await?;
    ensure!(
        find_at(&third, "prio")? > t1_prio_1,
        "field removal must update its change time"
    );

    exec(&pool, &ws, json!({"op":"save_object","kind":"doc","id":"d1","revision":0,"parent":null,"data":{"title":"D1","owner":"owner"},"reason":"Create doc"})).await?;
    exec(&pool, &ws, json!({"op":"archive_object","target":"doc:d1","revision":1,"reason":"Archive doc"})).await?;
    exec(&pool, &ws, json!({"op":"restore_object","target":"doc:d1","revision":2,"reason":"Restore doc"})).await?;
    tokio::time::sleep(Duration::from_millis(15)).await;
    exec(&pool, &ws, json!({"op":"save_object","kind":"doc","id":"d1","revision":3,"parent":null,"data":{"title":"D1 restored"},"reason":"Edit restored"})).await?;

    exec(&pool, &ws, json!({"op":"save_object","kind":"note","id":"secret","revision":0,"parent":null,"data":{"title":"Secret","owner":"owner","source":"chat","body":"s3cr3t"},"reason":"Leak"})).await?;
    tokio::time::sleep(Duration::from_millis(20)).await;
    exec(&pool, &ws, json!({"op":"save_object","kind":"note","id":"secret","revision":1,"parent":null,"data":{"body":joppa::redact::MASK},"reason":"Mask manually"})).await?;
    store::execute_input(&pool, &ws, "owner", "redact-1", &json!({"op":"redact_object","target":"note:secret","fragment":"s3cr3t","reason":"Purge secret"})).await?;

    let ctid_sql = "SELECT ctid::text FROM joppa.field_changes WHERE workspace=$1 AND address='task:t1' ORDER BY field";
    let ctids = async || -> Result<Vec<String>> {
        Ok(pool
            .get()
            .await?
            .query(ctid_sql, &[&ws])
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    };
    let before_ctid = ctids().await?;
    exec(&pool, &ws, json!({"op":"save_object","kind":"doc","id":"d2","revision":0,"parent":null,"data":{"title":"D2","owner":"owner"},"reason":"Other object"})).await?;
    let after_ctid = ctids().await?;
    ensure!(
        before_ctid == after_ctid && !before_ctid.is_empty(),
        "unrelated field_changes rows were rewritten"
    );

    let incremental = rows_of(&pool, &ws).await?;
    ensure!(!incremental.is_empty(), "expected field_changes rows");

    {
        let conn = pool.get().await?;
        conn.execute("DELETE FROM joppa.field_changes WHERE workspace=$1", &[&ws])
            .await?;
        conn.execute(BACKFILL_WS, &[&ws]).await?;
    }
    let backfilled = rows_of(&pool, &ws).await?;
    ensure!(
        incremental == backfilled,
        "incremental != migration 084 backfill:\n{incremental:?}\n{backfilled:?}"
    );

    {
        let conn = pool.get().await?;
        for table in [
            "objects",
            "object_revisions",
            "object_links",
            "field_changes",
            "state_entries",
            "state_revisions",
            "search_documents",
            "board_cache",
        ] {
            conn.execute(
                &format!("DELETE FROM joppa.{table} WHERE workspace=$1"),
                &[&ws],
            )
            .await?;
        }
    }
    store::backfill_board(&pool).await?;
    let rebuilt = rows_of(&pool, &ws).await?;
    ensure!(
        incremental == rebuilt,
        "incremental != full rebuild:\n{incremental:?}\n{rebuilt:?}"
    );
    Ok(())
}
