//! Part of `objects`: `criterion_address` and the items after it, moved from objects.rs unchanged.
use super::*;

pub fn criterion_address(key: &str) -> String {
    if key.contains(':') {
        key.into()
    } else {
        address("ac", key)
    }
}

pub(crate) fn process_key(w: &Workspace, kind: &str, id: &str, legacy_kind: &str) -> String {
    let key = address(kind, id);
    if w.documents_migrated {
        if legacy_kind == "requirement" {
            if let Some(existing) = requirement_key(w, &key) {
                return existing.into();
            }
        } else if let Some((_, _, criterion)) = criterion_record_context(w, &key) {
            return criterion.id.clone();
        }
        return key;
    }
    if kind == legacy_kind { id.into() } else { key }
}

pub(crate) fn requirement_key<'a>(w: &'a Workspace, key: &str) -> Option<&'a str> {
    let key = resolve_address(w, key);
    let obj = w.objects.get(key)?;
    w.requirements
        .get_key_value(key)
        .or_else(|| {
            (obj.kind == "requirement")
                .then(|| w.requirements.get_key_value(&obj.id))
                .flatten()
        })
        .map(|(key, _)| key.as_str())
}

pub(crate) fn document_adapter_fields(
    w: &Workspace,
    kind: &str,
) -> Option<&'static [&'static str]> {
    let configured = schema(w);
    let role = configured.types.get(kind).map(|t| t.role.as_str());
    if w.documents_migrated && role == Some("requirement") {
        return Some(&["title", "body", "owner"]);
    }
    let fields = native_document_fields(match role {
        Some(role @ ("requirement" | "ac")) => role,
        _ => kind,
    });
    if w.body_migrated {
        return fields.map(|f| {
            crate::purpose_migration::task_fields(w, crate::body_migration::body_fields(f))
        });
    }
    fields
}

pub(crate) fn document_rows(w: &Workspace) -> BTreeMap<String, (String, Option<String>, Value)> {
    let mut rows = BTreeMap::new();
    // After migrate_body the typed description and contract are data.body.
    let text = crate::body_migration::text_field(w, "description");
    let mut put = |kind: &str, id: &str, parent: Option<String>, data: Value| {
        rows.insert(address(kind, id), (kind.into(), parent, data));
    };
    for (id, d) in &w.domains {
        put(
            "domain",
            id,
            None,
            json!({"title":d.title,"owner":d.owner,(text):d.description,"archived":d.archived}),
        );
    }
    for (id, c) in &w.capabilities {
        put(
            "capability",
            id,
            c.domain.as_deref().map(|id| address("domain", id)),
            json!({"title":c.title,"owner":c.owner,(text):c.description}),
        );
    }
    for (id, c) in &w.consumers {
        put(
            "consumer",
            id,
            None,
            json!({"title":c.title,"owner":c.owner,(text):c.description}),
        );
    }
    for (id, p) in &w.projects {
        put(
            "project",
            id,
            None,
            json!({"title":id,"repository":p,"owner":w.admin}),
        );
    }
    requirement_rows(w, &w.requirements, &mut put);
    for (id, i) in &w.intake {
        put(
            "intake",
            id,
            None,
            json!({"title":id,"body":i.said,"owner":i.owner.as_ref().unwrap_or(&w.admin),"author":i.author}),
        );
        for (pid, p) in &i.points {
            put(
                "point",
                &format!("{id}/{pid}"),
                Some(address("intake", id)),
                json!({"title":p.said,"owner":i.owner.as_ref().unwrap_or(&w.admin),"kind":p.kind,"answers":p.answers,"outcome":p.outcome,"reason":p.reason,"requirement":p.requirement}),
            );
        }
    }
    rows
}

