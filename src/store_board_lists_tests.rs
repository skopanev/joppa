//! Unit tests proving incremental `apply_delta` matches full board list recomputation.
use super::*;

fn full_lists(state: &Workspace) -> (Value, Value, Value) {
    let mut counts = BTreeMap::<&str, usize>::new();
    for o in state.objects.values().filter(|o| o.current().present) {
        *counts.entry(&o.kind).or_default() += 1;
    }
    let current = crate::objects::schema(state);
    let fields = current.filters.as_deref().unwrap_or_default();
    let filters = crate::filter_fields::values(state, fields);
    let enums = crate::field_types::enum_values(state);
    let dimensions = crate::filter_dimensions::dimensions(state);
    let filters = crate::filter_dimensions::with_values(filters, &enums);
    let filters = crate::filter_dimensions::with_values(filters, &dimensions);
    let assignees = json!(crate::filter_fields::assignees(state));
    (filters, assignees, json!(counts))
}

fn make_obj(kind: &str, id: &str, present: bool, data: Value) -> Arc<Object> {
    Arc::new(Object {
        kind: kind.into(),
        id: id.into(),
        parent_override: false,
        revisions: vec![crate::objects::ObjectRevision {
            revision: 1,
            schema_revision: 1,
            parent: None,
            data,
            relations: Default::default(),
            older_links: Default::default(),
            actor: "owner".into(),
            alias: None,
            at: "2026-01-01T00:00:00Z".into(),
            position: 1,
            reason: "seed".into(),
            present,
            contract: None,
            parent_hash: None,
            ref_order: None,
        }],
    })
}

fn workspace_with_filters(filters: &[&str]) -> Workspace {
    let mut w = Workspace::default();
    let mut schema = crate::objects::schema(&w);
    schema.filters = Some(filters.iter().map(|s| (*s).to_owned()).collect());
    w.tree_schema = vec![schema];
    w
}

#[test]
fn incremental_lists_match_full_recompute_on_adds_edits_archives_and_caps() {
    let mut prev = workspace_with_filters(&["tags", "priority", "flag"]);
    prev.objects.insert(
        "domain:d1".into(),
        make_obj(
            "domain",
            "d1",
            true,
            json!({"title":"D1","assignee":"alice","priority":"p1","tags":["api","web"],"flag":true}),
        ),
    );
    prev.objects.insert(
        "domain:d2".into(),
        make_obj(
            "domain",
            "d2",
            true,
            json!({"title":"D2","assignee":"bob","priority":"p1","tags":["web"],"flag":false}),
        ),
    );
    let stored = full_lists(&prev);
    let dims = crate::filter_dimensions::dimensions(&prev);

    // 1. Add new object + edit existing object's tag and assignee (bob removed, carol added).
    let mut next = prev.clone();
    next.objects.insert(
        "domain:d2".into(),
        make_obj(
            "domain",
            "d2",
            true,
            json!({"title":"D2","assignee":"carol","priority":"p0","tags":["cli"],"flag":false}),
        ),
    );
    next.objects.insert(
        "ac:a1".into(),
        make_obj(
            "ac",
            "a1",
            true,
            json!({"title":"A1","assignee":"alice","priority":"p2","tags":["ops"]}),
        ),
    );
    let got = apply_delta(&next, &prev, &dims, stored).unwrap();
    assert_eq!(got, full_lists(&next));

    // 2. Archive d1 (removes "api" and flag=true, keeps "alice" via ac:a1).
    let prev2 = next.clone();
    let mut next2 = prev2.clone();
    next2.objects.insert(
        "domain:d1".into(),
        make_obj(
            "domain",
            "d1",
            false,
            json!({"title":"D1","assignee":"alice","priority":"p1","tags":["api","web"],"flag":true}),
        ),
    );
    let got2 = apply_delta(&next2, &prev2, &dims, got).unwrap();
    assert_eq!(got2, full_lists(&next2));

    // 3. Capped MAX_VALUES + removing an entry exposes the 201st value.
    let mut capped = workspace_with_filters(&["tags"]);
    for i in 0..=MAX_VALUES + 5 {
        let tag = format!("t{i:04}");
        let assignee = format!("u{i:04}");
        capped.objects.insert(
            format!("domain:k{i}"),
            make_obj(
                "domain",
                &format!("k{i}"),
                true,
                json!({"title":"K","assignee":assignee,"tags":[tag]}),
            ),
        );
    }
    let stored_cap = full_lists(&capped);
    let mut capped_next = capped.clone();
    capped_next.objects.remove("domain:k0");
    capped_next.objects.insert(
        "domain:new".into(),
        make_obj(
            "domain",
            "new",
            true,
            json!({"title":"N","assignee":"a0000","tags":["a0000"]}),
        ),
    );
    let got_cap = apply_delta(&capped_next, &capped, &[], stored_cap).unwrap();
    assert_eq!(got_cap, full_lists(&capped_next));
}
