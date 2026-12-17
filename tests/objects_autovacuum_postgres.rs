//! Migration 087: autovacuum vacuums and analyzes joppa.objects after 2% of its rows change.
use anyhow::{Result, ensure};
use joppa::store;

// ac:sa3cn6nn
// test:0whr04gu
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn objects_vacuums_and_analyzes_after_2_percent_of_its_rows_change() -> Result<()> {
    let pool = store::pool(&std::env::var("JOPPA_TEST_DATABASE_URL")?)?;
    store::migrate(&pool).await?;
    let conn = pool.get().await?;
    let sql =
        "SELECT array_to_string(reloptions, ',') FROM pg_class WHERE oid='joppa.objects'::regclass";
    let options: String = conn.query_one(sql, &[]).await?.get(0);
    for option in [
        "fillfactor=80",
        "autovacuum_vacuum_scale_factor=0.02",
        "autovacuum_analyze_scale_factor=0.02",
    ] {
        ensure!(options.split(',').any(|o| o == option), "{options}");
    }
    for table in [
        "joppa.search_documents",
        "joppa.search_revisions",
        "joppa.field_changes",
    ] {
        let sql =
            "SELECT array_to_string(reloptions, ',') FROM pg_class WHERE oid=$1::text::regclass";
        let options: String = conn.query_one(sql, &[&table]).await?.get(0);
        for option in [
            "autovacuum_vacuum_scale_factor=0.02",
            "autovacuum_analyze_scale_factor=0.01",
        ] {
            ensure!(
                options.split(',').any(|o| o == option),
                "{table}: {options}"
            );
        }
    }
    Ok(())
}
