//! Part of `commands`: the ledger sync plan before a live write. A non-ledger save in a
//! migrated workspace skips cloning the requirement ledger and checks only the saved key.
use super::*;

pub(super) enum Plan {
    NonLedger(String),
    Revise(String, Box<crate::objects::ReviseTrack>),
    Scoped(Box<crate::objects::Snapshot>),
    Full,
}

pub(super) fn plan(w: &Workspace, command: &Command) -> Plan {
    if let Some(key) = crate::objects::is_non_ledger_save(w, command) {
        return Plan::NonLedger(key);
    }
    if let Some((key, track)) = crate::objects::ReviseTrack::for_ledger_save(w, command) {
        return Plan::Revise(key, Box::new(track));
    }
    let own = match command {
        Command::SaveObject(crate::commands::SaveObjectOp { kind, id, .. }) => {
            crate::objects::address(kind, id)
        }
        Command::ArchiveObject { target, .. } | Command::RestoreObject { target, .. } => {
            target.clone()
        }
        _ => return Plan::Full,
    };
    let own = crate::objects::resolve_address(w, &own).to_owned();
    if matches!(
        command,
        Command::ArchiveObject { .. } | Command::RestoreObject { .. }
    ) && crate::objects::is_non_ledger_key(w, &own)
    {
        return Plan::NonLedger(own);
    }
    Plan::Scoped(Box::new(crate::objects::Snapshot::of(w, Some(&own))))
}

pub(super) fn finish(
    plan: Plan,
    w: &mut Workspace,
    actor: &str,
    command: &Command,
    position: u64,
    recorded_at: &str,
) -> Result<()> {
    match plan {
        Plan::NonLedger(key) => {
            let only = BTreeSet::from([key]);
            crate::objects::reset_changed_at(w, command, position, recorded_at, Some(&only))
        }
        Plan::Revise(own, track) => {
            let scope = track.finish(w, true);
            if !scope.requirements.is_empty() || !scope.old_keys.is_empty() {
                let at = (position, recorded_at);
                crate::objects::sync_scoped(w, (actor, command), at, &scope);
            }
            let touched = scope.touched_keys(w, Some(&own));
            crate::objects::reset_changed_at(w, command, position, recorded_at, Some(&touched))
        }
        Plan::Scoped(snapshot) => {
            let own = snapshot.own().map(str::to_owned);
            match snapshot.scope(w) {
                Some(scope) => {
                    if !scope.requirements.is_empty() || !scope.old_keys.is_empty() {
                        let at = (position, recorded_at);
                        crate::objects::sync_scoped(w, (actor, command), at, &scope);
                    }
                    let touched = scope.touched_keys(w, own.as_deref());
                    crate::objects::reset_changed_at(
                        w,
                        command,
                        position,
                        recorded_at,
                        Some(&touched),
                    )
                }
                None => {
                    crate::objects::sync(w, actor, command, position, recorded_at);
                    crate::objects::reset_changed(w, command, position, recorded_at)
                }
            }
        }
        Plan::Full => {
            crate::objects::sync(w, actor, command, position, recorded_at);
            crate::objects::reset_changed(w, command, position, recorded_at)
        }
    }
}
