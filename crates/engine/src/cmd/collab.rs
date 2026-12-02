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
//! [`collab.receive`] applies the same change the way a session that is waiting for an answer
//! does: the changes this session has not had confirmed yet are moved onto the workbook the
//! change left behind (see [`crate::op_rebase`]). [`collab.ack`] is the server's answer that one
//! of those changes is confirmed. The answer can carry the number the server gave the change:
//! the mark of the server moves on with it, so the change that comes next is not read as one
//! this session missed.
//!
//! The change is not a step of the receiver's own history, and the steps it kept go with it:
//! they are snapshots of a workbook that no longer exists, and restoring one would take the
//! other machine's change back too.
//!
//! While the session sends its changes to another machine, undo and redo are off
//! ([`Session::refused_by_collab_undo`]): the history is this machine's alone, so stepping
//! through it would leave the other machines with a different workbook.
//!
//! A session that is behind the other machines says so: [`collab.status`] tells whether the
//! whole file is needed again, and [`collab.resynced`] is what the host sends once it has loaded
//! the latest file. A change from another machine is left alone until then: it would land on a
//! workbook that is not the one the other machines have, and the local changes would go with it.

use serde_json::{Value as Json, json};

use super::{CommandSpec, EngineError, Result, always, bad, bool_param, cmd};
use crate::op::OpRecord;
use crate::Session;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "collab.setReadOnly",
            "Read Only",
            [],
            None,
            "{on?: bool} (without `on` it turns the mode the other way) → {on}: the workbook is read-only, so every command that would change it is refused (the mode is a convenience of the interface, not a lock: the server refuses the changes of a viewer)",
            always,
            set_read_only
        ),
        cmd!(
            noundo "collab.apply",
            "Apply Change From Another Machine",
            [],
            None,
            "{op: {seq?: u64, id: \"cell.set\", params: {}, sheet?: \"Sheet1\"}, origin?: string, serverSeq?: u64} → {applied: true, id, origin} (or {duplicate: true} when the server sent it again)",
            always,
            apply
        ),
        cmd!(
            noundo "collab.receive",
            "Receive Change From Another Machine",
            [],
            None,
            "{op: {seq?: u64, id: \"cell.set\", params: {}, sheet?: \"Sheet1\"}, origin?: string, serverSeq?: u64} → {applied: true, id, rebased: number, dropped: number} (or {duplicate: true} when the server sent it again)",
            always,
            receive
        ),
        cmd!(
            noundo "collab.ack",
            "Confirm Own Change",
            [],
            None,
            "{seq: u64, serverSeq?: u64} → {confirmed: true, seq, serverSeq?: u64}",
            always,
            ack
        ),
        cmd!(
            noundo "collab.resynced",
            "Whole File Received",
            [],
            None,
            "{serverSeq?: u64} → {resynced: true, serverSeq?: u64}",
            always,
            resynced
        ),
        cmd!(
            noundo "collab.setBase",
            "Set Server Base",
            [],
            None,
            "{serverSeq: u64} → {base: u64}",
            always,
            set_base
        ),
        cmd!(
            query "collab.status",
            "Collaboration Status",
            [],
            None,
            "{} → {needsResync: bool, reason?: string, pending: number, lastServerSeq?: u64}",
            always,
            status
        ),
    ]
}

/// Turns the read-only mode on or off.
///
/// The flag is a state of the session, so it is only set between commands: a command that runs
/// now (a macro, a script) would leave the workbook half changed if the mode turned on in the
/// middle of it. The command is never refused by the mode it sets.
///
/// The mode is a convenience of the interface, not a boundary of rights: it stops the commands
/// that would change the workbook, so that a viewer changes nothing by accident. It is not a
/// lock, and it is not kept from the person who looks at the sheet: the command that turns it
/// off runs even while it is on. A host that shares a workbook with people who may not change
/// it refuses their changes itself: the ops they send and the files they put up are the
/// server's to refuse, and the engine's mode says nothing about that.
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
    // The session is behind the other machines: the whole file is needed again. A change that
    // landed now would land on a workbook that is not the one the other machines have.
    if s.needs_resync() {
        return Err(crate::op_rebase::resync_needed());
    }
    let op = p.get("op").filter(|v| v.is_object()).ok_or_else(|| bad("collab.apply", "missing `op`"))?;
    let id = op.get("id").and_then(Json::as_str).ok_or_else(|| bad("collab.apply", "missing `op.id`"))?;
    let record = op_record(op, "collab.apply")?;
    let seq = server_seq(p);
    // The server numbers the changes it sends: one this session already has is left alone.
    if !s.collab_accepts("collab.apply", seq)? {
        return Ok(json!({ "duplicate": true, "id": id }));
    }
    let doc = s.active().map(|d| d.uid);
    let outcome = apply_change(s, &record);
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
    s.collab_note_server_seq(seq);
    Ok(json!({ "applied": true, "id": id, "origin": p.get("origin").and_then(Json::as_str).unwrap_or_default() }))
}

/// Takes a change another machine made, and moves the changes this session is waiting for onto
/// it.
///
/// The change lands on the workbook the other machines confirmed, and the changes that were
/// waiting are put on top of it again, moved onto the grid the change left behind. A waiting
/// change that cannot be applied any more is dropped with a reason, and the host is told.
fn receive(s: &mut Session, p: &Json) -> Result<Json> {
    let op = p.get("op").filter(|v| v.is_object()).ok_or_else(|| bad("collab.receive", "missing `op`"))?;
    let id = op.get("id").and_then(Json::as_str).ok_or_else(|| bad("collab.receive", "missing `op.id`"))?;
    let record = op_record(op, "collab.receive")?;
    let seq = server_seq(p);
    // The server numbers the changes it sends: one this session already has is left alone, so
    // a row that comes in twice comes in once.
    if !s.collab_accepts("collab.receive", seq)? {
        return Ok(json!({ "duplicate": true, "id": id }));
    }
    let outcome = s.collab_receive(record)?;
    s.collab_note_server_seq(seq);
    Ok(json!({
        "applied": true,
        "id": id,
        "rebased": outcome.kept,
        "dropped": outcome.dropped,
        "origin": p.get("origin").and_then(Json::as_str).unwrap_or_default(),
    }))
}

