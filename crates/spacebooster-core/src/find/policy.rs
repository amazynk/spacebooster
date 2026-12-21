//! The one place every group passes through before anyone sees it: the safety rules.
//!
//! - Only SAFE, undoable, non-personal findings are ticked by default.
//! - Synced files and online-only placeholders are never removed as junk (the action becomes
//!   "info only").
//! - Actions that need administrator rights say so when the engine isn't elevated.
//! - Totals are recomputed here, so they always match the items.

use super::{
    cloud,
    engine::Scan,
    fsinfo,
    model::{Action, Group, Msg, RiskLevel, finish_group},
};

/// Apply the rules; `None` when nothing is left to show.
pub fn finalize(mut group: Group, scan: &Scan<'_>) -> Option<Group> {
    for f in &mut group.items {
        // Cloud: anything inside a sync folder that would be removed is offered for
        // information only — removing it locally deletes it everywhere.
        if f.cloud.is_none()
            && let Some(root) = cloud::root_for(&f.path, &scan.cloud)
        {
            let online_only =
                fsinfo::lstat(&f.path).is_some_and(|s| s.is_file && s.is_placeholder(scan.os(), true));
            f.cloud = Some(super::model::CloudState {
                provider: root.provider,
                root: root.path.clone(),
                online_only,
            });
        }
        if let Some(c) = &f.cloud {
            if c.online_only {
                f.size = 0;
            }
            if f.action.removes_path() {
                f.action = Action::None {
                    reason: Msg::new("cloud-synced-not-removed").text("provider", c.provider.name()),
                };
            }
        }
        if f.action.needs_elevation() && !scan.elevated {
            f.note = Some(match &f.action {
                Action::OsCommand { command } => {
                    Msg::new("needs-admin-command").text("command", command.display())
                }
                _ => Msg::new("needs-admin"),
            });
        }
        let tickable = f.risk == RiskLevel::Safe
            && !f.personal
            && f.action.is_undoable()
            && f.action.frees_space()
            && !f.action.needs_elevation()
            && f.duplicate.is_none()
            && f.cloud.is_none()
            && !matches!(f.action, Action::MakeOnlineOnly { .. });
        f.recommended = f.recommended && tickable;
    }
    // Nothing to gain from an item with no bytes (an emptied folder, a placeholder), unless the
    // size is only unknown until an OS command runs. Duplicate sets stay whole.
    group.items.retain(|f| f.size > 0 || f.size_estimated || f.duplicate.is_some());
    if group.items.is_empty() {
        return None;
    }
    finish_group(&mut group);
    Some(group)
}
