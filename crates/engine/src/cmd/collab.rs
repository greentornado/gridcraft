//! Collaboration: the read-only mode a host page turns on for a viewer, and the change
//! another machine sends.
//!
//! The mode belongs to the session, not to a workbook: while it is on, every command that would
//! change the workbook is refused ([`Session::execute`]), and the ones that only look, move the
//! view or the selection still run.
//!
//! [`collab.apply`] applies a change another machine made. The change arrives as an op (see
//! [`crate::op`]): the command that ran and the parameters it ran with, made explicit by the
//! machine that sent it. The receiver keeps its own view (its selection, the sheet it shows).
//!
//! The change is not a step of the receiver's own history, and the steps it kept go with it:
//! they are snapshots of a workbook that no longer exists, and restoring one would take the
//! other machine's change back too.
//!
//! While the session sends its changes to another machine, undo and redo are off
//! ([`Session::refused_by_collab_undo`]): the history is this machine's alone, so stepping
//! through it would leave the other machines with a different workbook.

use serde_json::{Value as Json, json};

use super::{CommandSpec, EngineError, Result, always, bad, bool_param, cmd};
use crate::Session;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "collab.setReadOnly",
            "Read Only",
            [],
            None,
            "{on?: bool} (without `on` it turns the mode the other way) → {on}: the workbook is read-only, so every command that would change it is refused",
            always,
            set_read_only
        ),
        cmd!(
            noundo "collab.apply",
            "Apply Change From Another Machine",
            [],
            None,
            "{op: {seq?: u64, id: \"cell.set\", params: {}, sheet?: \"Sheet1\"}, origin?: string} → {applied: true, id, origin}",
            always,
            apply
        ),
    ]
}

/// Turns the read-only mode on or off.
///
/// The flag is a state of the session, so it is only set between commands: a command that runs
/// now (a macro, a script) would leave the workbook half changed if the mode turned on in the
/// middle of it. The command is never refused by the mode it sets.
fn set_read_only(s: &mut Session, p: &Json) -> Result<Json> {
    // A command run by another command (a macro's step, a script's step) is one level deeper.
    if s.depth() > 1 {
        return Err(EngineError::Other(
            "The read-only mode cannot be turned on or off while a command is running.".into(),
        ));
    }
    let on = bool_param(p, "on").unwrap_or(!s.is_read_only());
    s.set_read_only(on);
    Ok(json!({ "on": on }))
}

/// Applies a change another machine made.
///
/// The op names the command and the parameters it ran with. The parameters name the sheet and
/// the range the command worked on (the machine that sent it wrote them out, because its
/// selection is not ours), so the change lands on the same cells here.
///
/// The receiver keeps its own view: its selection and the sheet it shows are put back as they
/// were, and the change is not an undo step of this session — Undo here undoes the receiver's
/// own last change, not somebody else's.
///
/// The steps this session kept are snapshots of a workbook that no longer exists: the change
/// that just landed is not in them. Restoring one would take the other machine's change back
/// with it, so the history goes with the change.
fn apply(s: &mut Session, p: &Json) -> Result<Json> {
    let op = p.get("op").filter(|v| v.is_object()).ok_or_else(|| bad("collab.apply", "missing `op`"))?;
    let id = op.get("id").and_then(Json::as_str).ok_or_else(|| bad("collab.apply", "missing `op.id`"))?;
    if !crate::op::carried(id) {
        return Err(EngineError::Other(format!("`{id}` is not a change another machine can send.")));
    }
    let mut params = op.get("params").cloned().unwrap_or_else(|| Json::Object(Default::default()));
    // The op names the sheet it worked on. The parameters name it too, but a command that
    // takes no sheet parameter gets it here.
    if let Some(sheet) = op.get("sheet").and_then(Json::as_str)
        && !params.get("sheet").is_some_and(|v| !v.is_null())
    {
        params = crate::op::with(&params, &[("sheet", Json::String(sheet.to_string()))]);
    }
    // The view the receiver shows: it keeps it, whatever the change does to the workbook.
    let before = s.doc().ok().map(|d| (d.selection.clone(), d.wb.active().map(|sh| sh.name.clone()).unwrap_or_default()));
    let doc = s.active().map(|d| d.uid);
    let outcome = s.while_applying_remote(|s| s.execute(id, params));
    if let Some((selection, sheet)) = before
        && let Some(d) = s.active_mut()
    {
        d.selection = selection;
        // The sheet it shows is its own: a sheet the change added or took away moves it, and
        // the sheet it showed before is the one it shows again.
        if let Some(i) = d.wb.sheet_index(&sheet) {
            d.wb.set_active_sheet(i);
        }
    }
    // The steps this session kept are of a workbook the change has just left behind: restoring
    // one would take the other machine's change back with it. They go with the change, whether
    // the change landed or not: a change that failed halfway leaves the same steps stale.
    if let Some(uid) = doc
        && let Some(d) = s.docs.iter_mut().find(|d| d.uid == uid)
    {
        d.undo.clear();
        d.redo.clear();
    }
    outcome?;
    Ok(json!({ "applied": true, "id": id, "origin": p.get("origin").and_then(Json::as_str).unwrap_or_default() }))
}
