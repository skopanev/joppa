//! Lightweight 1-to-2 requirement sync tracker for `Command::Revise` saves in `typed_save`
//! and `commands_ledger`, avoiding full `Snapshot::of` clones of `w.requirements` and `Rest`.
use super::super::*;
use super::Scope;
use crate::model::Requirement;
use std::sync::Arc;

pub(crate) struct ReviseTrack {
    ids: Vec<String>,
    old_keys: BTreeSet<String>,
    old_reqs: Vec<(String, Option<Arc<Requirement>>)>,
}

impl ReviseTrack {
    /// Start tracking a `Command::Revise` (and optional criterion move-out `Command::Revise`).
    pub(crate) fn for_revise(w: &Workspace, cmd: &Command, out: Option<&Command>) -> Option<Self> {
        let Command::Revise(crate::commands::ReviseOp { req, .. }) = cmd else {
            return None;
        };
        let mut ids = vec![req.clone()];
        match out {
            Some(Command::Revise(crate::commands::ReviseOp { req: from, .. })) => {
                if from != req {
                    ids.push(from.clone());
                }
            }
            Some(_) => return None,
            None => {}
        }
        Some(Self::from_ids(w, ids))
    }

    /// Start tracking a migrated `save_object` on `requirement` or `ac` for `commands_ledger`.
    pub(crate) fn for_ledger_save(w: &Workspace, command: &Command) -> Option<(String, Self)> {
        if !w.documents_migrated || !w.schema_migrated || !w.generic_nodes {
            return None;
        }
        let Command::SaveObject(crate::commands::SaveObjectOp {
            kind, id, parent, ..
        }) = command
        else {
            return None;
        };
        let key = address(kind, id);
        if w.object_aliases.contains_key(&key) {
            return None;
        }
        let role = w
            .tree_schema
            .last()?
            .types
            .get(kind)
            .map(|t| t.role.as_str())?;
        let req_id = match role {
            "requirement" => {
                let rk = process_key(w, kind, id, "requirement");
                if requirement_address(&rk) != key {
                    return None;
                }
                rk
            }
            "ac" => {
                let resolved = parent.as_deref().map(|p| resolve_address(w, p));
                let to_req = resolved
                    .and_then(|p| verification_context(w, p))
                    .map(|(r, _)| r.to_owned())?;
                let from_req = criterion_context(w, &key).map(|(r, _, _)| r.to_owned());
                if from_req.is_some() && from_req.as_deref() != Some(to_req.as_str()) {
                    return None;
                }
                if !w.requirements.contains_key(&to_req) {
                    return None;
                }
                to_req
            }
            _ => return None,
        };
        Some((key, Self::from_ids(w, vec![req_id])))
    }

    fn from_ids(w: &Workspace, ids: Vec<String>) -> Self {
        let old_reqs: Vec<(String, Option<Arc<Requirement>>)> = ids
            .iter()
            .map(|id| (id.clone(), w.requirements.get(id).cloned()))
            .collect();
        let old: BTreeMap<String, Arc<Requirement>> = old_reqs
            .iter()
            .filter_map(|(id, q)| Some((id.clone(), q.as_ref()?.clone())))
            .collect();
        let mut old_keys = BTreeSet::new();
        requirement_rows(w, &old, &mut |kind, id, _, _| {
            old_keys.insert(address(kind, id));
        });
        ReviseTrack {
            ids,
            old_keys,
            old_reqs,
        }
    }

    /// Build the scoped requirement set after `apply_inner`. When `only_changed` is true, skip
    /// requirements whose `Arc<Requirement>` pointer did not change.
    pub(crate) fn finish(self, w: &Workspace, only_changed: bool) -> Scope {
        let mut requirements = BTreeMap::new();
        for (id, old) in self.old_reqs {
            let cur = w.requirements.get(&id);
            let same = match (cur, old.as_ref()) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if only_changed && same {
                continue;
            }
            if let Some(q) = cur {
                requirements.insert(id, q.clone());
            }
        }
        let old_keys = if only_changed && requirements.is_empty() {
            BTreeSet::new()
        } else {
            self.old_keys
        };
        let _ = self.ids;
        Scope {
            requirements,
            old_keys,
        }
    }
}
