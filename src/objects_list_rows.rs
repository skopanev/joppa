//! The list read, part 2: the list query and the decoration of its rows.
use super::*;

// The objects linked to $8 in either direction, and $8 itself as parent.
const RELATED: &str = "o.parent=$8 OR EXISTS (SELECT 1 FROM joppa.object_links l WHERE l.workspace=o.workspace
                AND (l.relation IN ('depends_on','related') OR l.relation LIKE 'reference:%') AND ((l.source=o.address AND l.target IN (SELECT $8 UNION SELECT address FROM joppa.object_aliases WHERE workspace=o.workspace AND target=$8)) OR (l.target=o.address AND l.source=$8)))";
// The holders of the relation key $18 and the targets of its edges.
const MEMBER: &str = "o.document->'relations' ? $18
                OR EXISTS (SELECT 1 FROM joppa.object_links l JOIN joppa.objects s ON s.workspace=l.workspace AND s.address=l.source AND (s.present OR $17)
                    WHERE l.workspace=o.workspace AND l.relation=$18 AND l.target IN (SELECT o.address UNION SELECT address FROM joppa.object_aliases WHERE workspace=o.workspace AND target=o.address))";

// The body moved from read_objects unchanged, so it keeps `&*conn` on a borrowed transaction.
#[allow(clippy::too_many_arguments, clippy::borrow_deref_ref)]
pub(super) async fn list_rows(
    conn: &tokio_postgres::Transaction<'_>,
    workspace: String,
    public: String,
    position: i64,
    prefix: String,
    selected: std::collections::BTreeMap<String, objects::TreeType>,
    scope: &ObjectScope<'_>,
    plan: super::object_list::ListPlan<'_>,
) -> Result<Value> {
    let super::object_list::ListPlan {
        related_to,
        limit,
        inbox,
        after_processed,
        after,
        bound,
        after_filter,
        order,
        in_relation,
        needs,
        offset,
    } = plan;
    let filter = bound.clause_at([3, 4, 11, 12, 13, 14, 15, 16]);
    // The order of the list: the default order, or the order of the request from $19.
    let ranks = bound.ranks.as_ref();
    let sorted =
        super::object_list_order::sorted(conn, &workspace, scope, &selected, needs, ranks).await?;
    let order = sorted.sql.as_deref().unwrap_or(&order);
    let f = bound.params();
    // A status list with the archived tone or all_versions also keeps the current archived nodes.
    let archived = scope.all_versions || scope.filter.archived();
    // A member read ($18) keeps the holders of the key and the targets of its edges. The
    // document of a holder has the key in its relations, also a key with no edges. A list
    // without related_to or a member key reads no edge (ac:1z012wub).
    let related = match related_to.is_some() {
        true => RELATED,
        false => "$8::text IS NULL",
    };
    let member = match in_relation.is_some() {
        true => MEMBER,
        false => "$18::text IS NULL",
    };
    let source = match sorted.sql.is_none() {
        true => format!(
            "(SELECT o.address,o.total FROM (SELECT o.address,o.inbox_status,count(*) OVER() AS total FROM joppa.objects o
                WHERE o.workspace=$1 AND (o.present OR $17) AND {filter} AND ($7::text IS NULL OR o.inbox_status=$7) AND ({related}) AND ({member})) o
                WHERE {after_filter} ORDER BY {order} LIMIT $5 OFFSET {offset}) p
            JOIN joppa.objects o ON o.workspace=$1 AND o.address=p.address
            LEFT JOIN joppa.object_aliases a ON a.workspace=o.workspace AND a.target=o.address
            ORDER BY {order}"
        ),
        false => format!(
            "(SELECT o.address,o.total FROM (SELECT o.address,count(*) OVER() AS total FROM joppa.objects o
                WHERE o.workspace=$1 AND (o.present OR $17) AND {filter} AND ($7::text IS NULL OR o.inbox_status=$7) AND ({related}) AND ({member})) o) p
            JOIN joppa.objects o ON o.workspace=$1 AND o.address=p.address
            LEFT JOIN joppa.object_aliases a ON a.workspace=o.workspace AND a.target=o.address
            WHERE {after_filter} ORDER BY {order} LIMIT $5 OFFSET {offset}"
        ),
    };
    let query = format!(
        r#"
        SELECT o.address,o.kind,o.local_id,o.revision,o.parent,o.title,o.owner,
            (SELECT id FROM joppa.item_ids WHERE workspace=o.workspace AND kind=COALESCE(split_part(a.address,':',1),o.kind)
                AND local_id=COALESCE(split_part(a.address,':',2),o.local_id) AND namespace=$6),
            o.document_at,o.description,o.signal::text,o.present,o.inbox_status,o.process::text,
            CASE WHEN $10::boolean THEN {data}::text END,p.total,
            (SELECT count(*) FROM joppa.objects c WHERE c.workspace=o.workspace AND c.parent=o.address AND c.present),
            CASE WHEN $10::boolean THEN (o.document->'relations')::text END,
            o.document->'data'->>'assignee',COALESCE(o.computed,'{{}}'::jsonb)::text,
            o.document->>'parent_hash',o.parent_hash_current,o.contract_hash
        FROM {source}
    "#,
        data = crate::computed_fields::DATA_SQL
    );
    let page = (limit + 1) as i64;
    let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![
        &workspace,
        &after,
        f[0],
        f[1],
        &page,
        &prefix,
        &scope.note_status,
        &related_to,
        &after_processed,
        &scope.data,
        f[2],
        f[3],
        f[4],
        f[5],
        f[6],
        f[7],
        &archived,
        &in_relation,
    ];
    params.extend(
        sorted
            .params
            .iter()
            .map(|p| p.as_ref() as &(dyn tokio_postgres::types::ToSql + Sync)),
    );
    let rows = conn.query(&query, &params).await?;
    // `total` counts every matching object, also the objects before the cursor.
    let total: i64 = rows.first().map_or(0, |r| r.get(15));
    let more = rows.len() > limit;
    let mut items:Vec<Value>=rows.iter().take(limit).map(|r|json!({"address":r.get::<_,String>(0),"kind":r.get::<_,String>(1),"id":r.get::<_,String>(2),"revision":r.get::<_,i32>(3),"parent":r.get::<_,Option<String>>(4),"title":r.get::<_,String>(5),"owner":r.get::<_,Option<String>>(6),"item_id":r.get::<_,Option<String>>(7),"at":r.get::<_,Option<String>>(8),"body":r.get::<_,Option<String>>(9),"signal":serde_json::from_str::<Value>(r.get(10)).unwrap_or_else(|_|json!({})),"present":r.get::<_,bool>(11),"note_status":if selected.get(&r.get::<_,String>(1)).is_some_and(|t| t.inbox.unwrap_or(false)) {json!(r.get::<_,String>(12))}else{Value::Null}})).collect();
    for (item, row) in items.iter_mut().zip(rows.iter()) {
        item["process"] = serde_json::from_str::<Value>(row.get(13))?;
        if let Some(data) = row.get::<_, Option<String>>(14) {
            item["data"] = serde_json::from_str::<Value>(&data)?;
        }
        if !item["note_status"].is_null() {
            item["status"] = item["note_status"].clone();
        }
        item["children"] = json!(row.get::<_, i64>(16));
        // The computed values, apart from the data, for `fields: ["computed"]`.
        item["computed"] = super::cards::strip_nulls(serde_json::from_str(row.get(19))?);
        crate::read_compact::parent_hash_facts(item, row.get(22), (row.get(20), row.get(21)));
        // Who holds the work: a member ID or an agent alias.
        if let Some(assignee) = row.get::<_, Option<String>>(18).filter(|a| !a.is_empty()) {
            item["assignee"] = json!(assignee);
        }
        // A read with data also gives the stored relations: {key: {title?, edges}}.
        if let Some(relations) = row.get::<_, Option<String>>(17) {
            item["relations"] = serde_json::from_str::<Value>(&relations)?;
        }
    }
    if scope.data {
        filter_list_relations(conn, &workspace, &mut items, archived).await?;
    }
    if let Some(facts) = &sorted.facts {
        facts.decorate(&mut items);
    }
    // The decoration comes from the status projection of the last write.
    apply_rollups(&*conn, &workspace, &mut items).await?;
    if needs.notes || needs.counts || needs.references {
        let list_needs = CardNeeds {
            all_versions: archived,
            ..needs
        };
        super::cards::add_list_facts(conn, &workspace, &selected, &mut items, list_needs).await?;
    }
    // A dimension value of the data filter gives each row its tone for that combination.
    if let Some(key) = &bound.combination {
        let set: fn(&mut Value, &str) = |item, tone| item["signal"]["tone"] = json!(tone);
        super::dimensions::read_tones(&*conn, &workspace, key, &mut items, set).await?;
    }
    let next = more.then(|| {
        if scope.ordered() {
            return crate::dependency_order::next_cursor(position, offset, limit);
        }
        let last = items.last().unwrap();
        let address = last["address"].as_str().unwrap();
        if inbox {
            format!(
                "{position}:{}:{address}",
                u8::from(last["note_status"] == "processed")
            )
        } else {
            format!("{position}:{address}")
        }
    });
    Ok(
        json!({"workspace":public,"position":position,"total":total,"items":items,"next_cursor":next}),
    )
}

