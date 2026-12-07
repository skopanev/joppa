//! requirement:mcp-tools over a real server: tools/list keeps every parameter and type in at
//! most 7600 bytes total with joppa_objects under 1500 chars, while initialize and joppa_help
//! carry the writing, paging, file-size and parameter explanations.
#[path = "common/record_world.rs"]
mod record_world;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

/// The raw body of one JSON-RPC call on POST /mcp with the token of bot.
async fn raw(w: &record_world::World, method: &str) -> Result<String> {
    let reply = w
        .http
        .post(format!("{}/mcp", w.root))
        .bearer_auth(&w.bot)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":{}}))
        .send()
        .await?
        .error_for_status()?;
    Ok(reply.text().await?)
}

/// The tools of a raw tools/list reply.
fn tools(body: &str) -> Result<Vec<Value>> {
    let reply: Value = serde_json::from_str(body)?;
    reply["result"]["tools"]
        .as_array()
        .cloned()
        .with_context(|| format!("no tools: {reply}"))
}

fn tool<'a>(tools: &'a [Value], name: &str) -> Result<&'a Value> {
    tools
        .iter()
        .find(|t| t["name"] == name)
        .with_context(|| format!("{name} is not listed"))
}

/// The paths of each object key named `key` in `value`.
fn keys_named(value: &Value, key: &str, path: &str, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let here = format!("{path}.{k}");
                if k == key {
                    found.push(here.clone());
                }
                keys_named(v, key, &here, found);
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                keys_named(v, key, &format!("{path}[{i}]"), found);
            }
        }
        _ => {}
    }
}

// ac:sz1ankav
// test:d8drobju
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn tools_list_gives_the_writing_rules_once_and_short_text_field_descriptions() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let body = raw(&w, "tools/list").await?;
    let rules = "in at least 80% of sentences";
    ensure!(
        !body.contains(rules),
        "writing rules repeated in tools/list: {body}"
    );
    let tools = tools(&body)?;
    let command = tool(&tools, "joppa_command")?;
    let description = command["description"].as_str().unwrap_or_default();
    ensure!(
        description.contains("writing"),
        "joppa_command does not point to section writing: {description}"
    );
    let help = w
        .mcp(&w.bot, "joppa_help", json!({"section":"writing"}))
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        help["writing"]
            .as_str()
            .is_some_and(|w| w.contains("At least 80% of the sentences")),
        "joppa_help section writing lacks 80% ASD-STE100 rule"
    );
    Ok(())
}

// ac:bu6ms6hi
// test:e3f2yznd
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn the_page_and_file_size_hints_are_in_initialize_and_not_in_each_tool() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let body = raw(&w, "tools/list").await?;
    let hint = "Over 1 kb: prefer attach as a file";
    ensure!(!body.contains(hint), "{hint:?} leaked into tools/list");
    let tools = tools(&body)?;
    for tool in &tools {
        let text = tool["description"].as_str().unwrap_or_default();
        ensure!(
            !text.contains("next_cursor"),
            "the description of {} holds next_cursor: {text}",
            tool["name"]
        );
    }
    for name in ["joppa_objects", "joppa_search"] {
        let cursor = &tool(&tools, name)?["inputSchema"]["properties"]["cursor"];
        ensure!(cursor["type"] == "string", "{name}.cursor: {cursor}");
    }
    let init: Value = serde_json::from_str(&raw(&w, "initialize").await?)?;
    let instructions = init["result"]["instructions"].as_str().unwrap_or_default();
    ensure!(
        instructions.contains("next_cursor") && instructions.contains(hint),
        "initialize instructions lack next_cursor or file-size hint"
    );
    Ok(())
}

