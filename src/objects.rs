//! Common document revisions derived from the immutable workspace journal.
use crate::{
    commands::{self, Command},
    model::*,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
#[path = "objects_process.rs"]
mod process_facts;
pub use process_facts::{process, requirement_summary, signal};
#[path = "objects_tree_type.rs"]
mod tree_type;
pub use tree_type::*;
#[path = "objects_link.rs"]
mod link;
pub use link::*;
#[path = "objects_reference_rule.rs"]
mod reference_rule;
pub use reference_rule::*;
#[path = "objects_schema_migration_defaults.rs"]
mod schema_migration_defaults;
pub use schema_migration_defaults::*;
#[path = "objects_stored_reference_targets.rs"]
mod stored_reference_targets;
pub use stored_reference_targets::*;
#[path = "objects_parent_valid.rs"]
mod parent_valid;
pub use parent_valid::*;
#[path = "objects_set_schema.rs"]
mod set_schema;
pub use set_schema::*;
#[path = "objects_criterion_address.rs"]
mod criterion_address;
pub use criterion_address::*;
#[path = "objects_sync_with.rs"]
mod sync_with;
pub(crate) use sync_with::*;
#[path = "objects_sync_scope.rs"]
mod sync_scope;
pub(crate) use sync_scope::{ReviseTrack, Scope, Snapshot};
#[path = "objects_validate_links.rs"]
mod validate_links;
pub(crate) use validate_links::*;
#[path = "objects_typed_command.rs"]
mod typed_command;
pub(crate) use typed_command::*;
#[path = "objects_workflow_command.rs"]
mod workflow_command;
pub(crate) use workflow_command::*;
#[path = "objects_ancestor.rs"]
mod ancestor;
pub use ancestor::*;
#[path = "objects_saved.rs"]
mod saved;
pub(crate) use saved::*;
#[path = "objects_saved_status.rs"]
mod saved_status;
use saved_status::*;
#[path = "objects_criterion_move.rs"]
mod criterion_move;
pub(crate) use criterion_move::*;
#[path = "objects_reset_below.rs"]
mod reset_below;
pub use reset_below::*;
#[path = "objects_typed_save.rs"]
mod typed_save;
pub use typed_save::*;
#[path = "objects_contract_revision.rs"]
mod contract_revision;
pub use contract_revision::*;
#[path = "objects_dependency_cycle.rs"]
mod dependency_cycle;
pub(crate) use dependency_cycle::*;
#[path = "objects_validate_current.rs"]
mod validate_current;
pub use validate_current::*;
#[path = "objects_verification.rs"]
mod verification_items;
pub use verification_items::*;
#[path = "objects_restore.rs"]
mod restore;
pub use restore::*;
#[path = "objects_parent_hash.rs"]
mod parent_hash;
pub use parent_hash::*;
#[path = "objects_saved_data.rs"]
mod saved_data;
pub(crate) use saved_data::*;
#[path = "objects_done_rule.rs"]
mod done_rule;
use done_rule::check_done_rule;
#[path = "objects_archive_gate.rs"]
pub mod archive_gate;
#[path = "objects_fast_save.rs"]
mod fast_save;
pub use fast_save::*;
