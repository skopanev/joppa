use crate::{
    checks,
    commands::{self, Command},
    model::Workspace,
};
use anyhow::{Context, Result, ensure};
use deadpool_postgres::Pool;
use serde::Serialize;
use serde_json::{Value, json};
use tokio_postgres::GenericClient;
#[path = "store_access.rs"]
mod access;
pub use access::{
    AccessDenied, ReadOnly, check_writer, enroll, enroll_granted, enroll_roles, grant_domain,
    grant_email, grant_email_role, granted_workspaces, list_domain_grants, list_email_grants,
    list_owned_access, remove_member, require_human, revoke_domain, revoke_email, set_role,
    update_identity_name,
};
#[path = "store_board.rs"]
mod board;
pub use board::board_read;
#[path = "store_objects.rs"]
mod objects;
pub use objects::{
    CardNeeds, ObjectScope, compact_list, count_objects, inbox_type, item_workspace, link_page,
    link_page_with, read_cards, read_objects, read_objects_with, relation_members,
    relation_members_with, resolve_item_ids, resolve_or_keep, tree_schema,
};
#[path = "store_record_results.rs"]
mod record_results;
#[path = "store_reports.rs"]
mod reports;
#[path = "store_reports_cache.rs"]
mod reports_cache;
#[path = "store_reports_details.rs"]
mod reports_details;
#[path = "store_reports_dims.rs"]
mod reports_dims;
#[path = "store_reports_prune.rs"]
mod reports_prune;
#[path = "store_stream.rs"]
pub(crate) mod stream;
pub use record_results::{BULK_MAX_RESULTS, record_results, record_results_bulk};
pub use reports::test_status;
#[path = "store_head.rs"]
mod head;
#[path = "store_history_items.rs"]
mod history_items;
#[path = "store_record_bind.rs"]
mod record_bind;
#[path = "store_record_guards.rs"]
mod record_guards;
#[path = "store_record_pending.rs"]
mod record_pending;
pub use record_pending::{PourHold, flush_report_step, flush_reports, hold_pending_pour};
#[path = "store_record_report.rs"]
mod record_report;
#[path = "store_remote.rs"]
pub(crate) mod remote;
#[path = "store_remote_status.rs"]
pub(crate) mod remote_status;
pub(crate) use head::head;
pub use head::public_id;
#[path = "store_history.rs"]
mod history;
#[path = "store_public_ids.rs"]
pub(crate) mod public_ids;
#[path = "store_references.rs"]
mod references;
pub use history::{HISTORY_LIMIT, mark_history, read_history, read_history_lean};
pub use references::workspace_references;

pub const DEFAULT_URL: &str = "postgresql://postgres:joppa@127.0.0.1:55433/joppa";
#[path = "store_setup.rs"]
mod setup;
pub use setup::{
    backfill_board, catch_up_parent_hashes, catch_up_statuses, check_journal, migrate,
    migrate_notes, pool, status_projection_loop,
};
#[path = "store_manual_checks.rs"]
mod manual_check_run;
pub use manual_check_run::{expire_manual_checks, manual_check_loop};
#[path = "store_ensure_notes.rs"]
mod migrations;
use migrations::ensure_notes;

/// A change of objects::process or objects::signal must raise this
/// version, so backfill_board reprojects every workspace at serve start. A raise replays every
/// journal: time `joppa migrate` on a copy of production first (server/README.md). A change of
/// the first_view shape needs no raise: a targeted SQL pass, such as migration 061, moves it.
pub(super) const BOARD_PROJECTION_VERSION: &str = "22";
/// The version of joppa.objects.parent_hash_current and contract_hash in board_cache.first_view. A workspace
/// with an older version gets the column from its current rows, without a journal replay.
pub(super) const PARENT_HASH_VERSION: &str = "2";

#[derive(Serialize)]
pub struct Event {
    pub position: u64,
    pub actor: String,
    pub recorded_at: String,
    pub command: Command,
}
#[path = "store_replay.rs"]
mod replay;
use replay::load;
pub(in crate::store) use replay::schema_event;
/// A new workspace starts with every replay rule in force.
pub(super) async fn start_replay_epochs(
    client: &impl GenericClient,
    workspace: &str,
    state: &mut Workspace,
) -> Result<()> {
    for rule in commands::REPLAY_RULES {
        client
            .execute(
                "INSERT INTO joppa.replay_epochs(workspace,rule,first_position) VALUES($1,$2,1)",
                &[&workspace, &rule],
            )
            .await?;
        state.replay_epochs.insert(rule.to_owned(), 1);
    }
    Ok(())
}
async fn resolve_workspace(client: &impl GenericClient, name: &str) -> Result<String> {
    Ok(client
        .query_opt(
            "SELECT workspace FROM joppa.workspace_aliases WHERE name=$1",
            &[&name],
        )
        .await?
        .map(|r| r.get(0))
        .unwrap_or_else(|| name.to_owned()))
}
async fn reserve_name(client: &impl GenericClient, name: &str, workspace: &str) -> Result<()> {
    client.execute("INSERT INTO joppa.workspace_aliases(name,workspace) VALUES($1,$2) ON CONFLICT DO NOTHING", &[&name,&workspace]).await?;
    ensure!(
        resolve_workspace(client, name).await? == workspace,
        "workspace ID is already in use"
    );
    Ok(())
}
#[path = "store_state_cache.rs"]
mod state_cache;
#[path = "store_state.rs"]
mod state_rows;
#[path = "store_write.rs"]
mod write;
#[path = "store_writer.rs"]
mod writer;
pub use write::{
    BatchOperation, check_fields, enroll_service, execute, execute_batch, execute_input,
    execute_mcp, execute_remote_batch, execute_remote_input, save_dependency,
};
#[path = "store_summaries.rs"]
mod requirement_summaries;
use requirement_summaries::summaries;

#[path = "store_read.rs"]
mod read_scope;
pub use read_scope::{Scope, read};

#[path = "store_items.rs"]
mod items;
pub use items::{list, list_page, visible};

#[path = "search.rs"]
pub mod search;
#[path = "search_indexer.rs"]
pub mod search_indexer;
#[path = "search_pending.rs"]
pub mod search_pending;
#[path = "search_query.rs"]
pub mod search_query;
#[path = "search_revisions.rs"]
mod search_revisions;
#[path = "search_text.rs"]
pub mod search_text;
#[path = "workspace_prefix.rs"]
pub mod workspace_prefix;

#[path = "store_read_keys.rs"]
mod read_keys;
pub use read_keys::{read_key, read_key_workspace, revoke_read_key, set_read_key};
#[path = "store_write_keys.rs"]
mod write_keys;
pub use write_keys::{revoke_write_key, set_write_key, write_key, write_key_identity};
#[path = "store_data.rs"]
mod data;
pub use data::read_data;

#[path = "store_blobs.rs"]
mod blobs;
use blobs::remove_folder;
pub use blobs::{attachment, file_workspace, object_files, receipt_hash, sweep_detached};
