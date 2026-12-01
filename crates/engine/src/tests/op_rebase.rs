//! The changes that wait for an answer, moved onto the workbook the other machines have.
//!
//! The machines in these tests are real sessions, and the server between them is a small fake:
//! it gives every change a place in one order and tells every machine about it. A change the
//! server made is told to the machine that made it as an answer (`collab.ack`), and to the other
//! machines as a change that landed (`collab.receive`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use gridcraft_core::{CellRef, Value};
use serde_json::{Value as Json, json};

use super::{s, v};
use crate::op_transform::{Transformed, transform_op};
use crate::{OpRecord, OpSink, OpWarning, OpWarningSink, Session};

/// The changes the machines have sent, waiting for the server: the machine that made the change,
/// how much of the server's order that machine had seen, and the change itself.
type Queue = Arc<Mutex<VecDeque<(usize, usize, OpRecord)>>>;

/// The warnings a machine has sent.
type Warnings = Arc<Mutex<Vec<OpWarning>>>;

/// A server that gives every change a place in one order, and tells every machine about it.
///
/// The server does two things. It puts every change in one order, and it moves a change onto
/// the changes that came before it and that the machine had not seen yet: a change made before
/// the machine knew about a row that came in names the wrong cell. A change that cannot be made
/// any more is dropped — there is nothing left to tell the other machines about it.
struct Server {
    /// The changes the machines have sent, in the order they arrived.
    queue: Queue,
    /// The changes in the order the server gave them.
    log: Vec<OpRecord>,
}

impl Server {
    fn new() -> Server {
        Server { queue: Arc::new(Mutex::new(VecDeque::new())), log: Vec::new() }
    }

    /// Puts the changes the machines sent in the server's order, and tells every machine.
    fn run(&mut self, machines: &mut [&mut Machine]) {
        while let Some((from, seen, op)) = self.take() {
            // A change that cannot be made any more is dropped: the other machines have nothing
            // to hear about it.
            let Some(placed) = self.place(seen, op) else { continue };
            for (i, machine) in machines.iter_mut().enumerate() {
                if i == from {
                    machine.confirm(placed.seq);
                } else {
                    machine.receive(&placed);
                }
                machine.saw(self.log.len());
            }
        }
    }

    /// The next change a machine sent.
    fn take(&self) -> Option<(usize, usize, OpRecord)> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front()
    }

    /// Puts the change in the server's order, and moves it onto the changes that came before it.
    fn place(&mut self, seen: usize, op: OpRecord) -> Option<OpRecord> {
        let mut placed = op;
        for earlier in self.log.iter().skip(seen) {
            match transform_op(&placed, earlier) {
                Transformed::Keep(op) => placed = op,
                Transformed::Drop { .. } => return None,
            }
        }
        self.log.push(placed.clone());
        Some(placed)
    }
}

/// A machine in the test: a session, and the warnings it has sent.
struct Machine {
    session: Session,
    warnings: Warnings,
    /// How much of the server's order this machine has seen.
    seen: Arc<Mutex<usize>>,
}

impl Machine {
    /// A machine with a workbook of its own, sending its changes to the server.
    fn new(index: usize, queue: &Queue) -> Machine {
        let mut session = s();
        let seen = Arc::new(Mutex::new(0));
        let sink: OpSink = {
            let queue = queue.clone();
            let seen = seen.clone();
            Box::new(move |op| {
                let seen = *seen.lock().unwrap_or_else(|e| e.into_inner());
                queue.lock().unwrap_or_else(|e| e.into_inner()).push_back((index, seen, op));
                Ok(())
            })
        };
        session.set_op_sink(Some(sink));
        let warnings: Warnings = Arc::new(Mutex::new(Vec::new()));
        let warn: OpWarningSink = {
            let warnings = warnings.clone();
            Box::new(move |warning| warnings.lock().unwrap_or_else(|e| e.into_inner()).push(warning))
        };
        session.set_op_warning_sink(Some(warn));
        Machine { session, warnings, seen }
    }

    /// The machine makes a change.
    fn change(&mut self, id: &str, params: Json) {
        self.session.execute(id, params).unwrap();
    }

    /// The server confirms the change the machine made.
    fn confirm(&mut self, seq: u64) {
        self.session.execute("collab.ack", json!({ "seq": seq })).unwrap();
    }

    /// A change from another machine lands here.
    fn receive(&mut self, op: &OpRecord) {
        self.session.execute("collab.receive", json!({ "op": op })).unwrap();
    }

    /// The machine has seen the server's order up to `n` changes.
    fn saw(&self, n: usize) {
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = n;
    }