/// Filter archived targets from stored relations on list items unless `archived` is set.
async fn filter_list_relations(
    conn: &tokio_postgres::Transaction<'_>,
    workspace: &str,
    items: &mut [Value],
    archived: bool,
) -> Result<()> {
    let targets: std::collections::BTreeSet<String> = items
        .iter()
        .flat_map(|i| i["relations"].as_object().into_iter().flatten())
        .flat_map(|(_, r)| r["edges"].as_array().into_iter().flatten())
        .filter_map(|e| e["to"].as_str().map(str::to_owned))
        .collect();
    if targets.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = targets.into_iter().collect();
    let sql = "SELECT t.address,o.present FROM unnest($2::text[]) t(address) LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.address=t.address JOIN joppa.objects o ON o.workspace=$1 AND o.address=COALESCE(a.target,t.address)";
    let present: std::collections::BTreeMap<String, bool> = conn
        .query(sql, &[&workspace, &list])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    for item in items.iter_mut() {
        for (_, r) in item["relations"].as_object_mut().into_iter().flatten() {
            let Some(edges) = r["edges"].as_array_mut() else {
                continue;
            };
            if archived {
                for e in edges.iter_mut() {
                    if present.get(e["to"].as_str().unwrap_or("")) != Some(&true) {
                        e["present"] = json!(false);
                    }
                }
            } else {
                edges.retain(|e| present.get(e["to"].as_str().unwrap_or("")) == Some(&true));
            }
        }
    }
    Ok(())
}