/// The ledger rows of `requirements`: each requirement with its criteria and its Tasks.
pub(crate) fn requirement_rows(
    w: &Workspace,
    requirements: &BTreeMap<String, std::sync::Arc<crate::model::Requirement>>,
    put: &mut impl FnMut(&str, &str, Option<String>, Value),
) {
    let text = crate::body_migration::text_field(w, "description");
    let contract = crate::body_migration::text_field(w, "contract");
    for (id, q) in requirements {
        if let Some(r) = q.revisions.last() {
            let req_address = requirement_address(id);
            let (req_kind, req_id) = req_address.split_once(':').unwrap();
            let mut data =
                json!({"title":r.title,"body":r.body,"owner":r.owner,"consumers":r.consumers});
            if w.documents_migrated && r.consumers.is_empty() {
                data.as_object_mut().unwrap().remove("consumers");
            }
            put(
                req_kind,
                req_id,
                q.capability.as_deref().map(|id| address("capability", id)),
                data,
            );
            for ac in &r.acs {
                let ac_address = criterion_address(&ac.id);
                let (ac_kind, ac_id) = ac_address.split_once(':').unwrap();
                let mut data = json!({"title":ac.text,(text):ac.description,"owner":ac.owner.as_ref().unwrap_or(&r.owner),"depends_on":ac.depends_on,"before_launch":ac.before_launch});
                if !w.decision_required_migrated {
                    data["decision_required"] = json!(ac.decision());
                }
                put(ac_kind, ac_id, Some(req_address.clone()), data);
            }
            for (tid, t) in &r.tasks {
                let mut data = json!({"title":t.title,"owner":r.owner,(contract):t.contract,"projects":t.projects});
                if !w.purpose_migrated {
                    data["purpose"] = json!(t.purpose);
                }
                let parent = if t.acs.len() == 1 {
                    criterion_address(&t.acs[0])
                } else {
                    // Preserve old bindings without permitting new Tasks with multiple ACs.
                    data["legacy_acs"] = json!(t.acs);
                    requirement_address(id)
                };
                put("task", &format!("{id}/{tid}"), Some(parent), data);
            }
        }
    }
}

/// The parent of `key` in the document ledger (`document_rows`), or None when the ledger has
/// no row for it. A save reads only this parent, so it builds no other row.
pub(crate) fn document_parent(w: &Workspace, key: &str) -> Option<Option<String>> {
    let (kind, id) = key.split_once(':')?;
    let mut found = match kind {
        "domain" if w.domains.contains_key(id) => Some(None),
        "capability" => w
            .capabilities
            .get(id)
            .map(|c| c.domain.as_deref().map(|d| address("domain", d))),
        "consumer" if w.consumers.contains_key(id) => Some(None),
        "project" if w.projects.contains_key(id) => Some(None),
        _ => None,
    };
    let req = w.requirements.get(key).or_else(|| {
        (kind == "requirement")
            .then(|| w.requirements.get(id))
            .flatten()
    });
    if let Some(q) = req.filter(|q| !q.revisions.is_empty()) {
        found = Some(q.capability.as_deref().map(|c| address("capability", c)));
    }
    let check_ac = kind == "ac" || schema(w).types.get(kind).is_some_and(|t| t.role == "ac");
    if check_ac || kind == "task" {
        for (rid, q) in &w.requirements {
            let Some(r) = q.revisions.last() else {
                continue;
            };
            if check_ac
                && r.acs
                    .iter()
                    .any(|a| a.id == key || (kind == "ac" && a.id == id))
            {
                found = Some(Some(requirement_address(rid)));
            }
            if kind == "task"
                && let Some(tid) = id.strip_prefix(rid).and_then(|s| s.strip_prefix('/'))
                && let Some(t) = r.tasks.get(tid)
            {
                found = Some(Some(match t.acs.as_slice() {
                    [ac] => criterion_address(ac),
                    _ => requirement_address(rid),
                }));
            }
        }
    }
    if kind == "intake" && w.intake.contains_key(id) {
        found = Some(None);
    }
    if kind == "point"
        && let Some((src, pid)) = id.split_once('/')
        && w.intake
            .get(src)
            .is_some_and(|i| i.points.contains_key(pid))
    {
        found = Some(Some(address("intake", src)));
    }
    debug_assert_eq!(found, document_rows(w).get(key).map(|(_, p, _)| p.clone()));
    found
}

/// Replay old commands into the same document ledger. Process evidence stays in its original revision.
pub fn sync(w: &mut Workspace, actor: &str, command: &Command, position: u64, at: &str) {
    let flags = (true, false);
    sync_with(w, actor, command, position, at, flags, None, None);
}

/// `sync` with the rows of `scope` only (objects_sync_scope.rs).
pub(crate) fn sync_scoped(
    w: &mut Workspace,
    (actor, command): (&str, &Command),
    (position, at): (u64, &str),
    scope: &Scope,
) {
    let flags = (true, false);
    sync_with(w, actor, command, position, at, flags, None, Some(scope));
}
