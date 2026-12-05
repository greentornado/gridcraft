//! The changes this session is waiting for, moved onto the workbook the other machines have.
//!
//! A session that sends its changes to a server waits for the server to say where they belong.
//! Until then a change is *pending*: it is on the screen, but the other machines do not have it
//! yet. When a change from another machine lands, the pending changes have to move onto the new
//! workbook: the grid they name is not the grid it is now (a row came in, a row went away, a
//! sheet has another name).
//!
//! The move is the work of [`transform_op`]: it reads the pending change and the change that
//! landed, and writes the change the pending one becomes ([`Transformed`]). A pending change that
//! cannot be applied any more — the row it names is gone — is dropped with a reason, and the
//! host is told through the warning channel.
//!
//! The workbook the session shows is always the same thing: the workbook the other machines have
//! ([`Rebase::confirmed`]), with the pending changes on top. So a change from another machine
//! starts from the confirmed workbook again, and the pending changes are put back on top of it,
//! moved onto the grid the change left behind.
//!
//! Each workbook has its own state: the changes a session is waiting for in one workbook are
//! not forgotten when it opens another one, and the answer that confirms one of them is about
//! the workbook it was made in.

use std::sync::Arc;

use gridcraft_core::CellRef;
use gridcraft_model::{Color, Sheet, SheetViewMode, Visibility, Workbook};
use serde::Serialize;

use crate::cmd::collab::apply_change;
use crate::op::OpRecord;
use crate::op_transform::{Transformed, transform_op};
use crate::{EngineError, Result, Selection, Session};

/// The most changes a session may wait for at once. Past this the session asks for the whole
/// file again: it cannot keep every pending change and move it onto the new workbook.
pub const MAX_PENDING: usize = 1000;

/// The state of the collaboration on one workbook.
#[derive(Clone, Debug)]
pub struct Rebase {
    /// The workbook this is about.
    pub doc: u64,
    /// The workbook as the other machines have it: the changes they confirmed or sent, in the
    /// order this session heard of them.
    pub confirmed: Arc<Workbook>,
    /// The changes this session made that the server has not confirmed yet, oldest first.
    pub pending: Vec<OpRecord>,
    /// The number the server gave the last change it sent for this workbook.
    ///
    /// The server numbers the changes it sends: a change whose number is one this session has
    /// already seen is one the server sent twice, and a change whose number skips one is a
    /// change this session missed.
    pub last_server_seq: Option<u64>,
}

/// What the collaboration is waiting for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabStatus {
    /// Whether the session needs the whole file again before it can follow the other machines.
    pub needs_resync: bool,
    /// Why the session needs the whole file again: `unsupported_change`, `too_many_pending`,
    /// `send_failed`, `confirm_failed` or `gap`.
    pub reason: Option<String>,
    /// How many changes are waiting for an answer.
    pub pending: usize,
    /// The number the server gave the last change it sent.
    pub last_server_seq: Option<u64>,
}

/// The error a session that is behind the other machines gives: the whole file is needed again.
pub(crate) fn resync_needed() -> EngineError {
    EngineError::Other(
        "resync_needed: the whole file is needed again before this session can follow the other machines.".into(),
    )
}

/// What a session did with the changes that were waiting.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rebased {
    /// The waiting changes that are still waiting, moved onto the new workbook.
    pub kept: usize,
    /// The waiting changes that could not be applied, with the reason why.
    pub dropped: Vec<String>,
}

/// The view the receiver shows: its selection, the sheet it shows, and the look of the sheets.
///
/// The view belongs to the person looking at the workbook: a change from another machine moves
/// the cells, not the selection, the sheet or the zoom.
struct View {
    /// The receiver's own selection.
    selection: Selection,
    /// The sheet the receiver shows.
    sheet: String,
    /// How each sheet looks, by the sheet's identity.
    looks: Vec<(u64, Look)>,
}

/// How a sheet looks: the parts of a sheet that say how it is shown, not what it holds.
///
/// The look of a sheet belongs to the person looking at it: a change from another machine moves
/// the cells, not the zoom or the frozen panes. The rebase puts the workbook back to the
/// confirmed state, and the look of the sheets comes back with it.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    zoom: u16,
    freeze: Option<(u32, u32)>,
    tab_color: Option<Color>,
    visibility: Visibility,
    show_gridlines: bool,
    show_outline_symbols: bool,
    summary_below: bool,
    summary_right: bool,
    show_headings: bool,
    show_formulas: bool,
    show_zeros: bool,
    right_to_left: bool,
    view_active: CellRef,
    view_top_left: CellRef,
    view: SheetViewMode,
}