    /// The workbook the machine shows.
    fn workbook(&self) -> &gridcraft_model::Workbook {
        &self.session.doc().unwrap().wb
    }

    /// The value in a cell of the machine's workbook.
    fn value(&self, at: &str) -> Value {
        self.session.doc().unwrap().wb.active().unwrap().value(CellRef::parse(at).unwrap())
    }

    /// The warnings the machine sent.
    fn warnings(&self) -> MutexGuard<'_, Vec<OpWarning>> {
        self.warnings.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[test]
fn two_machines_that_change_different_cells_come_out_with_the_same_workbook() {
    let mut server = Server::new();
    let mut a = Machine::new(0, &server.queue);
    let mut b = Machine::new(1, &server.queue);
    a.change("cell.set", json!({"cell": "A1", "input": "one"}));
    b.change("cell.set", json!({"cell": "B1", "input": "two"}));
    server.run(&mut [&mut a, &mut b]);
    assert_eq!(a.workbook(), b.workbook(), "the two machines have the same workbook");
    assert_eq!(a.value("A1"), Value::text("one"));
    assert_eq!(b.value("B1"), Value::text("two"));
}

#[test]
fn a_change_that_waits_moves_onto_the_row_another_machine_put_in() {
    let mut server = Server::new();
    let mut a = Machine::new(0, &server.queue);
    let mut b = Machine::new(1, &server.queue);
    a.change("home.insertRows", json!({"rows": "2:2", "count": 1}));
    b.change("cell.set", json!({"cell": "A5", "input": "x"}));
    server.run(&mut [&mut a, &mut b]);
    assert_eq!(a.workbook(), b.workbook(), "the two machines have the same workbook");
    assert_eq!(b.value("A6"), Value::text("x"), "the cell moved down with the row that came in");
    assert_eq!(a.value("A6"), Value::text("x"), "and the other machine sees it in the same place");
}

#[test]
fn the_change_the_server_placed_last_is_the_one_that_stays() {
    let mut server = Server::new();
    let mut a = Machine::new(0, &server.queue);
    let mut b = Machine::new(1, &server.queue);
    a.change("cell.set", json!({"cell": "A1", "input": "one"}));
    b.change("cell.set", json!({"cell": "A1", "input": "two"}));
    server.run(&mut [&mut a, &mut b]);
    assert_eq!(a.value("A1"), Value::text("two"), "the change the server placed last is the one that stays");
    assert_eq!(b.value("A1"), Value::text("two"));
    assert_eq!(a.workbook(), b.workbook(), "the two machines have the same workbook");
}

#[test]
fn a_change_that_cannot_be_applied_any_more_is_dropped_with_a_warning() {
    let mut server = Server::new();
    let mut a = Machine::new(0, &server.queue);
    let mut b = Machine::new(1, &server.queue);
    a.change("cell.set", json!({"cell": "A5", "input": "gone"}));
    a.change("home.deleteRows", json!({"rows": "5:5"}));
    b.change("cell.set", json!({"cell": "A5", "input": "x"}));
    server.run(&mut [&mut a, &mut b]);
    assert_eq!(a.workbook(), b.workbook(), "the two machines have the same workbook");
    let warnings = b.warnings();
    assert!(!warnings.is_empty(), "the machine is told that its change was dropped");
    assert!(warnings[0].reason.contains("deleted"), "the reason says why: {}", warnings[0].reason);
}

#[test]
fn the_receiver_keeps_its_own_view_when_a_change_lands() {
    let mut server = Server::new();
    let mut a = Machine::new(0, &server.queue);
    let mut b = Machine::new(1, &server.queue);
    // The receiver has a change of its own waiting, and looks at the sheet its own way.
    a.change("cell.set", json!({"cell": "B2", "input": "mine"}));
    a.session.execute("selection.set", json!({"range": "C3:D4"})).unwrap();
    a.session.execute("view.zoom", json!({"percent": 150})).unwrap();
    let selection = a.session.doc().unwrap().selection.clone();
    b.change("cell.set", json!({"cell": "A1", "input": "x"}));
    server.run(&mut [&mut a, &mut b]);
    let d = a.session.doc().unwrap();
    assert_eq!(d.selection, selection, "the receiver keeps its own selection");
    assert_eq!(d.wb.active().unwrap().zoom, 150, "and its own zoom");
    assert_eq!(a.value("A1"), Value::text("x"), "and the change that landed is there");
    assert_eq!(a.value("B2"), Value::text("mine"), "and the change that was waiting");
}

#[test]
fn an_answer_for_the_wrong_change_is_refused() {
    let server = Server::new();
    let mut a = Machine::new(0, &server.queue);
    a.change("cell.set", json!({"cell": "A1", "input": "one"}));
    a.change("cell.set", json!({"cell": "A2", "input": "two"}));
    let err = a.session.execute("collab.ack", json!({ "seq": 2 })).unwrap_err();
    assert!(err.to_string().contains("not the next one"), "{err}");
    // The change that is waiting is the one that can be confirmed.
    a.session.execute("collab.ack", json!({ "seq": 1 })).unwrap();
}

#[test]
fn an_answer_for_a_change_that_is_not_waiting_is_refused() {
    let mut s = s();
    let err = s.execute("collab.ack", json!({ "seq": 1 })).unwrap_err();
    assert!(err.to_string().contains("waiting"), "{err}");
}

#[test]
fn a_change_that_cannot_be_applied_leaves_the_workbook_alone() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "one"})).unwrap();
    let before = s.doc().unwrap().wb.clone();
    let err = s
        .execute("collab.receive", json!({"op": {"id": "cell.set", "params": {"cell": "A1", "input": "two", "sheet": "Nope"}}}))
        .unwrap_err();
    assert!(err.to_string().contains("Nope"), "the error names the sheet: {err}");
    assert_eq!(*s.doc().unwrap().wb, *before, "the workbook is the one it was");
}

