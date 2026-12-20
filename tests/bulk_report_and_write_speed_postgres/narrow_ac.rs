use super::{db, exec, op, read_proj};
use anyhow::{Result, ensure};
use joppa::commands::{self, Command};
use joppa::model::Workspace;
use joppa::store;
use serde_json::json;

// ac:2823hz12
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn one_criterion_edit_queues_only_itself_and_mixed_batch_matches_rebuild() -> Result<()> {
    let pool = db().await?;
    let ws = format!("acn-{}", uuid::Uuid::new_v4().simple());
    exec(&pool, &ws, json!({"op":"workspace","title":"NarrowAc"})).await?;
    let tree = store::tree_schema(&pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["ac"]["references"] = json!({});
    types["task"] = json!({"title":"Tasks","role":"task","status":"none","parents":["ac"]});
    exec(
        &pool,
        &ws,
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Tree","types":types}),
    )
    .await?;

    // Seed 1 requirement with 20 sibling ACs (each with a test child) plus a leaf task.
    let mut seed = vec![op(
        json!({"op":"save_object","kind":"requirement","id":"r1","revision":0,"parent":null,"data":{"title":"R1","owner":"owner","body":"B"},"reason":"Seed"}),
    )];
    for i in 0..20 {
        seed.push(op(json!({"op":"save_object","kind":"ac","id":format!("a{i}"),"revision":0,"parent":"requirement:r1","data":{"title":format!("AC {i}"),"owner":"owner","body":"B"},"reason":"Seed"})));
        seed.push(op(json!({"op":"save_object","kind":"test","id":format!("t{i}"),"revision":0,"parent":format!("ac:a{i}"),"data":{"title":format!("t{i}"),"owner":"owner"},"reason":"Seed"})));
    }
    seed.push(op(json!({"op":"save_object","kind":"task","id":"k1","revision":0,"parent":"ac:a0","data":{"title":"Task 1","owner":"owner"},"reason":"Seed"})));
    store::execute_batch(&pool, &ws, "owner", "seed", &seed).await?;

    // Drain search_pending via pass, then edit ONLY ac:a0: search_pending must NOT list the 19 sibling ACs.
    store::search_pending::pass(&pool).await?;
    let conn = pool.get().await?;
    exec(
        &pool,
        &ws,
        json!({"op":"save_object","kind":"ac","id":"a0","revision":1,"parent":"requirement:r1","data":{"title":"AC 0 edited","owner":"owner","body":"B2"},"reason":"Edit"}),
    )
    .await?;
    let pending: Vec<String> = conn
        .query(
            "SELECT address FROM joppa.search_pending WHERE workspace=$1 ORDER BY address",
            &[&ws],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    ensure!(
        pending.contains(&"ac:a0".to_owned())
            && !pending.contains(&"ac:a1".to_owned())
            && !pending.contains(&"requirement:r1".to_owned()),
        "unexpected sibling cascade in search_pending: {pending:?}"
    );

    // Mixed batch: note on ac, save test, archive leaf task, restore leaf task.
    let mixed = vec![
        op(json!({"op":"note","target":"ac:a0","id":"c1","text":"Checked"})),
        op(
            json!({"op":"save_object","kind":"test","id":"t0_extra","revision":0,"parent":"ac:a0","data":{"title":"extra test","owner":"owner"},"reason":"Add"}),
        ),
        op(json!({"op":"archive_object","target":"task:k1","revision":1,"reason":"Done"})),
        op(json!({"op":"restore_object","target":"task:k1","revision":2,"reason":"Reopen"})),
    ];
    store::execute_batch(&pool, &ws, "owner", "mixed", &mixed).await?;

    // Compare live projection and replay against clean-slate backfill_board rebuild.
    let inc = read_proj(&pool, &ws).await?;
    conn.execute("DELETE FROM joppa.objects WHERE workspace=$1", &[&ws])
        .await?;
    conn.execute(
        "UPDATE joppa.board_cache SET first_view='{}'::jsonb WHERE workspace=$1",
        &[&ws],
    )
    .await?;
    store::backfill_board(&pool).await?;
    ensure!(
        read_proj(&pool, &ws).await? == inc,
        "mixed batch projection diverged"
    );

    let ev_sql = "SELECT position, actor, recorded_at::text, command::text, alias FROM joppa.events WHERE workspace=$1 ORDER BY position";
    let mut replayed = Workspace::default();
    for r in conn.query(ev_sql, &[&ws]).await? {
        let (pos, actor, at): (i64, String, String) = (r.get(0), r.get(1), r.get(2));
        let cmd: Command = serde_json::from_str(r.get(3))?;
        replayed.alias = r.get(4);
        commands::apply_replay(&mut replayed, &actor, &cmd, pos as u64, &at)?;
    }
    let live: Vec<(String, i32, bool)> = conn
        .query("SELECT address, revision, present FROM joppa.objects WHERE workspace=$1 ORDER BY address", &[&ws])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let rep: Vec<(String, i32, bool)> = replayed
        .objects
        .iter()
        .map(|(k, o)| (k.clone(), o.current().revision as i32, o.current().present))
        .collect();
    ensure!(live == rep, "replay diverged");
    Ok(())
}
