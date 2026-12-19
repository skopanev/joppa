//! One search row for each object revision, for a search with all_versions.
//! Only clean prose text enters content and content_hash, so metadata-only revisions share
//! the same content_hash and reuse existing vectors with zero provider requests.
//! A redaction renews affected revision rows so masked secrets leave the table.
use super::*;

const PROJECT: &str = "WITH schema_types AS (
    SELECT COALESCE((SELECT value->'tree_schema'->0->'types' FROM joppa.state_entries WHERE workspace=$1 AND section='meta' AND key=''), '{}'::jsonb) AS types
  )
  INSERT INTO joppa.search_revisions(workspace,address,kind,local_id,revision,title,content,content_hash)
  SELECT x.workspace,x.address,x.kind,x.local_id,x.revision,x.title,x.content,
    encode(sha256(convert_to(left(x.title||E'\\n'||x.content,8000),'UTF8')),'hex')
  FROM (SELECT r.workspace,r.address,split_part(r.address,':',1) AS kind,
      substr(r.address,strpos(r.address,':')+1) AS local_id,r.revision,
      COALESCE(r.document->'data'->>'title',substr(r.address,strpos(r.address,':')+1)) AS title,
      left(COALESCE((
        SELECT string_agg(btrim(e.j #>> '{}'), E'\\n' ORDER BY (e.k <> 'body'), (e.k <> 'text'), e.k)
        FROM jsonb_each(COALESCE(r.document->'data','{}'::jsonb)) AS e(k,j)
        CROSS JOIN LATERAL (SELECT (st.types -> split_part(r.address,':',1)) AS kind_rule) kr
        WHERE jsonb_typeof(e.j)='string' AND btrim(e.j #>> '{}')<>''
          AND e.k NOT IN ('title','archived','owner','assignee','status','stage','priority','tags','depends_on','before_launch','parent_hash','parent_hash_current','parent_changed','contract_hash','commit','workspace','kind','sha256','url','uri','lease','token','hash')
          AND e.k !~ '(_hash|_sha256|_sha1|_md5|_id|_ids|_at|_url|_uri|_token|_lease)$'
          AND NOT COALESCE((kr.kind_rule->'references') ? e.k, false)
          AND (NOT COALESCE((kr.kind_rule->'fields') ? e.k, false)
            OR (kr.kind_rule->'fields'->e.k->>'type' = 'text'
              AND COALESCE(kr.kind_rule->'fields'->e.k->>'from', 'own') = 'own'
              AND NOT COALESCE((kr.kind_rule->'fields'->e.k->>'key_write')::boolean, false)
              AND (kr.kind_rule->'fields'->e.k->>'reset_on_change') IS DISTINCT FROM 'false'))
          AND (e.k IN ('body','text') OR (btrim(e.j #>> '{}') !~ '^user-[0-9a-f]{12,}$' AND btrim(e.j #>> '{}') !~ '^[0-9a-fA-F]{32,}$'))
      ),''),60000) AS content
    FROM joppa.object_revisions r
    CROSS JOIN schema_types st
    WHERE r.workspace=$1 AND ($2::text[] IS NULL OR r.address=ANY($2))
      AND ($3::boolean OR NOT EXISTS(SELECT 1 FROM joppa.search_revisions s
        WHERE s.workspace=r.workspace AND s.address=r.address AND s.revision=r.revision))
    ORDER BY r.address,r.revision) x
  ON CONFLICT(workspace,address,revision) DO UPDATE SET title=EXCLUDED.title,content=EXCLUDED.content,
    content_hash=EXCLUDED.content_hash,embedding=NULL,embedding_profile=NULL,attempts=0,last_error=NULL
  WHERE search_revisions.content_hash<>EXCLUDED.content_hash OR search_revisions.title<>EXCLUDED.title OR search_revisions.content<>EXCLUDED.content";

/// Add the missing revision rows of the selected objects. When `renew` is true, also renew
/// existing rows whose text changed, such as after a redaction. The rows go in address order,
/// so two passes lock them in one order.
pub(super) async fn project(
    client: &impl GenericClient,
    workspace: &str,
    selected: Option<&std::collections::BTreeSet<String>>,
    renew: bool,
) -> Result<()> {
    let selected = selected.map(|s| s.iter().cloned().collect::<Vec<_>>());
    client
        .execute(PROJECT, &[&workspace, &selected, &renew])
        .await?;
    Ok(())
}

/// The hourly pass of one workspace: the missing rows of all objects. The pass holds the
/// search lock of the workspace, so it never meets another search builder, and a write never
/// waits for it.
pub(super) async fn reconcile(pool: &Pool, workspace: &str) -> Result<()> {
    let mut conn = pool.get().await?;
    let tx = conn.transaction().await?;
    tx.execute(super::search_pending::LOCK, &[&workspace])
        .await?;
    project(&*tx, workspace, None, false).await?;
    tx.commit().await?;
    // The hourly reconcile pass builds the rows of every workspace: it frees them here.
    super::stream::trim_heap();
    Ok(())
}