#[test]
fn a_session_that_collaborates_with_nobody_keeps_its_own_ways() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v(&s, "A1"), Value::Empty, "undo works as it did before");
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(v(&s, "A1"), Value::Number(1.0));
    // Nothing waits for an answer: the session sends nothing.
    assert!(s.execute("collab.ack", json!({ "seq": 1 })).is_err());
}

#[test]
fn a_change_that_cannot_be_applied_leaves_the_workbook_alone_when_other_machines_are_around() {
    let mut server = Server::new();
    let mut a = Machine::new(0, &server.queue);
    let mut b = Machine::new(1, &server.queue);
    a.change("cell.set", json!({"cell": "A1", "input": "one"}));
    server.run(&mut [&mut a, &mut b]);
    let before = a.workbook().clone();
    // A change for a sheet that is not here cannot land, and it does not take the workbook with it.
    let err = a
        .session
        .execute("collab.receive", json!({"op": {"id": "cell.set", "params": {"cell": "A1", "input": "two", "sheet": "Nope"}}}))
        .unwrap_err();
    assert!(err.to_string().contains("Nope"), "the error names the sheet: {err}");
    assert_eq!(*a.workbook(), before, "the workbook is the one it was");
}

#[test]
fn more_changes_than_the_session_may_wait_for_ask_for_the_whole_file() {
    let server = Server::new();
    let mut a = Machine::new(0, &server.queue);
    for row in 1..=(crate::op_rebase::MAX_PENDING + 1) {
        a.change("cell.set", json!({"cell": format!("A{row}"), "input": "x"}));
    }
    let warnings = a.warnings();
    assert!(!warnings.is_empty(), "the host is told that the session cannot wait for more");
    assert!(warnings[0].reason.contains("resync_needed"), "the reason says why: {}", warnings[0].reason);
    drop(warnings);
    assert!(a.session.needs_resync(), "the session cannot follow the other machines any more");
    assert_eq!(a.session.resync_reason(), Some("too_many_pending"), "the reason says why");
    let status = a.session.execute("collab.status", json!({})).unwrap();
    assert_eq!(
        status["pending"],
        json!(crate::op_rebase::MAX_PENDING),
        "the changes that are waiting stop growing"
    );
}

#[test]
fn a_formula_that_conflicts_with_another_machine_change_is_dropped_with_a_warning() {
    let server = Server::new();
    let mut a = Machine::new(0, &server.queue);
    // A second sheet, and a formula on it that reads the first sheet.
    a.session.execute("home.insertSheet", json!({"name": "Sheet2"})).unwrap();
    a.session.execute("sheet.activate", json!({"sheet": 1})).unwrap();
    a.change("cell.set", json!({"cell": "A1", "input": "=Sheet1!A5"}));
    // Another machine puts a row in on the first sheet: the formula reads cells that moved.
    let out = a
        .session
        .execute("collab.receive", json!({"op": {"id": "home.insertRows", "params": {"rows": "1:1", "count": 1, "sheet": "Sheet1"}, "sheet": "Sheet1"}}))
        .unwrap();
    assert!(!out["dropped"].as_array().unwrap().is_empty(), "the change was dropped");
    let warnings = a.warnings();
    assert!(
        warnings.iter().any(|w| w.reason.contains("formula_conflict")),
        "the person is told their formula conflicts: {warnings:?}"
    );
}