// ac:unjllzrh
// test:tov0ash9
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn tools_list_is_at_most_13500_bytes() -> Result<()> {
    const LIMIT: usize = 7600;
    const OBJECTS_LIMIT: usize = 1500;
    let w = record_world::world(&[]).await?;
    let body = raw(&w, "tools/list").await?;
    let bytes = body.len();
    ensure!(
        bytes <= LIMIT,
        "tools/list has {bytes} bytes, above the {LIMIT}-byte budget"
    );
    let listed = tools(&body)?;
    let obj = tool(&listed, "joppa_objects")?;
    let obj_chars = obj.to_string().chars().count();
    ensure!(
        obj_chars < OBJECTS_LIMIT,
        "joppa_objects has {obj_chars} chars, not under {OBJECTS_LIMIT}"
    );
    let obj_props = &obj["inputSchema"]["properties"];
    ensure!(obj_props["note_status"]["enum"] == json!(["unprocessed", "processed"]));
    ensure!(obj_props["direction"]["enum"] == json!(["outgoing", "incoming"]));
    for tool in listed {
        let (name, schema) = (&tool["name"], &tool["inputSchema"]);
        ensure!(
            schema["type"] == "object" && schema["additionalProperties"] == false,
            "{name}: {schema}"
        );
        for (key, property) in schema["properties"].as_object().into_iter().flatten() {
            ensure!(
                property.get("type").is_some(),
                "{name}.{key} missing type: {property}"
            );
        }
    }
    Ok(())
}

// ac:x54bppyd
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn each_property_has_a_short_description_and_alias_has_one_text() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let body = raw(&w, "tools/list").await?;
    let alias = "Optional. Your agent name under this account";
    ensure!(!body.contains(alias), "{alias:?} leaked into tools/list");
    let tools = tools(&body)?;
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or_default();
        let properties = tool["inputSchema"]["properties"].as_object();
        for (key, property) in properties.into_iter().flatten() {
            if let Some(text) = property.get("description").and_then(Value::as_str) {
                let len = text.chars().count();
                ensure!(
                    !text.trim().is_empty() && len <= 80,
                    "{name}.{key} bad description ({len} chars): {text}"
                );
            }
        }
        let description = tool["description"].as_str().unwrap_or_default();
        ensure!(
            !description.contains("The reply gives field_hint"),
            "{name}: {description}"
        );
    }
    let objects = tool(&tools, "joppa_objects")?;
    let fields = objects["inputSchema"]["properties"]["fields"]["description"]
        .as_str()
        .unwrap_or_default();
    ensure!(
        fields.contains("title") && fields.contains("revision"),
        "joppa_objects.fields: {fields}"
    );
    let section = &tool(&tools, "joppa_help")?["inputSchema"]["properties"]["section"];
    let names = section["enum"].as_array().cloned().unwrap_or_default();
    ensure!(
        !names.is_empty() && !names.contains(&json!("tree")),
        "joppa_help.section: {section}"
    );
    Ok(())
}

// ac:61lt9q80
// test:fyvtn6ty
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn joppa_batch_stays_listed_with_a_short_command_schema_and_saves_two_objects() -> Result<()>
{
    let w = record_world::world(&[]).await?;
    let body = raw(&w, "tools/list").await?;
    let tools = tools(&body)?;
    let batch = tool(&tools, "joppa_batch")?;
    let command =
        &batch["inputSchema"]["properties"]["operations"]["items"]["properties"]["command"];
    ensure!(
        *command == json!({"type":"object"}),
        "the batch command schema: {command}"
    );
    let mut refs = vec![];
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or_default();
        keys_named(&tool["inputSchema"], "$ref", name, &mut refs);
    }
    ensure!(refs.is_empty(), "inputSchema keys named $ref: {refs:?}");
    let save = |id: &str| {
        json!({"command":{"op":"save_object","kind":"requirement","id":id,"revision":0,"parent":null,
            "data":{"title":format!("Batch {id}"),"owner":"owner","body":"A batch rule"},"reason":"Batch test"}})
    };
    let args = json!({"request_id":uuid::Uuid::new_v4().to_string(),
        "operations":[save("batch-one"),save("batch-two")]});
    let reply = w.mcp(&w.bot, "joppa_batch", args).await?;
    reply.map_err(|e| anyhow::anyhow!("joppa_batch: {e}"))?;
    for id in ["batch-one", "batch-two"] {
        let object = w.object(&format!("requirement:{id}")).await?;
        ensure!(
            object["data"]["title"] == format!("Batch {id}"),
            "requirement:{id}: {object}"
        );
    }
    Ok(())
}
