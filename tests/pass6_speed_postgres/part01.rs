//! Narrow `search_pending::build` parity and zero-full-load check on cold state cache (ac:ys5ekxs3).
use super::pg_plan;
use anyhow::{Result, ensure};
use joppa::{probe, store};
use serde_json::{Value, json};

async fn fetch_docs(pool: &pg_plan::Pool, ws: &str, keys: &[(&str, &str)]) -> Result<Vec<Value>> {
    let conn = pool.get().await?;
    let mut out = Vec::new();
    let sql = "SELECT json_build_array(kind,local_id,req,revision,title,content,embed_content,content_hash)::text FROM joppa.search_documents WHERE workspace=$1 AND kind=$2 AND local_id=$3";
    for (kind, id) in keys {
        if let Some(r) = conn.query_opt(sql, &[&ws, kind, id]).await? {
            out.push(serde_json::from_str(r.get(0))?);
        }
    }
    Ok(out)
}

async fn put(pool: &pg_plan::Pool, ws: &str, addr: &str, parent: &str, title: &str) -> Result<()> {
    let (kind, id) = addr.split_once(':').unwrap();
    let mut data = json!({"title": title, "owner": "owner", "body": format!("{title} body")});
    if id == "d_arch" {
        data["archived"] = json!(true);
    }
    let p = (!parent.is_empty()).then_some(parent);
    let op = json!({"op":"save_object","kind":kind,"id":id,"revision":0,"parent":p,"data":data,"reason":"Seed"});
    store::execute_remote_input(pool, ws, "owner", &format!("s-{kind}-{id}"), &op).await?;
    Ok(())
}

async fn seed_narrow_workspace(pool: &pg_plan::Pool, ws: &str) -> Result<()> {
    let tree = store::tree_schema(pool, ws, "owner", None).await?;
    let types = json!({
        "domain": {"title": "Domains", "role": "group", "status": "none", "root": true, "parents": []},
        "requirement": {"title": "Requirements", "role": "requirement", "status": "children", "root": false, "parents": ["domain"]},
        "ac": {"title": "Criteria", "role": "ac", "status": "own", "parents": ["requirement"]},
        "note": {"title": "Inbox", "role": "document", "inbox": true, "status": "none", "root": true, "parents": []}
    });
    let schema = json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Seed","types":types});
    store::execute_remote_input(pool, ws, "owner", "schema", &schema).await?;
    put(pool, ws, "domain:d1", "", "Payments").await?;
    put(pool, ws, "domain:d_arch", "", "Old Domain").await?;
    put(pool, ws, "requirement:r1", "domain:d1", "Card Checkout").await?;
    put(pool, ws, "requirement:r2", "domain:d1", "Wire Transfer").await?;
    put(
        pool,
        ws,
        "requirement:r_arch",
        "domain:d_arch",
        "Hidden Req",
    )
    .await?;
    put(pool, ws, "ac:a1", "requirement:r1", "Accept Visa").await?;
    put(pool, ws, "ac:a2", "requirement:r2", "Verify IBAN").await?;
    put(pool, ws, "ac:a3", "requirement:r1", "Retired AC").await?;
    put(pool, ws, "ac:a_hid", "requirement:r_arch", "Hidden AC").await?;
    put(pool, ws, "note:n1", "", "Alias Note").await?;
    let extra = [
        (
            "a3-arch",
            json!({"op":"archive_object","target":"ac:a3","revision":1,"reason":"Archive"}),
        ),
        (
            "c1",
            json!({"op":"note","target":"ac:a1","id":"c1","text":"First comment on Visa"}),
        ),
        (
            "c2",
            json!({"op":"note","target":"ac:a2","id":"c2","text":"IBAN comment"}),
        ),
    ];
    for (req, op) in extra {
        store::execute_remote_input(pool, ws, "owner", req, &op).await?;
    }
    Ok(())
}