/// The number the server gave the change, when the host sends one.
///
/// The host numbers the changes it sends: a change whose number is one this session already has
/// is one the server sent twice, and a change whose number skips one is a change this session
/// missed.
fn server_seq(p: &Json) -> Option<u64> {
    p.get("serverSeq").and_then(Json::as_u64)
}

/// The server confirmed one of the changes this session made.
///
/// The change leaves the waiting list, and the confirmed workbook moves on. The change has to be
/// the next one waiting: the server confirms the changes in the order it gave them.
///
/// The answer can carry the number the server gave the change (`serverSeq`): the change is on
/// the server now, so the mark of the server moves on with it. A number that skips one is a
/// change this session missed — the whole file is needed again. A number this session already
/// has is one the server sent again: it is left alone, and the answer still confirms the
/// change. Without a number the answer says nothing about the server's order, and the mark
/// stays as it was.
fn ack(s: &mut Session, p: &Json) -> Result<Json> {
    let seq = p.get("seq").and_then(Json::as_u64).ok_or_else(|| bad("collab.ack", "missing `seq`"))?;
    let server = server_seq(p);
    // The number the server gave: the change is on the server now. A number that skips one is a
    // change this session missed, and the whole file is needed again — the change stays waiting.
    if let Some(server_seq) = server {
        s.collab_accepts("collab.ack", Some(server_seq))?;
    }
    s.collab_ack(seq)?;
    // The mark of the server moves on with the answer, but never back: a number this session
    // already has is one the server sent again.
    if let Some(server_seq) = server
        && s.last_server_seq().is_none_or(|last| server_seq > last)
    {
        s.collab_note_server_seq(Some(server_seq));
    }
    Ok(json!({ "confirmed": true, "seq": seq, "serverSeq": server }))
}

/// The host has sent the whole file again: the session can follow the other machines again.
///
/// The host sends this after it has loaded the latest file, so the workbook on the screen is the
/// workbook the other machines have. The changes that were waiting are gone: the file has them.
fn resynced(s: &mut Session, p: &Json) -> Result<Json> {
    let seq = p.get("serverSeq").and_then(Json::as_u64);
    s.collab_resynced(seq)?;
    Ok(json!({ "resynced": true, "serverSeq": seq }))
}

/// The number the server gave the last change it sent, right after this session joined.
fn set_base(s: &mut Session, p: &Json) -> Result<Json> {
    let seq = p.get("serverSeq").and_then(Json::as_u64).ok_or_else(|| bad("collab.setBase", "missing `serverSeq`"))?;
    s.collab_set_base(seq)?;
    Ok(json!({ "base": seq }))
}

/// What the collaboration is waiting for.
fn status(s: &mut Session, _p: &Json) -> Result<Json> {
    let status = s.collab_status();
    Ok(json!({
        "needsResync": status.needs_resync,
        "reason": status.reason,
        "pending": status.pending,
        "lastServerSeq": status.last_server_seq,
    }))
}

/// The op a host page sent, read out of the parameters of a command.
///
/// A change that names no sheet lands on the sheet the receiver shows. A change that names an
/// empty sheet does not say where it belongs: it is refused.
fn op_record(op: &Json, cmd: &str) -> Result<OpRecord> {
    let sheet = op.get("sheet").and_then(Json::as_str).unwrap_or_default();
    if op.get("sheet").is_some_and(|v| v.is_string()) && sheet.is_empty() {
        return Err(bad(cmd, "the change does not name a sheet"));
    }
    Ok(OpRecord {
        seq: op.get("seq").and_then(Json::as_u64).unwrap_or_default(),
        id: op.get("id").and_then(Json::as_str).unwrap_or_default().to_string(),
        params: op.get("params").cloned().unwrap_or_else(|| Json::Object(Default::default())),
        sheet: sheet.to_string(),
        doc: op.get("doc").and_then(Json::as_u64),
    })
}

/// Applies a change another machine made to the workbook on the screen.
///
/// The change is not sent on, and it is not an undo step of this session: it is somebody else's
/// change, not this machine's. The receiver keeps its own view: its selection and the sheet it
/// shows are put back as they were.
pub(crate) fn apply_change(s: &mut Session, op: &OpRecord) -> Result<()> {
    let id = op.id.as_str();
    if !crate::op::carried(id) {
        return Err(EngineError::Other(format!("`{id}` is not a change another machine can send.")));
    }
    let mut params = op.params.clone();
    // The op names the sheet it worked on. The parameters name it too, but a command that
    // takes no sheet parameter gets it here. A change that names no sheet lands on the sheet
    // the receiver shows.
    if !op.sheet.is_empty()
        && !params.get("sheet").is_some_and(|v| !v.is_null())
    {
        params = crate::op::with(&params, &[("sheet", Json::String(op.sheet.clone()))]);
    }
    // The view the receiver shows: it keeps it, whatever the change does to the workbook.
    let before = s.doc().ok().map(|d| (d.selection.clone(), d.wb.active().map(|sh| sh.name.clone()).unwrap_or_default()));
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
    outcome?;
    Ok(())
}

