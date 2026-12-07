use deadpool_postgres::Pool;
use joppa::{mcp_shapes as shapes, store};
use serde_json::{Value, json};

#[path = "protocol_files.rs"]
pub(crate) mod files;
#[path = "protocol_help.rs"]
mod help;
#[path = "protocol_pages.rs"]
mod pages;
#[path = "protocol_reads.rs"]
mod reads;
#[path = "protocol_schemas.rs"]
mod schemas;
#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
#[path = "protocol_tools.rs"]
mod tools;
#[path = "protocol_workspace.rs"]
mod workspace;
pub(crate) use tools::tool;

/// joppa_help section writing gives the writing rules whole.
const WRITING_RULES: &str = include_str!("../docs/writing.md");
/// The instructions of initialize: the read and write rules. The process and writing rules
/// are sections of joppa_help.
const INSTRUCTIONS: &str = include_str!("../docs/agent-instructions.txt");

pub async fn handle_with(
    pool: &Pool,
    actor: &str,
    msg: &Value,
    embedder: Option<&joppa::embeddings::Embedder>,
    session_alias: Option<&str>,
    (contract_rev, mcp_session, session_key): (Option<&str>, Option<&str>, Option<&str>),
) -> (Option<Value>, Option<String>) {
    let Some(id) = msg.get("id") else {
        return (None, None);
    };
    let mut out_session = None;
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let result: anyhow::Result<Value> = match method {
        "initialize" => {
            let requested = msg["params"]["protocolVersion"].as_str().unwrap_or("");
            let version = match requested {
                "2024-11-05" | "2025-03-26" => requested,
                _ => "2025-06-18",
            };
            match joppa::contract_revision::initialize(pool, session_key, &msg["params"]).await {
                Err(e) => Err(e),
                Ok((_, joppa_cap, sid)) => {
                    out_session = Some(sid);
                    Ok(
                        json!({"protocolVersion":version,"capabilities":{"tools":{},"experimental":{"joppa":joppa_cap}},"serverInfo":{"name":"joppa","version":env!("CARGO_PKG_VERSION")},"instructions":INSTRUCTIONS}),
                    )
                }
            }
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools::list()})),
        "tools/call" => {
            let mut msg = msg.clone();
            let mut blank = json!({});
            let a = msg.pointer_mut("/params/arguments").unwrap_or(&mut blank);
            let alias = joppa::actor_alias::take(a, session_alias);
            let rev =
                joppa::contract_revision::take(pool, a, contract_rev, mcp_session, session_key)
                    .await;
            match alias.and_then(|al| rev.map(|r| (al, r))) {
                Err(e) => Err(e),
                Ok((alias, rev)) => {
                    let name = msg["params"]["name"].as_str().unwrap_or("").to_owned();
                    let args = msg["params"]["arguments"].clone();
                    let work =
                        joppa::contract_revision::scope(rev, call(pool, actor, &msg, embedder));
                    joppa::actor_alias::scope(alias, work).await.and_then(|v| {
                        let v = joppa::mcp_lean::lean_for(&name, &args, v, rev);
                        Ok(json!({"content":[{"type":"text","text":joppa::mcp_lean::text(&v)?}]}))
                    })
                }
            }
        }
        _ => {
            return (
                Some(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unknown method"}}),
                ),
                None,
            );
        }
    };
    let reply = match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(e) => {
            json!({"jsonrpc":"2.0","id":id,"result":{"isError":true,"content":[{"type":"text","text":format!("{e:#}")} ]}})
        }
    };
    (Some(reply), out_session)
}
async fn call(
    pool: &Pool,
    actor: &str,
    msg: &Value,
    embedder: Option<&joppa::embeddings::Embedder>,
) -> anyhow::Result<Value> {
    let a = &msg["params"]["arguments"];
    let name = msg["params"]["name"].as_str().unwrap_or("");
    joppa::write_key::check_tool(name, a)?;
    schemas::check_arguments(name, a)?;
    // A call without workspace takes the one that the caller reads.
    let resolved = workspace::with_workspace(pool, actor, name, a).await?;
    let a = resolved.as_ref().unwrap_or(a);
    let field = |k: &str| a[k].as_str().ok_or_else(|| anyhow::anyhow!("missing {k}"));
    // requirement:read-contract: the compact read shape.
    if name == "joppa_objects" {
        return reads::compact(pool, actor, name, a).await;
    }
    let reply = match name {
        "joppa_list" => pages::list(pool, actor, a).await,
        "joppa_search" => {
            match reads::with_addresses(pool, actor, a, &["parent", "similar_to"]).await {
                Ok(a) => pages::search(pool, actor, &a, embedder).await,
                Err(e) => Err(e),
            }
        }
        "joppa_tree" => {
            store::tree_schema(
                pool,
                field("workspace")?,
                actor,
                a.get("revision")
                    .map(|v| {
                        v.as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                            .ok_or_else(|| anyhow::anyhow!("invalid schema revision"))
                    })
                    .transpose()?,
            )
            .await
        }
        "joppa_attach" => files::attach(pool, actor, a).await,
        "joppa_attachments" => files::attachments(pool, actor, a).await,
        "joppa_record_results" => store::record_results(pool, field("workspace")?, actor, a).await,
        "joppa_history" => {
            let args = pages::history_args(a)?;
            store::read_history_lean(pool, field("workspace")?, actor, &args).await
        }
        "joppa_history_mark" => store::mark_history(pool, field("workspace")?, actor, a).await,
        "joppa_command" => {
            joppa::commands::reject_actor_field(a)?;
            // MCP hides the admin and UI operations; HTTP and the replay keep them.
            joppa::commands::mcp_admit([&a["command"]], false)?;
            let mut command = a["command"].clone();
            keep_ui_fields(pool, actor, a, [&mut command]).await?;
            let operation = store::BatchOperation {
                reference: None,
                command,
            };
            let (workspace, request) = (field("workspace")?, field("request_id")?);
            store::execute_mcp(pool, workspace, actor, request, &[operation], false).await
        }
        "joppa_batch" => {
            joppa::commands::reject_actor_field(a)?;
            if let Some(operations) = a["operations"].as_array() {
                for operation in operations {
                    joppa::commands::reject_actor_field(operation)?;
                }
            }
            let mut operations = a["operations"].clone();
            joppa::batch_defaults::apply(&a["defaults"], &mut operations)?;
            let mut commands: Vec<&mut Value> = vec![];
            for operation in operations.as_array_mut().into_iter().flatten() {
                commands.extend(operation.get_mut("command"));
            }
            keep_ui_fields(pool, actor, a, commands).await?;
            let operations: Vec<store::BatchOperation> = serde_json::from_value(operations)?;
            joppa::commands::mcp_admit(operations.iter().map(|o| &o.command), true)?;
            let (workspace, request) = (field("workspace")?, field("request_id")?);
            store::execute_mcp(pool, workspace, actor, request, &operations, true).await
        }
        "joppa_help" => help::help(pool, actor, a).await,
        "joppa_tasks" => anyhow::bail!(
            "joppa_tasks was removed; use joppa_objects with kind task, for example {{\"kind\":\"task\",\"assignee\":\"alex\"}}"
        ),
        "joppa_timeline" => anyhow::bail!(
            "joppa_timeline was removed; use joppa_history, for example {{\"order\":\"newest\",\"after\":0}}"
        ),
        "joppa_tests" => anyhow::bail!(
            "joppa_tests was removed; use joppa_objects with kind test, for example {{\"parent\":\"ac:x\",\"kind\":\"test\"}}"
        ),
        _ => anyhow::bail!("unknown tool"),
    };
    let strip = ["joppa_history", "joppa_search"];
    if strip.contains(&name) {
        let all_workspaces = a["all_workspaces"] == true;
        return reply
            .map(|reply| match name {
                "joppa_history" => shapes::history(reply),
                _ => shapes::search(reply, all_workspaces),
            })
            .map(joppa::read_compact::strip_reply);
    }
    if matches!(name, "joppa_command" | "joppa_batch") {
        let rev = joppa::contract_revision::current();
        return reply.map(|r| shapes::write_for(r, rev));
    }
    if name == "joppa_tree" {
        return reply.map(|mut reply| {
            joppa::read_compact::rename_title_length(&mut reply);
            reply
        });
    }
    reply
}

/// A set_tree_schema over MCP keeps the board fields of each type that it omits (ac:iolhwin0).
/// Only a command with set_tree_schema reads the current schema.
async fn keep_ui_fields<'a>(
    pool: &Pool,
    actor: &str,
    a: &Value,
    commands: impl IntoIterator<Item = &'a mut Value>,
) -> anyhow::Result<()> {
    let mut current: Option<Value> = None;
    for command in commands {
        if command["op"] != "set_tree_schema" {
            continue;
        }
        let types = match &current {
            Some(types) => types,
            None => {
                let workspace = a["workspace"].as_str();
                let workspace = workspace.ok_or_else(|| anyhow::anyhow!("missing workspace"))?;
                let tree = store::tree_schema(pool, workspace, actor, None).await?;
                current.insert(tree["schema"]["types"].clone())
            }
        };
        joppa::schema_nodes::keep_ui_fields(command, types);
    }
    Ok(())
}
