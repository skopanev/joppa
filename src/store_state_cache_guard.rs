//! Rollback restore guard and compact-object unloading for `store_state_cache`.
use super::*;

/// Put the pre-write state back into the cache if the write rolls back before commit.
pub(in crate::store) struct Restore {
    workspace: String,
    key: Option<Key>,
    state: Option<Box<Workspace>>,
}

pub(in crate::store) fn restore(workspace: &str, key: Option<Key>, state: Workspace) -> Restore {
    Restore {
        workspace: workspace.to_owned(),
        key,
        state: Some(Box::new(state)),
    }
}

impl Restore {
    /// Drop the pre-write state after a commit without putting it back into the cache.
    pub(in crate::store) fn discard(mut self) {
        self.key = None;
        self.state = None;
    }

    /// Take ownership of the held state without putting it back into the cache.
    pub(in crate::store) fn into_inner(mut self) -> Workspace {
        self.key = None;
        *self.state.take().expect("restore guard holds state")
    }
}

impl std::ops::Deref for Restore {
    type Target = Workspace;
    fn deref(&self) -> &Workspace {
        self.state.as_deref().expect("restore guard holds state")
    }
}

impl std::ops::DerefMut for Restore {
    fn deref_mut(&mut self) -> &mut Workspace {
        self.state
            .as_deref_mut()
            .expect("restore guard holds state")
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        let (Some(key), Some(mut state)) = (self.key.take(), self.state.take()) else {
            return;
        };
        compact_objects(&mut state);
        let workspace = std::mem::take(&mut self.workspace);
        super::put_restored(workspace, key, *state);
    }
}

/// Strip `body` and `description` from non-source objects so the cached state matches row loads.
pub(super) fn compact_objects(state: &mut Workspace) {
    let types = crate::objects::schema(state).types;
    for (address, object) in &mut state.objects {
        // A source keeps its body: the contract hash of a node reads it (parent_hash.rs).
        let compact = types.get(&object.kind).is_some_and(|t| !t.source);
        let has_body = compact
            && (object.current().data.get("body").is_some()
                || object.current().data.get("description").is_some());
        let need_unload = compact && (!state.unloaded_objects.contains(address) || has_body);
        if object.revisions.len() <= 1 && !need_unload {
            continue;
        }
        let object = std::sync::Arc::make_mut(object);
        object
            .revisions
            .drain(..object.revisions.len().saturating_sub(1));
        if need_unload {
            state.unloaded_objects.insert(address.clone());
            if let Some(data) = object.revisions[0].data.as_object_mut() {
                data.remove("body");
                data.remove("description");
            }
        }
    }
}