impl Look {
    /// The look of a sheet, as it is now.
    fn of(sheet: &Sheet) -> Look {
        Look {
            zoom: sheet.zoom,
            freeze: sheet.freeze,
            tab_color: sheet.tab_color,
            visibility: sheet.visibility,
            show_gridlines: sheet.show_gridlines,
            show_outline_symbols: sheet.show_outline_symbols,
            summary_below: sheet.summary_below,
            summary_right: sheet.summary_right,
            show_headings: sheet.show_headings,
            show_formulas: sheet.show_formulas,
            show_zeros: sheet.show_zeros,
            right_to_left: sheet.right_to_left,
            view_active: sheet.view_active,
            view_top_left: sheet.view_top_left,
            view: sheet.view,
        }
    }

    /// Whether the sheet already looks like this.
    fn is(&self, sheet: &Sheet) -> bool {
        Look::of(sheet) == *self
    }

    /// Gives the sheet this look.
    fn give(&self, sheet: &mut Sheet) {
        sheet.zoom = self.zoom;
        sheet.freeze = self.freeze;
        sheet.tab_color = self.tab_color;
        sheet.visibility = self.visibility;
        sheet.show_gridlines = self.show_gridlines;
        sheet.show_outline_symbols = self.show_outline_symbols;
        sheet.summary_below = self.summary_below;
        sheet.summary_right = self.summary_right;
        sheet.show_headings = self.show_headings;
        sheet.show_formulas = self.show_formulas;
        sheet.show_zeros = self.show_zeros;
        sheet.right_to_left = self.right_to_left;
        sheet.view_active = self.view_active;
        sheet.view_top_left = self.view_top_left;
        sheet.view = self.view;
    }
}

impl Session {
    /// A change another machine made, and the changes this session was waiting for moved onto it.
    ///
    /// The workbook goes back to the state the other machines confirmed, the change lands on it,
    /// and the changes that were waiting are put on top of it again — moved onto the grid the
    /// change left behind. A waiting change that cannot be applied any more is dropped with a
    /// reason, and the host is told.
    ///
    /// The receiver keeps its own view: its selection and the sheet it shows are as they were,
    /// and the change is not an undo step of this session.
    pub fn collab_receive(&mut self, remote: OpRecord) -> Result<Rebased> {
        if !crate::op::carried(&remote.id) {
            return Err(EngineError::Other(format!("`{}` is not a change another machine can send.", remote.id)));
        }
        // The session is behind the other machines: the whole file is needed again. A change
        // that landed now would land on a workbook that is not the one the other machines have,
        // and the local changes would go with it.
        if self.needs_resync {
            return Err(resync_needed());
        }
        let Some(uid) = self.active().map(|d| d.uid) else { return Err(EngineError::NoDocument) };
        // The state of the collaboration: the workbook the other machines have, and the changes
        // that are waiting for an answer. Each workbook has its own.
        self.rebase_of(uid);
        // The view the receiver shows: it keeps it, whatever the change does to the workbook.
        let view = self.view();
        // The workbook goes back to the state the other machines confirmed.
        self.reset_to_confirmed(uid);
        // The look of the sheets is the receiver's own: it comes back with the workbook.
        self.restore_looks(&view);
        // The change lands on it.
        let landed = apply_change(self, &remote);
        // The confirmed workbook is the one with the change on it.
        self.confirm_now(uid);
        // The changes that were waiting move onto the new workbook.
        let mut outcome = Rebased::default();
        let waiting = self.rebases.get_mut(&uid).map(|rebase| std::mem::take(&mut rebase.pending)).unwrap_or_default();
        let mut kept: Vec<OpRecord> = Vec::new();
        for op in waiting {
            // A change that did not land changes nothing, so the waiting changes stay as they are.
            let moved = if landed.is_ok() { transform_op(&op, &remote) } else { Transformed::Keep(op.clone()) };
            match moved {
                Transformed::Keep(op) => match apply_change(self, &op) {
                    Ok(()) => kept.push(op),
                    Err(e) => {
                        let reason = format!("the change that was waiting could not be applied: {e}");
                        self.warn_op(&op.id, reason.clone());
                        outcome.dropped.push(reason);
                    }
                },
                Transformed::Drop { reason } => {
                    let message = if reason == crate::op_transform::FORMULA_CONFLICT {
                        // The host shows this to the person: their formula reads cells another
                        // machine moved, so it has to be entered again.
                        "your formula conflicts with another machine's change: enter it again (`formula_conflict`)".to_string()
                    } else {
                        format!("the change that was waiting was dropped: {reason}")
                    };
                    self.warn_op(&op.id, message);
                    outcome.dropped.push(reason);
                }
            }
        }
        if let Some(rebase) = self.rebases.get_mut(&uid) {
            rebase.pending = kept;
        }
        outcome.kept = self.rebases.get(&uid).map(|rebase| rebase.pending.len()).unwrap_or(0);
        // The steps this session kept are snapshots of a workbook the rebase has left behind:
        // the workbook went back to the confirmed state and the waiting changes were put on it
        // again, so the history goes with the change, as it does for `collab.apply`.
        if let Some(d) = self.active_mut() {
            d.undo.clear();
            d.redo.clear();
        }
        // The receiver's own view comes back.
        self.restore_view(view);
        // The change that did not land is the caller's to hear about: the workbook is whole.
        landed?;
        Ok(outcome)
    }

