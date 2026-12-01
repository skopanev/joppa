// Part 2 of tests/field_changes_postgres.rs: index plan and zero journal scan (ac:atl6jufo).

// ac:atl6jufo
// test:dmqscqfr
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn changed_uses_field_changes_index_and_reads_no_journal() -> Result<()> {
    let pool = pg_plan::db().await?;
    let ws = setup_ws(&pool).await?;
    let t0: String = pool.get().await?.query_one("SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')", &[]).await?.get(0);
    pool.get().await?.execute("INSERT INTO joppa.field_changes(workspace,address,field,at) SELECT $1,'doc:bg-'||g,'other',now()-interval '2 days' FROM generate_series(1,200) g", &[&ws]).await?;
    for (id, stage) in [("a", "done"), ("b", "done"), ("c", "todo")] {
        exec(&pool, &ws, json!({"op":"save_object","kind":"task","id":id,"revision":0,"parent":null,"data":{"title":id,"owner":"owner","stage":stage},"reason":"Seed"})).await?;
    }
    pool.get()
        .await?
        .batch_execute("ANALYZE joppa.field_changes")
        .await?;
    let filter = NodeFilter::parse(
        &json!({"kind":"task","data":{"stage":"done"},"changed":{"field":"stage","gte":t0}}),
    )?;

    {
        let mut conn = pool.get().await?;
        let tx = conn.transaction().await?;
        tx.batch_execute("SET LOCAL enable_seqscan = off").await?;
        let sql = "SELECT f.address FROM joppa.field_changes f JOIN joppa.objects o ON o.workspace=f.workspace AND o.address=f.address
            WHERE o.present AND f.workspace=$1 AND o.kind='task' AND f.field='stage' AND f.at >= $2::text::timestamptz";
        let plan = pg_plan::explain(&*tx, "ANALYZE, FORMAT JSON", sql, &[&ws, &t0]).await?;
        let nodes = pg_plan::nodes(&plan);
        ensure!(
            nodes.iter().any(|n| n["Index Name"] == "field_changes_at"),
            "expected index field_changes_at: {plan}"
        );
        ensure!(nodes.iter().all(|n| n["Relation Name"] != "events" && n["Relation Name"] != "object_revisions"), "plan touched journal: {plan}");
        let ms = plan[0]["Execution Time"]
            .as_f64()
            .context("Execution Time")?;
        ensure!(ms < 15.0, "expected execution under 15 ms, got {ms} ms");

        let scans = async |tx: &deadpool_postgres::Transaction<'_>| -> Result<(i64, i64)> {
            let jrnl: i64 = tx.query_one("SELECT COALESCE(SUM(seq_scan + idx_scan), 0)::bigint FROM pg_stat_xact_user_tables WHERE schemaname='joppa' AND relname IN ('events', 'object_revisions')", &[]).await?.get(0);
            let fidx: i64 = tx.query_one("SELECT COALESCE(SUM(idx_scan), 0)::bigint FROM pg_stat_xact_user_tables WHERE schemaname='joppa' AND relname='field_changes'", &[]).await?.get(0);
            Ok((jrnl, fidx))
        };
        let (jrnl_before, fidx_before) = scans(&tx).await?;
        let _bound = bind(&*tx, &ws, &filter, true, false).await?;
        let (jrnl_after, fidx_after) = scans(&tx).await?;
        ensure!(
            jrnl_after == jrnl_before,
            "bind scanned events or object_revisions"
        );
        ensure!(
            fidx_after > fidx_before,
            "bind did not scan field_changes index"
        );
    }

    let before =
        store::count_objects(&pool, &ws, "owner", &filter, &Aggregate::Count, false).await?;
    ensure!(
        before == json!({"total": 2}),
        "count before journal wipe: {before}"
    );
    pool.get()
        .await?
        .execute(
            "DELETE FROM joppa.object_revisions WHERE workspace=$1",
            &[&ws],
        )
        .await?;
    let after =
        store::count_objects(&pool, &ws, "owner", &filter, &Aggregate::Count, false).await?;
    ensure!(
        after == json!({"total": 2}),
        "count after object_revisions wipe: {after}"
    );
    Ok(())
}
