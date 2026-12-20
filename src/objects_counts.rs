//! The aggregate counts of a list read (src/node_counts.rs). One statement counts the nodes
//! that the node filters keep, with the read rights and the archived rule of the list: the
//! present nodes, and the current archived nodes too when `status` names the archived tone.
//! Without a filter, the list and the count keep the roots. A group_by counts every node.
use super::*;
use crate::node_counts::{Aggregate, Key};

pub async fn count_objects(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    filter: &crate::node_filter::NodeFilter,
    aggregate: &Aggregate,
    all_versions: bool,
) -> Result<Value> {
    let started = std::time::Instant::now();
    let (mut conn, workspace) = authorized(pool, workspace, actor).await?;
    let conn = conn
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    let archived = all_versions || filter.archived();
    let roots = matches!(aggregate, Aggregate::Count);
    let mut mark = std::time::Instant::now();
    let bound = match crate::store::state_cache::snapshot_key(&*conn, &workspace).await? {
        Some(snapshot) => {
            crate::node_filter::memo::scoped_at(
                &workspace,
                snapshot,
                Box::pin(crate::node_filter::bind(
                    &*conn, &workspace, filter, roots, archived,
                )),
            )
            .await?
        }
        None => {
            Box::pin(crate::node_filter::bind(
                &*conn, &workspace, filter, roots, archived,
            ))
            .await?
        }
    };
    let bind_ms = mark.elapsed().as_millis();
    // $1 is the workspace, $2 the archived flag, $3 to $10 the clause, $11 on the data fields.
    let keys: &[Key] = match aggregate {
        Aggregate::Count => &[],
        Aggregate::GroupBy(keys) => keys,
    };
    let mut fields: Vec<&str> = vec![];
    let (mut joins, mut ancestors) = (String::new(), vec![]);
    let clause = bound.clause(3);
    let mut values: Vec<String> = vec![];
    for (i, key) in keys.iter().enumerate() {
        values.push(match key {
            Key::Kind => "to_jsonb(o.kind)".to_owned(),
            Key::Status => format!("to_jsonb({})", tone(&bound)),
            Key::Owner => "to_jsonb(o.owner)".to_owned(),
            // An empty assignee is no assignee, as in the assignee filter.
            Key::Assignee => format!("to_jsonb(NULLIF({},''))", crate::node_filter::ASSIGNEE),
            // A JSON null is a missing value.
            Key::Data { field, .. } => {
                fields.push(field);
                let data = crate::computed_fields::DATA_SQL;
                format!("NULLIF({data}->${}::text,'null'::jsonb)", 10 + fields.len())
            }
            // The direct parent, also through an older alias. A root has no parent: null.
            Key::Parent { field, .. } => {
                fields.push(field);
                joins.push_str(&format!(" LEFT JOIN joppa.object_aliases pa{i} ON pa{i}.workspace=o.workspace AND pa{i}.address=o.parent LEFT JOIN joppa.objects p{i} ON p{i}.workspace=o.workspace AND p{i}.address=COALESCE(pa{i}.target,o.parent) AND (p{i}.present OR $2)"));
                let data = crate::computed_fields::DATA_SQL.replace("o.", &format!("p{i}."));
                format!("NULLIF({data}->${}::text,'null'::jsonb)", 10 + fields.len())
            }
            Key::Ancestor { kind, .. } => {
                fields.push(kind);
                ancestors.push(ancestor(i, 10 + fields.len()));
                joins.push_str(&format!(" LEFT JOIN an{i} ON an{i}.start=o.parent"));
                format!("to_jsonb(an{i}.ancestor)")
            }
        });
    }
    let (with, rows) = if ancestors.is_empty() {
        (
            String::new(),
            format!(
                "FROM joppa.objects o{joins} WHERE o.workspace=$1 AND (o.present OR $2) AND {clause}"
            ),
        )
    } else {
        let base = format!(
            "base AS MATERIALIZED (SELECT o.workspace,o.address,o.kind,o.owner,o.parent,o.signal,o.rollup,o.dim_tones,o.document,o.computed FROM joppa.objects o WHERE o.workspace=$1 AND (o.present OR $2) AND {clause})"
        );
        (
            format!("WITH RECURSIVE {base},{} ", ancestors.join(",")),
            format!("FROM base o{joins}"),
        )
    };
    let query = if values.is_empty() {
        format!("SELECT count(*) {rows}")
    } else {
        let n = values.len();
        let named: Vec<String> = (0..n).map(|i| format!("{} AS k{i}", values[i])).collect();
        let read: Vec<String> = (0..n).map(|i| format!("k{i}::text")).collect();
        let order: Vec<String> = (0..n).map(|i| format!("k{i} ASC NULLS LAST")).collect();
        let by: Vec<String> = (1..=n).map(|i| i.to_string()).collect();
        format!(
            "{with}SELECT {},n FROM (SELECT {},count(*) AS n {rows} GROUP BY {}) g ORDER BY {}",
            read.join(","),
            named.join(","),
            by.join(","),
            order.join(",")
        )
    };
    let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&workspace, &archived];
    params.extend(bound.params());
    params.extend(
        fields
            .iter()
            .map(|f| f as &(dyn tokio_postgres::types::ToSql + Sync)),
    );
    mark = std::time::Instant::now();
    let found = conn.query(&query, &params).await?;
    let query_ms = mark.elapsed().as_millis();
    // The read-only transaction ends here, so no ROLLBACK runs later on drop.
    conn.commit().await?;
    log_span(
        if keys.is_empty() { "count" } else { "group_by" },
        &workspace,
        filter,
        bind_ms,
        query_ms,
        started.elapsed().as_millis(),
    );
    if keys.is_empty() {
        let total: i64 = found.first().map_or(0, |r| r.get(0));
        return Ok(json!({"total": total}));
    }
    let mut total = 0;
    let mut groups = vec![];
    for row in &found {
        let mut group = serde_json::Map::new();
        for (i, key) in keys.iter().enumerate() {
            let value = row.get::<_, Option<&str>>(i).map(serde_json::from_str);
            group.insert(
                key.sent().to_owned(),
                value.transpose()?.unwrap_or(Value::Null),
            );
        }
        let count: i64 = row.get(keys.len());
        total += count;
        group.insert("count".into(), json!(count));
        groups.push(Value::Object(group));
    }
    Ok(json!({"total": total, "groups": groups}))
}

