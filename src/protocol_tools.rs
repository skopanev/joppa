//! Compact MCP tool schemas for `tools/list`. Every agent turn re-sends loaded tool schemas,
//! so descriptions stay minimal while `initialize` and `joppa_help` carry detailed rules.
use super::schemas::{self, arr_type, bool_type, int_type, obj_type, str_type};
use serde_json::{Value, json};

/// Every tool of `tools/list`.
pub(super) fn list() -> Vec<Value> {
    let mut tools = vec![
        tool(
            "joppa_list",
            "List workspaces.",
            json!({"cursor":str_type()}),
            json!([]),
        ),
        tool(
            "joppa_search",
            "Search objects (help: search).",
            schemas::search(),
            json!([]),
        ),
        tool(
            "joppa_tree",
            "Read workspace schema.",
            json!({"workspace":str_type(),"revision":int_type()}),
            json!([]),
        ),
        tool(
            "joppa_objects",
            "Read objects.",
            schemas::objects(),
            json!([]),
        ),
        tool(
            "joppa_record_results",
            "Record test results.",
            json!({
                "workspace":str_type(),
                "commit":str_type(),
                "request_id":str_type(),
                "expected_revisions":obj_type(),
                "dry_run":bool_type(),
                "results":{
                    "type":"array",
                    "minItems":1,
                    "items":{
                        "type":"object",
                        "properties":{"test":str_type(),"status":str_type(),"expected_revision":int_type()},
                        "required":["test","status"]
                    }
                }
            }),
            json!(["results"]),
        ),
        tool(
            "joppa_history",
            "Read History entries.",
            json!({
                "workspace":str_type(),
                "limit":{"type":"integer","minimum":1,"maximum":100},
                "cursor":str_type(),
                "order":{"type":"string","enum":["oldest","newest"]},
                "after":int_type(),
                "open":bool_type(),
                "by_alias":str_type(),
                "op":str_type(),
                "kind":str_type(),
                "target":str_type(),
                "under":str_type()
            }),
            json!([]),
        ),
        tool(
            "joppa_history_mark",
            "Mark History entries processed.",
            json!({
                "workspace":str_type(),
                "position":int_type(),
                "positions":arr_type(),
                "reason":str_type(),
                "nodes":{"type":"array","maxItems":15,"items":str_type()}
            }),
            json!(["reason"]),
        ),
        tool(
            "joppa_command",
            "Run one write op.",
            json!({"workspace":str_type(),"request_id":str_type(),"command":command_schema()}),
            json!(["request_id", "command"]),
        ),
        tool(
            "joppa_batch",
            "Run 1-100 ops ($ref: label/id|address).",
            json!({
                "workspace":str_type(),
                "request_id":str_type(),
                "defaults":{"type":"object","description":"save_object defaults without op"},
                "operations":{
                    "type":"array",
                    "minItems":1,
                    "maxItems":100,
                    "items":{
                        "type":"object",
                        "properties":{"ref":str_type(),"command":obj_type()},
                        "required":["command"],
                        "additionalProperties":false
                    }
                }
            }),
            json!(["request_id", "operations"]),
        ),
        tool(
            "joppa_help",
            "Read help or examples.",
            json!({
                "workspace":str_type(),
                "section":{"type":"string","enum":["operations","writing","objects","search","process","examples"]},
                "op":str_type(),
                "kind":str_type()
            }),
            json!([]),
        ),
    ];
    tools.extend(super::files::tools());
    tools
}

/// Build one tool entry with optional `alias` and `contract_revision`.
pub(crate) fn tool(name: &str, description: &str, mut properties: Value, required: Value) -> Value {
    properties["alias"] = str_type();
    properties["contract_revision"] = int_type();
    let mut schema = json!({"type":"object","properties":properties,"additionalProperties":false});
    // An empty required list is the default of JSON Schema, so the budget does not carry it.
    if required.as_array().is_none_or(|r| !r.is_empty()) {
        schema["required"] = required;
    }
    json!({"name":name,"description":description,"inputSchema":schema})
}

fn command_schema() -> Value {
    let ops: Vec<&str> = joppa::commands::mcp_operations().map(|o| o.name).collect();
    json!({
        "type":"object",
        "properties":{
            "op":{"type":"string","enum":ops},
            "revision":{"description":"0 creates"},
            "relations":{"type":"object","description":"{key:{edges:[{to}]}}"},
            "clean":bool_type(),
            "data":{"type":"object","description":"title, body, owner (human ID), fields"}
        }
    })
}
