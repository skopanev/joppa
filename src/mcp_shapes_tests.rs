use super::*;

#[test]
fn a_schema_write_gives_its_revision_and_no_type_map() {
    let raw = json!({"position":9,"replayed":false,"summary":{"a":1},"system_ids":{},
        "command":{"op":"set_tree_schema","revision":19,"types":{"ac":{}},"reason":"R"}});
    assert_eq!(
        write_for(raw.clone(), 2),
        json!({"position":9,"schema_revision":20})
    );
    assert_eq!(
        write_for(raw, 1),
        json!({"position":9,"replayed":false,"schema_revision":20,
            "command":{"op":"set_tree_schema","revision":19}})
    );
    let batch = write_for(
        json!({"results":[{"position":1,"system_ids":{"x":1},
            "command":{"op":"archive_object","target":"ac:a","revision":2,"reason":"Done"},
            "object":null}],"summary":{}}),
        2,
    );
    assert_eq!(
        batch,
        json!({"results":[{"address":"ac:a","position":1,"revision":3}]})
    );
}

// ac:flg87alq
#[test]
fn a_note_and_a_remote_links_receipt_echo_no_text_and_no_links() {
    let note = json!({"op":"note","target":"ac:a","id":"c1","text":"Long finding","reply_to":null});
    let reply = write_for(json!({"position":3,"command":note,"object":null}), 2);
    assert_eq!(reply, json!({"address":"ac:a","position":3}));
    assert_eq!(
        write_for(json!({"position":3,"command":note,"object":null}), 1),
        json!({"position":3,"command":{"op":"note","target":"ac:a","id":"c1"},"object":null})
    );
    let links = json!({"op":"set_remote_links","target":"ac:a","revision":0,
        "links":[{"to":"ac:x"}],"reason":"Link"});
    let reply = write_for(
        json!({"results":[{"position":4,"command":links,"object":null}]}),
        2,
    );
    assert_eq!(reply, json!({"results":[{"address":"ac:a","position":4}]}));
}

#[test]
fn a_link_item_names_only_what_the_request_did_not_filter() {
    let reply = links(
        json!({"direction":"incoming","relation":null,"kind":null,"items":[
            {"address":"note:a","direction":"incoming","relation":"related","kind":"note","present":true}]}),
        &json!({"direction":"incoming"}),
    );
    assert_eq!(
        reply,
        json!({"items":[{"address":"note:a","relation":"related","kind":"note"}]})
    );
    let filtered = links(
        json!({"items":[{"address":"note:a","title":"A","direction":"incoming","relation":"related","kind":"note","present":false}]}),
        &json!({"relation":"related","kind":"note"}),
    );
    assert_eq!(
        filtered,
        json!({"items":[{"address":"note:a","title":"A","direction":"incoming","present":false}]})
    );
}

// ac:hed5l9dd
#[test]
fn a_link_item_with_fields_gives_its_address_and_the_named_keys() {
    let item = json!({"address":"ac:b","title":"B","kind":"ac","relation":"related","direction":"outgoing","present":true});
    let reply = links(json!({"items":[item]}), &json!({"fields":["title"]}));
    assert_eq!(reply, json!({"items":[{"address":"ac:b","title":"B"}]}));
    assert!(link_fields(&["title".into(), "when".into()]).is_ok());
    let refusal = link_fields(&["nope".into()]).unwrap_err().to_string();
    assert!(refusal.starts_with("unknown field nope; relations_of takes title"));
}

// ac:jkvdy2jl
#[test]
fn a_history_entry_gives_no_kind_no_repeated_change_and_whole_seconds() {
    let entries = json!([
        {"position":1,"at":"2026-11-12 10:11:12.123456+00","op":"save_object","change":"save","kind":"requirement","status":"open","signal":{}},
        {"position":2,"at":"2026-11-12 10:11:13+00","op":"archive_object","change":"archive_object","status":"processed",
            "processed":{"at":"2026-11-12 10:12:00.5+00"}}]);
    let reply = history(json!({"items":entries,"open":false,"order":"oldest"}));
    assert_eq!(
        reply,
        json!({"items":[
            {"position":1,"at":"2026-11-12 10:11:12+00","op":"save_object","change":"save","status":"open"},
            {"position":2,"at":"2026-11-12 10:11:13+00","op":"archive_object","status":"processed",
                "processed":{"at":"2026-11-12 10:12:00+00"}}]})
    );
    let open = history(json!({"items":[{"position":3,"status":"open","op":"note"}],"open":true}));
    assert_eq!(open, json!({"items":[{"position":3,"op":"note"}]}));
}
