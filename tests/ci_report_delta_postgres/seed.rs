//! Fast SQL template seeder for the 10k CI delta workspace benchmark.
use super::pg_plan;
use anyhow::Result;
use joppa::store;
use serde_json::{Value, json};

pub(crate) const REQS: i64 = 250;
pub(crate) const ACS: i64 = 2_500;
pub(crate) const ACTIVE_TESTS: i64 = 9_800;
pub(crate) const SIBLING_TESTS: i64 = 1_200;

pub(crate) async fn seed_10k_workspace(pool: &pg_plan::Pool) -> Result<String> {
    let ws = pg_plan::workspace(pool, "ci10k").await?;
    let write = async |req: &str, cmd: Value| {
        store::execute_remote_input(pool, &ws, "owner", req, &cmd).await
    };
    let tree = store::tree_schema(pool, &ws, "owner", None).await?;
    let mut types = tree["schema"]["types"].clone();
    types["requirement"]["root"] = json!(true);
    types["requirement"]["fields"]["health"] = json!({
        "type":"enum","values":["red","blue","green","orange"],"from":"status",
        "map":{"red":"red","blue":"blue","green":"green","orange":"orange"}
    });
    types["ac"]["references"] = json!({});
    let tr = json!({
        "statuses":{"pass":"pass","fail":"fail","skip":"skip","todo":"todo"},
        "green_if_all":["pass"],"red_if_any":["fail"],"same_commit":"fail_wins",
        "reset_on_change":true,"max_tests":200,"max_results":1000,"failure_field":"note",
        "fields":[
            {"name":"note","title":"Note","type":"text","max_length":1024},
            {"name":"env","title":"Env","type":"enum","values":["dev","staging","prod"]},
            {"name":"repo","title":"Repo","type":"enum","values":["svc","app"]}
        ]
    });
    write(
        "schema",
        json!({"op":"set_tree_schema","revision":tree["schema"]["revision"],"reason":"Dims","types":types,"filters":["env"],"test_results":tr}),
    )
    .await?;
    write("r0", json!({"op":"save_object","kind":"requirement","id":"r0","revision":0,"parent":null,"data":{"title":"R0","owner":"owner","body":"B"},"reason":"Seed"})).await?;
    write("a0", json!({"op":"save_object","kind":"ac","id":"a0","revision":0,"parent":"requirement:r0","data":{"title":"A0","owner":"owner","body":"B"},"reason":"Seed"})).await?;
    write("m0", json!({"op":"save_object","kind":"ac","id":"manual0","revision":0,"parent":"requirement:r0","data":{"title":"Manual AC","owner":"owner","body":"B"},"reason":"Seed"})).await?;
    write("att0", json!({"op":"attach","target":"ac:manual0","id":"f0","name":"proof.txt","content_type":"text/plain","size":4,"hash":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","check_result":"pass"})).await?;
    write("t0", json!({"op":"save_object","kind":"test","id":"t0","revision":0,"parent":"ac:a0","data":{"title":"suite > t0","owner":"owner"},"reason":"Seed"})).await?;
    write("s0", json!({"op":"save_object","kind":"test","id":"s0","revision":0,"parent":"ac:a0","data":{"title":"other > s0","owner":"owner"},"reason":"Seed"})).await?;

    let mut conn = pool.get().await?;
    let tx = conn.transaction().await?;
    tx.execute(
        "INSERT INTO joppa.state_entries(workspace,section,key,value,kind,compact)
         SELECT $1,'objects','requirement:r'||g,jsonb_set(s.value,'{id}',to_jsonb('r'||g::text)),'requirement',jsonb_set(s.compact,'{id}',to_jsonb('r'||g::text))
         FROM joppa.state_entries s, generate_series(1::bigint,$2::bigint) g
         WHERE s.workspace=$1 AND s.section='objects' AND s.key='requirement:r0'",
        &[&ws, &(REQS - 1)],
    )
    .await?;
    tx.execute(
        "INSERT INTO joppa.objects(workspace,address,kind,local_id,revision,parent,present,title,owner,description,document_at,inbox_status,document,signal,process)
         SELECT $1,'requirement:r'||g,'requirement','r'||g,1,NULL,true,'R'||g,'owner','B',o.document_at,o.inbox_status,o.document,o.signal,o.process
         FROM joppa.objects o, generate_series(1::bigint,$2::bigint) g
         WHERE o.workspace=$1 AND o.address='requirement:r0'",
        &[&ws, &(REQS - 1)],
    )
    .await?;
    tx.execute(
        "INSERT INTO joppa.state_entries(workspace,section,key,value,kind,compact)
         SELECT $1,'objects','ac:a'||g,
           jsonb_set(jsonb_set(s.value,'{id}',to_jsonb('a'||g::text)),'{revisions,0,parent}',to_jsonb('requirement:r'||(g/10)::text)),'ac',
           jsonb_set(jsonb_set(s.compact,'{id}',to_jsonb('a'||g::text)),'{revisions,0,parent}',to_jsonb('requirement:r'||(g/10)::text))
         FROM joppa.state_entries s, generate_series(1::bigint,$2::bigint) g
         WHERE s.workspace=$1 AND s.section='objects' AND s.key='ac:a0'",
        &[&ws, &(ACS - 1)],
    )
    .await?;
    tx.execute(
        "INSERT INTO joppa.objects(workspace,address,kind,local_id,revision,parent,present,title,owner,description,document_at,inbox_status,document,signal,process)
         SELECT $1,'ac:a'||g,'ac','a'||g,1,'requirement:r'||(g/10),true,'A'||g,'owner','B',o.document_at,o.inbox_status,o.document,o.signal,o.process
         FROM joppa.objects o, generate_series(1::bigint,$2::bigint) g
         WHERE o.workspace=$1 AND o.address='ac:a0'",
        &[&ws, &(ACS - 1)],
    )
    .await?;
    tx.execute(
        "INSERT INTO joppa.state_entries(workspace,section,key,value,kind,compact)
         SELECT $1,'objects','test:t'||g,
           jsonb_set(jsonb_set(jsonb_set(s.value,'{id}',to_jsonb('t'||g::text)),'{revisions,0,parent}',to_jsonb('ac:a'||(g%$3)::text)),'{revisions,0,data,title}',to_jsonb('suite > t'||g::text)),'test',
           jsonb_set(jsonb_set(jsonb_set(s.compact,'{id}',to_jsonb('t'||g::text)),'{revisions,0,parent}',to_jsonb('ac:a'||(g%$3)::text)),'{revisions,0,data,title}',to_jsonb('suite > t'||g::text))
         FROM joppa.state_entries s, generate_series(1::bigint,$2::bigint) g
         WHERE s.workspace=$1 AND s.section='objects' AND s.key='test:t0'",
        &[&ws, &(ACTIVE_TESTS - 1), &ACS],
    )
    .await?;
    tx.execute(
        "INSERT INTO joppa.objects(workspace,address,kind,local_id,revision,parent,present,title,owner,description,document_at,inbox_status,document,signal,process)
         SELECT $1,'test:t'||g,'test','t'||g,1,'ac:a'||(g%$3),true,'suite > t'||g,'owner','',o.document_at,o.inbox_status,
           jsonb_set(o.document,'{data,title}',to_jsonb('suite > t'||g::text)),o.signal,o.process
         FROM joppa.objects o, generate_series(1::bigint,$2::bigint) g
         WHERE o.workspace=$1 AND o.address='test:t0'",
        &[&ws, &(ACTIVE_TESTS - 1), &ACS],
    )
    .await?;
    tx.execute(
        "INSERT INTO joppa.state_entries(workspace,section,key,value,kind,compact)
         SELECT $1,'objects','test:s'||g,
           jsonb_set(jsonb_set(jsonb_set(s.value,'{id}',to_jsonb('s'||g::text)),'{revisions,0,parent}',to_jsonb('ac:a'||(g*2)::text)),'{revisions,0,data,title}',to_jsonb('other > s'||g::text)),'test',
           jsonb_set(jsonb_set(jsonb_set(s.compact,'{id}',to_jsonb('s'||g::text)),'{revisions,0,parent}',to_jsonb('ac:a'||(g*2)::text)),'{revisions,0,data,title}',to_jsonb('other > s'||g::text))
         FROM joppa.state_entries s, generate_series(1::bigint,$2::bigint) g
         WHERE s.workspace=$1 AND s.section='objects' AND s.key='test:s0'",
        &[&ws, &(SIBLING_TESTS - 1)],
    )
    .await?;
    tx.execute(
        "INSERT INTO joppa.objects(workspace,address,kind,local_id,revision,parent,present,title,owner,description,document_at,inbox_status,document,signal,process)
         SELECT $1,'test:s'||g,'test','s'||g,1,'ac:a'||(g*2),true,'other > s'||g,'owner','',o.document_at,o.inbox_status,
           jsonb_set(o.document,'{data,title}',to_jsonb('other > s'||g::text)),o.signal,o.process
         FROM joppa.objects o, generate_series(1::bigint,$2::bigint) g
         WHERE o.workspace=$1 AND o.address='test:s0'",
        &[&ws, &(SIBLING_TESTS - 1)],
    )
    .await?;
    tx.execute(
        "INSERT INTO joppa.state_entries(workspace,section,key,value)
         SELECT $1,'former_test_titles','test:t'||g,jsonb_build_array('legacy > t'||g::text)
         FROM generate_series(0::bigint, 2999::bigint) g",
        &[&ws],
    )
    .await?;
    tx.execute(
        "UPDATE joppa.board_cache SET first_view=first_view-'status_projection' WHERE workspace=$1",
        &[&ws],
    )
    .await?;
    tx.commit().await?;
    store::catch_up_statuses(pool, false).await?;
    Ok(ws)
}