    /// The server confirmed one of the changes this session made.
    ///
    /// The change leaves the waiting list, and the confirmed workbook moves on: the change is
    /// part of the workbook the other machines have now. The change has to be the next one
    /// waiting — the server confirms the changes in the order it gave them — so an answer for
    /// another change is refused.
    ///
    /// The answer is about the workbook the change was made in: a session with more than one
    /// workbook open confirms a change on the one it belongs to. The answer can carry the
    /// number the server gave the change: the check of the server's order and the mark of the
    /// server belong to THAT workbook — the one the change was made in, not the one on the
    /// screen. Returns the workbook the confirmed change was made in.
    pub fn collab_ack(&mut self, seq: u64, server_seq: Option<u64>) -> Result<u64> {
        // The change the answer is about, and the workbook it was made in.
        let found = self
            .rebases
            .iter()
            .find_map(|(doc, rebase)| rebase.pending.iter().position(|op| op.seq == seq).map(|index| (*doc, index)));
        let Some((doc, index)) = found else {
            return Err(EngineError::Other("No change is waiting for an answer.".into()));
        };
        if index != 0 {
            let first = self.rebases.get(&doc).and_then(|rebase| rebase.pending.first()).map(|op| op.seq).unwrap_or(seq);
            return Err(EngineError::Other(format!(
                "The change {seq} is not the next one waiting for an answer ({first} is)."
            )));
        }
        let Some(op) = self.rebases.get(&doc).and_then(|rebase| rebase.pending.first()).cloned() else {
            return Err(EngineError::Other("No change is waiting for an answer.".into()));
        };
        // The number the server gave the change, checked on the workbook the change was made
        // in. A number that skips one is a change this session missed: the whole file is
        // needed again, and the change stays waiting. A number this session already has is
        // one the server sent again: it is left alone, and the answer still confirms it.
        self.accepts_server_seq(doc, "collab.ack", server_seq)?;
        // The confirmed workbook moves on: the change is part of the workbook the other
        // machines have. A change that cannot be put on it leaves the two apart — the whole
        // file is needed again, and the host is told. Dropping it quietly would leave this
        // session believing the change is confirmed when the other machines do not have it.
        if let Err(e) = self.advance_confirmed(doc, &op) {
            self.mark_resync("confirm_failed");
            self.warn_op(&op.id, format!("the confirmed change could not be applied: {e} (`resync_needed`)"));
        }
        // The change is not waiting any more.
        if let Some(rebase) = self.rebases.get_mut(&doc) {
            rebase.pending.remove(0);
        }
        // The mark of the server moves on with the answer, but never back: a number this
        // session already has is one the server sent again.
        if let Some(mark) = server_seq
            && let Some(rebase) = self.rebases.get_mut(&doc)
            && rebase.last_server_seq.is_none_or(|last| mark > last)
        {
            rebase.last_server_seq = Some(mark);
        }
        Ok(doc)
    }

    /// Whether a change the server numbered may land.
    ///
    /// The server numbers the changes it sends: a change whose number is one this session has
    /// already seen is one the server sent twice, and a change whose number skips one is a
    /// change this session missed.
    ///
    /// `Ok(true)` means the change is new. `Ok(false)` means the server sent it again: it is
    /// left alone, and the workbook is not touched. `Err` means the server skipped a change:
    /// the whole file is needed again.
    pub fn collab_accepts(&mut self, id: &str, server_seq: Option<u64>) -> Result<bool> {
        let Some(doc) = self.active().map(|d| d.uid) else { return Ok(true) };
        self.accepts_server_seq(doc, id, server_seq)
    }

