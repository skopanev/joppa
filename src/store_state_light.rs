//! Part of `store_state`: the copy of a workspace for its meta row.
use super::*;

/// A copy of `w` without its large sections: objects, requirements, notes, criterion
/// boundaries, former test titles, document overrides and archived objects.
/// `changed_entries` compares them key by key.
/// The copy keeps every other field: the pattern names each field, so a new field of
/// Workspace fails to compile here until the copy takes it.
pub(super) fn light(w: &Workspace) -> Workspace {
    let Workspace {
        persistent_claims,
        replaying,
        in_place,
        claim_time_ms: _,
        alias: _,
        last_reset: _,
        replay_epochs: _,
        claims_migrated,
        unloaded_objects: _,
        notes_migrated,
        object_aliases,
        objects: _,
        redactions,
        task_process,
        planning_claims,
        task_context,
        tasks_migrated,
        schema_migrated,
        consumers_migrated,
        consumer_drops_noted,
        test_rules_migrated,
        note_parents_migrated,
        body_migrated,
        purpose_migrated,
        test_nodes_migrated,
        generic_nodes,
        decision_required_migrated,
        prefix_from_title,
        documents_migrated,
        document_overrides: _,
        archived_objects: _,
        tree_schema,
        workspace_id,
        title,
        reference_prefix,
        admin,
        members,
        priorities,
        hidden_by,
        deleted_at,
        domains,
        tree_order,
        capabilities,
        consumers,
        projects,
        requirements: _,
        intake,
        questions,
        notes: _,
        ac_tests,
        criterion_boundaries: _,
        former_test_titles: _,
        remote_links,
    } = w;
    Workspace {
        persistent_claims: *persistent_claims,
        replaying: *replaying,
        in_place: *in_place,
        claim_time_ms: None,
        alias: None,
        last_reset: vec![],
        replay_epochs: Default::default(),
        claims_migrated: *claims_migrated,
        unloaded_objects: Default::default(),
        notes_migrated: *notes_migrated,
        object_aliases: object_aliases.clone(),
        objects: Default::default(),
        redactions: redactions.clone(),
        task_process: task_process.clone(),
        planning_claims: planning_claims.clone(),
        task_context: task_context.clone(),
        tasks_migrated: *tasks_migrated,
        schema_migrated: *schema_migrated,
        consumers_migrated: *consumers_migrated,
        consumer_drops_noted: *consumer_drops_noted,
        test_rules_migrated: *test_rules_migrated,
        note_parents_migrated: *note_parents_migrated,
        body_migrated: *body_migrated,
        purpose_migrated: *purpose_migrated,
        test_nodes_migrated: *test_nodes_migrated,
        generic_nodes: *generic_nodes,
        decision_required_migrated: *decision_required_migrated,
        prefix_from_title: *prefix_from_title,
        documents_migrated: *documents_migrated,
        document_overrides: Default::default(),
        archived_objects: Default::default(),
        tree_schema: tree_schema.clone(),
        workspace_id: workspace_id.clone(),
        title: title.clone(),
        reference_prefix: reference_prefix.clone(),
        admin: admin.clone(),
        members: members.clone(),
        priorities: priorities.clone(),
        hidden_by: hidden_by.clone(),
        deleted_at: *deleted_at,
        domains: domains.clone(),
        tree_order: tree_order.clone(),
        capabilities: capabilities.clone(),
        consumers: consumers.clone(),
        projects: projects.clone(),
        requirements: Default::default(),
        intake: intake.clone(),
        questions: questions.clone(),
        notes: Default::default(),
        ac_tests: ac_tests.clone(),
        criterion_boundaries: Default::default(),
        former_test_titles: Default::default(),
        remote_links: remote_links.clone(),
    }
}

/// True when `a` and `b` have the same serialized non-large workspace sections and meta row.
/// Destructuring names each field, so a new field of Workspace fails to compile until checked.
pub(super) fn same_light(a: &Workspace, b: &Workspace) -> bool {
    let Workspace {
        persistent_claims,
        replaying: _,
        in_place: _,
        claim_time_ms: _,
        alias: _,
        last_reset: _,
        replay_epochs: _,
        claims_migrated,
        unloaded_objects: _,
        notes_migrated,
        object_aliases,
        objects: _,
        redactions,
        task_process,
        planning_claims,
        task_context,
        tasks_migrated,
        schema_migrated,
        consumers_migrated,
        consumer_drops_noted,
        test_rules_migrated,
        note_parents_migrated,
        body_migrated,
        purpose_migrated,
        test_nodes_migrated,
        generic_nodes,
        decision_required_migrated,
        prefix_from_title,
        documents_migrated,
        document_overrides: _,
        archived_objects: _,
        tree_schema,
        workspace_id,
        title,
        reference_prefix,
        admin,
        members,
        priorities,
        hidden_by,
        deleted_at,
        domains,
        tree_order,
        capabilities,
        consumers,
        projects,
        requirements: _,
        intake,
        questions,
        notes: _,
        ac_tests,
        criterion_boundaries: _,
        former_test_titles: _,
        remote_links,
    } = a;
    *persistent_claims == b.persistent_claims
        && *claims_migrated == b.claims_migrated
        && *notes_migrated == b.notes_migrated
        && *object_aliases == b.object_aliases
        && *redactions == b.redactions
        && *task_process == b.task_process
        && *planning_claims == b.planning_claims
        && *task_context == b.task_context
        && *tasks_migrated == b.tasks_migrated
        && *schema_migrated == b.schema_migrated
        && *consumers_migrated == b.consumers_migrated
        && *consumer_drops_noted == b.consumer_drops_noted
        && *test_rules_migrated == b.test_rules_migrated
        && *note_parents_migrated == b.note_parents_migrated
        && *body_migrated == b.body_migrated
        && *purpose_migrated == b.purpose_migrated
        && *test_nodes_migrated == b.test_nodes_migrated
        && *generic_nodes == b.generic_nodes
        && *decision_required_migrated == b.decision_required_migrated
        && *prefix_from_title == b.prefix_from_title
        && *documents_migrated == b.documents_migrated
        && tree_schema.last() == b.tree_schema.last()
        && *workspace_id == b.workspace_id
        && *title == b.title
        && *reference_prefix == b.reference_prefix
        && *admin == b.admin
        && *members == b.members
        && *priorities == b.priorities
        && *hidden_by == b.hidden_by
        && *deleted_at == b.deleted_at
        && *domains == b.domains
        && *tree_order == b.tree_order
        && *capabilities == b.capabilities
        && *consumers == b.consumers
        && *projects == b.projects
        && *intake == b.intake
        && *questions == b.questions
        && *ac_tests == b.ac_tests
        && *remote_links == b.remote_links
}
