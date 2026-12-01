// Part 28 of tests/spec_http.rs, included there, so the test names stay unchanged.

/// Help names "member" as the caller of `command`. The non-member eve gets the reply of the
/// access layer and changes nothing. Then alex, a member who did not create the workspace,
/// runs it.
async fn member_runs(w: &World, help: &Value, command: Value) -> Result<()> {
    let name = command["op"].as_str().unwrap();
    let callers = &help["operations"][name]["callers"];
    ensure!(*callers == json!(["member"]), "{name}: {callers}");
    let before = saved_rows(w).await?;
    let (ok, reply) = send_as(w, &w.eve, &command).await?;
    ensure!(
        !ok && reply["error"] == "Workspace not found",
        "{name}: {reply}"
    );
    ensure!(
        saved_rows(w).await? == before,
        "{name}: a refusal changed state"
    );
    let (ok, reply) = send_as(w, &w.alex, &command).await?;
    ensure!(ok, "{name}: {reply}");
    Ok(())
}

/// The required fields and callers of each operation of the full catalog commands::OPERATIONS,
/// in the shape of the joppa_help section operations. MCP help names only the MCP operations
/// (help_operations_equal_the_command_op_enum), and HTTP takes the whole catalog.
fn full_catalog() -> Value {
    let operations: serde_json::Map<String, Value> = joppa::commands::OPERATIONS
        .iter()
        .map(|o| (o.name.to_owned(), json!({"required":o.required,"callers":o.callers})))
        .collect();
    json!({ "operations": operations })
}

// ac:signal-becomes-spec-ac2
// ac:help-matches-api-ac1
// Any member sets the tree schema, archives, restores and orders the tree. HTTP takes each
// hidden operation from a caller that the full catalog names.
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn restricted_operations_refuse_callers_that_the_catalog_does_not_name() -> Result<()> {
    let w = world().await?;
    let help = full_catalog();
    let revision = async |address: &str| -> Result<Value> {
        Ok(w.get(&format!("address={address}&all_versions=true"))
            .await?["current_revision"]
            .clone())
    };
    // alex is a human member who did not create the workspace. The agent bot is refused.
    let human_only = "a human member of the workspace is required";
    let mut covered = vec![];
    let schema = store::tree_schema(&w.pool, &w.ws, "owner", None).await?;
    let mut types = schema["schema"]["types"].clone();
    types["job"] = json!({"title":"Jobs","role":"task","status":"none","root":true,"parents":["*"]});
    member_runs(&w, &help, json!({"op":"set_tree_schema","revision":schema["schema"]["revision"],"types":types,"reason":"Use configured work"})).await?;
    for id in ["a", "b", "c"] {
        w.command(json!({"op":"save_object","kind":"job","id":id,"revision":0,"parent":null,"data":{"title":"Implement","owner":"alex","body":"Implement and check the contract"},"reason":"Create work"})).await?;
    }
    w.note("secret", 0, "Secret note", "Token s3cr3t", json!([]))
        .await?;
    member_runs(&w, &help, json!({"op":"archive_object","target":"capability:empty","revision":revision("capability:empty").await?,"reason":"Hide the capability"})).await?;
    w.command(json!({"op":"archive_object","target":"note:secret","revision":revision("note:secret").await?,"reason":"Hide the note"})).await?;
    member_runs(&w, &help, json!({"op":"restore_object","target":"note:secret","revision":revision("note:secret").await?,"reason":"Show the note"})).await?;
    covered.push(check_callers(&w, &help, None, json!({"op":"redact_object","target":"note:secret","fragment":"s3cr3t","reason":"Remove the secret"}), &w.alex, human_only).await?);
    covered.push(
        check_callers(
            &w,
            &help,
            None,
            json!({"op":"update_workspace","title":"Spec over HTTP again","reason":"Rename"}),
            &w.alex,
            "a human member updates the workspace",
        )
        .await?,
    );
    member_runs(&w, &help, json!({"op":"reorder_tree","kind":"job","parent":null,"expected":["a","b","c"],"ids":["c","b","a"]})).await?;
    covered.push(
        check_callers(
            &w,
            &help,
            None,
            json!({"op":"member","id":"newcomer","role":"human"}),
            &w.alex,
            human_only,
        )
        .await?,
    );
    covered.push(
        check_callers(
            &w,
            &help,
            None,
            json!({"op":"set_role","id":"newcomer","role":"viewer"}),
            &w.alex,
            human_only,
        )
        .await?,
    );
    covered.push(
        check_callers(
            &w,
            &help,
            None,
            json!({"op":"remove_member","id":"newcomer","reason":"Remove access"}),
            &w.alex,
            human_only,
        )
        .await?,
    );
    // The deletion comes last: after it, the workspace accepts no command.
    covered.push(
        check_callers(
            &w,
            &help,
            None,
            json!({"op":"delete_workspace","reason":"Close the workspace"}),
            &w.alex,
            human_only,
        )
        .await?,
    );
    let mut restricted: Vec<String> = help["operations"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, entry)| {
            !entry["callers"]
                .as_array()
                .unwrap()
                .contains(&json!("member"))
        })
        .map(|(name, _)| name.clone())
        .collect();
    restricted.sort();
    covered.sort();
    ensure!(
        covered == restricted,
        "covered {covered:?} / restricted {restricted:?}"
    );
    Ok(())
}

// mod operation_samples is declared in tests/spec_http.rs, so its #[path] resolves from tests/.

// ac:help-matches-api-ac1
// The full catalog covers the MCP help entries, which equal it, and the hidden operations.
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn help_required_fields_pass_the_live_field_checks() -> Result<()> {
    let w = world().await?;
    let help = full_catalog();
    let required = |name: &str| -> Vec<String> {
        help["operations"][name]["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f.as_str().map(String::from))
            .collect()
    };
    // Every help entry: the complete call passes field validation; each removal fails it.
    for name in help["operations"].as_object().unwrap().keys() {
        let fields = required(name);
        let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
        let command = operation_samples::call(name, &fields);
        let (_, reply) = send_as(&w, &w.owner, &command).await?;
        ensure!(
            !reply["error"]
                .as_str()
                .is_some_and(|e| e.contains("missing field")),
            "{name} from help fields: {reply}"
        );
        for field in &fields {
            let mut missing = command.clone();
            missing.as_object_mut().unwrap().remove(*field);
            let (ok, reply) = send_as(&w, &w.owner, &missing).await?;
            ensure!(
                !ok && reply["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("missing field")),
                "{name} without {field}: {reply}"
            );
        }
    }
    Ok(())
}