    /// The same order as [`Session::collab_accepts`], but about the workbook `doc` — the
    /// change the answer confirms belongs to the workbook it was made in, which is not
    /// always the one on the screen.
    fn accepts_server_seq(&mut self, doc: u64, id: &str, server_seq: Option<u64>) -> Result<bool> {
        let Some(seq) = server_seq else { return Ok(true) };
        let Some(last) = self.rebases.get(&doc).and_then(|rebase| rebase.last_server_seq) else { return Ok(true) };
        // The server sent this change again: it is already here.
        if seq <= last {
            return Ok(false);
        }
        // The server skipped a change: this session missed it, and the workbook it has is not
        // the one the other machines have.
        if seq > last.saturating_add(1) {
            self.mark_resync("gap");
            self.warn_op(
                id,
                format!("the change {seq} skips the change {last}: the whole file is needed again (`resync_needed`)."),
            );
            return Err(resync_needed());
        }
        Ok(true)
    }

    /// The number the server gave the last change it sent for the workbook on the screen.
    pub fn last_server_seq(&self) -> Option<u64> {
        self.active().and_then(|d| self.rebases.get(&d.uid)).and_then(|rebase| rebase.last_server_seq)
    }

    /// Remembers the number the server gave the change that has just landed.
    pub fn collab_note_server_seq(&mut self, server_seq: Option<u64>) {
        let Some(seq) = server_seq else { return };
        let Some(uid) = self.active().map(|d| d.uid) else { return };
        self.rebase_of(uid).last_server_seq = Some(seq);
    }

    /// The host has sent the whole file again: the session can follow the other machines again.
    ///
    /// The host sends the file after it has loaded the latest one, so the workbook on the
    /// screen is the workbook the other machines have. The changes that were waiting are gone:
    /// the file has them. The number the server gave the last change it sent is remembered, so
    /// a change the server sends again is left alone.
    pub fn collab_resynced(&mut self, server_seq: Option<u64>) -> Result<()> {
        let Some(uid) = self.active().map(|d| d.uid) else { return Err(EngineError::NoDocument) };
        let workbook = self.active().map(|d| d.wb.clone());
        let rebase = self.rebase_of(uid);
        rebase.pending.clear();
        if let Some(workbook) = workbook {
            rebase.confirmed = workbook;
        }
        if let Some(seq) = server_seq {
            rebase.last_server_seq = Some(seq);
        }
        self.needs_resync = false;
        self.resync_reason = None;
        Ok(())
    }

    /// The number the server gave the last change it sent, right after this session joined.
    ///
    /// The changes that come after it are the ones this session has not seen: the first one
    /// that follows it is the next one, and a change that skips one means this session missed
    /// one.
    pub fn collab_set_base(&mut self, server_seq: u64) -> Result<()> {
        let Some(uid) = self.active().map(|d| d.uid) else { return Err(EngineError::NoDocument) };
        self.rebase_of(uid).last_server_seq = Some(server_seq);
        Ok(())
    }

    /// What the collaboration is waiting for: whether the session needs the whole file again,
    /// why, how many changes are waiting for an answer, and the number the server gave the last
    /// change it sent.
    pub fn collab_status(&self) -> CollabStatus {
        let rebase = self.active().and_then(|d| self.rebases.get(&d.uid));
        CollabStatus {
            needs_resync: self.needs_resync,
            reason: self.resync_reason.clone(),
            pending: rebase.map(|rebase| rebase.pending.len()).unwrap_or(0),
            last_server_seq: rebase.and_then(|rebase| rebase.last_server_seq),
        }
    }

    /// The state of the collaboration on the workbook `uid`, begun if it is not begun yet.
    ///
    /// Each workbook has its own state: a session that opens another one keeps the changes that
    /// were waiting in the first one.
    fn rebase_of(&mut self, uid: u64) -> &mut Rebase {
        let base = self.active().map(|d| d.wb.clone());
        self.rebases.entry(uid).or_insert_with(|| Rebase {
            doc: uid,
            confirmed: base.clone().unwrap_or_else(|| Arc::new(Workbook::new())),
            pending: Vec::new(),
            last_server_seq: None,
        })
    }