// ac:ys5ekxs3
#[tokio::test]
#[ignore = "requires isolated PostgreSQL with pg_stat_statements preloaded"]
async fn narrow_search_pending_matches_full_state_with_zero_full_loads() -> Result<()> {
    let pool = pg_plan::db().await?;
    let ws = pg_plan::workspace(&pool, "pass6-narrow").await?;
    seed_narrow_workspace(&pool, &ws).await?;

    let conn = pool.get().await?;
    let req_json = json!({
        "capability": null,
        "revisions": [{"number": 4, "title": "Card Checkout", "body": "Checkout flow", "owner": "owner", "reason": "Legacy", "acs": [{"id": "a1", "text": "Accept Visa"}], "confirmed": true, "tasks": {}, "runs": {}, "issues": {}}],
        "comments": {"rc1": {"revision": 4, "actor": "owner", "at": "2026-01-01T00:00:00Z", "text": "Legacy req comment", "kind": "note", "reply_to": null, "ac": null, "withdrawn": false}}
    })
    .to_string();
    conn.execute(
        "DELETE FROM joppa.state_entries WHERE workspace=$1 AND section='requirements' AND key='requirement:r1'",
        &[&ws],
    )
    .await?;
    conn.execute(
        "INSERT INTO joppa.state_entries(workspace,section,key,value) VALUES ($1,'requirements','r1',$2::text::jsonb),($1,'document_overrides','requirement:r2','true'::jsonb),($1,'object_aliases','intake:old-1','\"note:n1\"'::jsonb) ON CONFLICT (workspace,section,key) DO UPDATE SET value=EXCLUDED.value",
        &[&ws, &req_json],
    )
    .await?;
    conn.execute(
        "INSERT INTO joppa.state_entries(workspace,section,key,value,kind,compact) SELECT $1,'objects','domain:extra-'||g,jsonb_set(s.value,'{id}',to_jsonb('extra-'||g::text)),'domain',jsonb_set(s.compact,'{id}',to_jsonb('extra-'||g::text)) FROM joppa.state_entries s, generate_series(1,1000) g WHERE s.workspace=$1 AND s.section='objects' AND s.key='domain:d1'",
        &[&ws],
    )
    .await?;
    conn.execute(
        "INSERT INTO joppa.state_entries(workspace,section,key,value) SELECT $1,'notes','ac:r1/a1',jsonb_set(value,'{description}','\"Visa description prose\"'::jsonb) FROM joppa.state_entries WHERE workspace=$1 AND section='notes' AND key='ac:a1' ON CONFLICT (workspace,section,key) DO UPDATE SET value=EXCLUDED.value",
        &[&ws],
    )
    .await?;

    let touch = "UPDATE joppa.board_cache SET position=position WHERE workspace=$1";
    conn.execute(touch, &[&ws]).await?;
    conn.execute("DELETE FROM joppa.search_state WHERE workspace=$1", &[&ws])
        .await?;
    conn.execute(
        "DELETE FROM joppa.search_pending WHERE workspace=$1",
        &[&ws],
    )
    .await?;
    store::search::build_now(&pool, &ws).await?;

    let targets = [
        ("ac", "a1"),
        ("ac", "a2"),
        ("ac", "a3"),
        ("ac", "a_hid"),
        ("requirement", "r1"),
        ("requirement", "r2"),
        ("note", "n1"),
    ];
    let full_docs = fetch_docs(&pool, &ws, &targets).await?;
    ensure!(
        full_docs.len() == 5,
        "expected 5 docs, got {}",
        full_docs.len()
    );
    let a1 = full_docs.iter().find(|d| d[1] == "a1").unwrap();
    let content = a1[5].as_str().unwrap_or_default();
    let embed = a1[6].as_str().unwrap_or_default();
    ensure!(
        a1[2] == "r1"
            && a1[3] == 4
            && content.contains("Legacy req comment")
            && content.contains("First comment on Visa")
            && embed.contains("Visa description prose"),
        "full baseline missing legacy req or note prose: {a1}"
    );

    // Cold cache narrow rebuild: drop targets, seed stale archived row, queue pending.
    conn.execute(touch, &[&ws]).await?;
    let pos: i64 = conn
        .query_one(
            "SELECT position FROM joppa.board_cache WHERE workspace=$1",
            &[&ws],
        )
        .await?
        .get(0);
    conn.execute(
        "DELETE FROM joppa.search_documents WHERE workspace=$1 AND (kind,local_id) IN (('ac','a1'),('ac','a2'),('ac','a3'),('ac','a_hid'),('requirement','r1'),('requirement','r2'),('note','n1'))",
        &[&ws],
    )
    .await?;
    conn.execute(
        "INSERT INTO joppa.search_documents(workspace,kind,local_id,title,content,embed_content,content_hash) VALUES ($1,'ac','a3','Stale','Stale','Stale','deadbeef')",
        &[&ws],
    )
    .await?;
    let pending = [
        "ac:a1",
        "ac:a2",
        "ac:a3",
        "ac:a_hid",
        "requirement:r1",
        "requirement:r2",
        "note:n1",
    ];
    conn.execute("DELETE FROM joppa.search_pending", &[])
        .await?;
    conn.execute(
        "INSERT INTO joppa.search_pending(workspace,address,position) SELECT $1,unnest($2::text[]),$3",
        &[&ws, &&pending[..], &pos],
    )
    .await?;

    conn.execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements", &[])
        .await?;
    conn.execute("SELECT pg_stat_statements_reset()", &[])
        .await?;
    let loads_before = probe::read(&probe::STATE_LOADS);
    store::search_pending::pass(&pool).await?;
    ensure!(
        probe::read(&probe::STATE_LOADS) == loads_before,
        "narrow build did a full load"
    );
    let full_scans: i64 = conn
        .query_one("SELECT COALESCE(sum(calls),0)::bigint FROM pg_stat_statements WHERE query LIKE '%FROM joppa.state_entries s LEFT JOIN compact%'", &[])
        .await?
        .get(0);
    ensure!(
        full_scans == 0,
        "expected 0 full state_entries scans, got {full_scans}"
    );
    let narrow_docs = fetch_docs(&pool, &ws, &targets).await?;
    ensure!(
        narrow_docs == full_docs,
        "narrow build differed from full-state build"
    );
    Ok(())
}
