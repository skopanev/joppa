use super::*;

#[test]
fn a_list_reply_text_above_8_kb_is_refused() {
    // {"items":[""]} has 14 bytes around the text.
    let at = json!({"items": ["x".repeat(REPLY_MAX - 14)]});
    assert_eq!(text(&at).map(|t| t.len()).ok(), Some(REPLY_MAX));
    let above = json!({"items": ["x".repeat(REPLY_MAX - 13)]});
    let error = text(&above).unwrap_err().to_string();
    assert!(error.starts_with("reply exceeds 8 KB: narrow the request"));
    let object = json!({"data": {"body": "x".repeat(REPLY_MAX)}});
    assert!(text(&object).is_err());
}

// ac:flg87alq, ac:read-mcp-echoes
#[test]
fn a_record_and_a_mark_reply_echo_no_commit_actor_or_reason() {
    let record = json!({"record":7,"commit":"a".repeat(40),"tests":1,"replayed":false,
        "actor":"bot","position":12,"unbound":[]});
    let reply = lean("joppa_record_results", &json!({}), record);
    let lean_record = json!({"record":7,"tests":1,"position":12,"unbound":[]});
    assert_eq!(reply, lean_record);
    let retry = json!({"record":7,"commit":"a","tests":1,"replayed":true,"actor":"bot",
        "position":13,"unbound":[]});
    let reply = lean("joppa_record_results", &json!({}), retry);
    let replayed = json!({"record":7,"tests":1,"replayed":true,"position":13,"unbound":[]});
    assert_eq!(reply, replayed);
    let mark = json!({"position":5,"status":"processed","actor":"bot","at":"t",
        "reason":"Read","nodes":["task:t"],"alias":"p5"});
    let reply = lean("joppa_history_mark", &json!({"reason":"Read"}), mark);
    let kept = json!({"position":5,"status":"processed","actor":"bot","at":"t",
        "nodes":["task:t"],"alias":"p5"});
    assert_eq!(reply, kept);
}

#[test]
fn a_files_reply_text_above_8_kb_is_refused() {
    let at = json!({"files": ["x".repeat(REPLY_MAX - 14)]});
    assert_eq!(text(&at).map(|t| t.len()).ok(), Some(REPLY_MAX));
    let above = json!({"files": ["x".repeat(REPLY_MAX - 13)]});
    let error = text(&above).unwrap_err().to_string();
    assert!(error.starts_with("reply exceeds 8 KB: narrow the request"));
}