    /// Puts the workbook back to the state the other machines confirmed.
    fn reset_to_confirmed(&mut self, uid: u64) {
        let Some(confirmed) = self.rebases.get(&uid).map(|rebase| rebase.confirmed.clone()) else { return };
        let Some(d) = self.active_mut() else { return };
        if !Arc::ptr_eq(&d.wb, &confirmed) {
            d.wb = confirmed;
            d.calc.rebuild(&d.wb);
            d.revision += 1;
        }
    }

    /// The confirmed workbook is the one on the screen now.
    fn confirm_now(&mut self, uid: u64) {
        let Some(wb) = self.active().map(|d| d.wb.clone()) else { return };
        if let Some(rebase) = self.rebases.get_mut(&uid) {
            rebase.confirmed = wb;
        }
    }

    /// Puts the confirmed change on the confirmed workbook, and keeps the result.
    ///
    /// The workbook on the screen holds the same changes, so it comes back afterwards: the
    /// change moves from the waiting list into the confirmed workbook, not into the screen.
    ///
    /// The change is put on the workbook of `doc`: a session with more than one workbook open
    /// confirms a change on the one it was made in.
    fn advance_confirmed(&mut self, doc: u64, op: &OpRecord) -> Result<()> {
        let Some(confirmed) = self.rebases.get(&doc).map(|rebase| rebase.confirmed.clone()) else {
            return Err(EngineError::Other("No change is waiting for an answer.".into()));
        };
        let Some(index) = self.document_index(doc) else { return Err(EngineError::NoDocument) };
        // The workbook the change belongs to is the one on the screen while it is put on the
        // confirmed workbook.
        let was = self.active;
        self.active = index;
        let (working, selection, revision) = {
            let Some(d) = self.active_mut() else {
                self.active = was;
                return Err(EngineError::NoDocument);
            };
            let working = std::mem::replace(&mut d.wb, confirmed);
            d.calc.rebuild(&d.wb);
            (working, d.selection.clone(), d.revision)
        };
        let outcome = apply_change(self, op);
        let new_confirmed = self.active().map(|d| d.wb.clone());
        if let Some(d) = self.active_mut() {
            d.wb = working;
            d.calc.rebuild(&d.wb);
            d.selection = selection;
            d.revision = revision;
        }
        self.active = was;
        outcome?;
        if let (Some(rebase), Some(wb)) = (self.rebases.get_mut(&doc), new_confirmed) {
            rebase.confirmed = wb;
        }
        Ok(())
    }

    /// The view the receiver shows: its selection, the sheet it shows, and the look of the sheets.
    fn view(&self) -> Option<View> {
        let d = self.active()?;
        let looks = d.wb.sheets.iter().map(|sh| (sh.uid.get(), Look::of(sh))).collect();
        Some(View {
            selection: d.selection.clone(),
            sheet: d.wb.active().map(|sh| sh.name.clone()).unwrap_or_default(),
            looks,
        })
    }

    /// Puts the view back after a change that moved the workbook.
    fn restore_view(&mut self, view: Option<View>) {
        let Some(view) = view else { return };
        let Some(d) = self.active_mut() else { return };
        d.selection = view.selection;
        // The sheet it shows is its own: a sheet the change added or took away moves it, and the
        // sheet it showed before is the one it shows again.
        if let Some(i) = d.wb.sheet_index(&view.sheet) {
            d.wb.set_active_sheet(i);
        }
    }

    /// Puts the look of the sheets back: the zoom, the frozen panes and the rest are the
    /// receiver's own, not the server's.
    ///
    /// The sheets are found by their identity, not by their place: a change from another
    /// machine may have added a sheet or taken one away.
    fn restore_looks(&mut self, view: &Option<View>) {
        let Some(view) = view else { return };
        let Some(d) = self.active_mut() else { return };
        // Nothing to do when the sheets already look the way the receiver shows them.
        let same = view
            .looks
            .iter()
            .all(|(uid, look)| d.wb.sheets.iter().find(|sh| sh.uid.get() == *uid).is_some_and(|sh| look.is(sh)));
        if same {
            return;
        }
        let wb = Arc::make_mut(&mut d.wb);
        for (uid, look) in &view.looks {
            let Some(sh) = wb.sheets.iter_mut().find(|sh| sh.uid.get() == *uid) else { continue };
            if look.is(sh) {
                continue;
            }
            look.give(Arc::make_mut(sh));
        }
    }
}