/// The nearest ancestor of the type `$n` for each distinct parent of `base`, as the view an{i}.
/// The walk starts at the direct parent, resolves aliases, stops at the first node of the type,
/// and takes at most 100 steps so a cycle ends.
fn ancestor(i: usize, n: usize) -> String {
    format!(
        "up{i}(start,cur,kind,parent,depth) AS (SELECT s.parent,p.address,p.kind,p.parent,1 FROM (SELECT DISTINCT parent FROM base WHERE parent IS NOT NULL) s LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.address=s.parent JOIN joppa.objects p ON p.workspace=$1 AND p.address=COALESCE(a.target,s.parent) AND (p.present OR $2)
        UNION ALL SELECT u.start,p.address,p.kind,p.parent,u.depth+1 FROM up{i} u LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.address=u.parent JOIN joppa.objects p ON p.workspace=$1 AND p.address=COALESCE(a.target,u.parent) AND (p.present OR $2) WHERE u.kind<>${n}::text AND u.parent IS NOT NULL AND u.depth<100),
        an{i} AS (SELECT start,cur AS ancestor FROM up{i} WHERE kind=${n}::text)"
    )
}

/// The status tone of a node, as the list gives it: the tone of the combination that the
/// data filter names, else the stored tone.
fn tone(bound: &crate::node_filter::Bound) -> String {
    let tone = crate::node_filter::TONE;
    match bound.combination {
        // $10 is the data parameter of the clause: the envelope with the combination key.
        Some(_) => format!("COALESCE(o.dim_tones->>($10::text::jsonb->>'key'),{tone})"),
        None => tone.to_owned(),
    }
}

fn log_span(
    mode: &str,
    workspace: &str,
    f: &crate::node_filter::NodeFilter,
    bind_ms: u128,
    query_ms: u128,
    total_ms: u128,
) {
    if total_ms < 500 {
        return;
    }
    let flags: Vec<&str> = [
        (f.parent.is_some() || f.parents.is_some(), "parent"),
        (f.kinds.is_some(), "kind"),
        (f.data.is_some(), "data"),
        (f.not_data.is_some(), "not_data"),
        (f.has_tests.is_some(), "has_tests"),
        (f.comment_prefix.is_some(), "comment"),
        (f.blocked.is_some(), "blocked"),
        (f.sets.is_set(), "sets"),
        (f.changed.is_some(), "changed"),
        (f.range.is_some(), "range"),
        (f.empty.is_some(), "empty"),
        (f.filled.is_some(), "filled"),
        (!f.children.is_empty(), "children"),
        (f.tiers.is_some(), "tiers"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    eprintln!(
        "joppa: span objects mode={mode} workspace={workspace} flags={} bind_ms={bind_ms} query_ms={query_ms} total_ms={total_ms}",
        flags.join(","),
    );
}
