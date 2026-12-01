//! The collaboration op: what a session sends about a change, and what it does with a change
//! from another machine.

use std::sync::{Arc, Mutex, MutexGuard};

use gridcraft_core::Value;
use serde_json::json;

use super::{s, v};
use crate::{OpRecord, OpSink, OpWarning, OpWarningSink, Session};

/// The ops a session has sent.
type Ops = Arc<Mutex<Vec<OpRecord>>>;
/// The warnings a session has sent.
type Warnings = Arc<Mutex<Vec<OpWarning>>>;

/// A session that keeps every op it makes and every warning it sends.
fn recorder(s: &mut Session) -> (Ops, Warnings) {
    let ops: Ops = Arc::new(Mutex::new(Vec::new()));
    let warnings: Warnings = Arc::new(Mutex::new(Vec::new()));
    let sink: OpSink = {
        let ops = ops.clone();
        Box::new(move |op| {
            ops.lock().unwrap_or_else(|e| e.into_inner()).push(op);
            Ok(())
        })
    };
    let warn: OpWarningSink = {
        let warnings = warnings.clone();
        Box::new(move |warning| warnings.lock().unwrap_or_else(|e| e.into_inner()).push(warning))
    };
    s.set_op_sink(Some(sink));
    s.set_op_warning_sink(Some(warn));
    (ops, warnings)
}

/// The ops a session has sent.
fn ops_of(ops: &Ops) -> MutexGuard<'_, Vec<OpRecord>> {
    ops.lock().unwrap_or_else(|e| e.into_inner())
}

/// The warnings a session has sent.
fn warnings_of(warnings: &Warnings) -> MutexGuard<'_, Vec<OpWarning>> {
    warnings.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn entering_a_cell_sends_one_op_that_names_the_sheet() {
    let mut s = s();
    let (ops, _) = recorder(&mut s);
    s.execute("cell.set", json!({"cell": "A1", "input": "hello"})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1, "one command, one op");
    assert_eq!(ops[0].id, "cell.set");
    assert_eq!(ops[0].sheet, "Sheet1", "the op names the sheet it works on");
    assert_eq!(ops[0].params["sheet"], json!("Sheet1"), "and the parameters name it too");
    assert_eq!(ops[0].params["cell"], json!("A1"));
    assert_eq!(ops[0].params["input"], json!("hello"));
}

#[test]
fn a_format_command_sends_the_range_it_worked_on() {
    let mut s = s();
    s.execute("selection.set", json!({"range": "A1:B2"})).unwrap();
    let (ops, _) = recorder(&mut s);
    s.execute("home.bold", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].id, "home.bold");
    assert_eq!(ops[0].params["range"], json!("A1:B2"), "the range the selection held");
    assert_eq!(ops[0].params["sheet"], json!("Sheet1"));
    assert_eq!(ops[0].params["on"], json!(true), "the state it set, not a toggle");
}

#[test]
fn a_command_that_runs_another_command_sends_one_op() {
    crate::cmd::register_test_command("test.opRunsAnother", |s: &mut Session, _| {
        s.execute("cell.set", json!({"cell": "B2", "input": "x"}))?;
        Ok(json!({}))
    });
    let mut s = s();
    let (ops, _) = recorder(&mut s);
    s.execute("test.opRunsAnother", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1, "the change is sent once, not once per command that ran");
    assert_eq!(ops[0].id, "cell.set", "the op is the change that was made");
    assert_eq!(ops[0].params["cell"], json!("B2"));
}

#[test]
fn applying_a_change_from_another_machine_sends_no_op() {
    let mut s = s();
    let (ops, warnings) = recorder(&mut s);
    s.execute(
        "collab.apply",
        json!({"op": {"id": "cell.set", "params": {"cell": "A1", "input": "hi", "sheet": "Sheet1"}, "sheet": "Sheet1"}, "origin": "other"}),
    )
    .unwrap();
    assert!(ops_of(&ops).is_empty(), "a change from another machine is not sent on");
    assert!(warnings_of(&warnings).is_empty(), "and it is not a change the others cannot follow");
    assert_eq!(v(&s, "A1"), Value::Text("hi".into()));
}

#[test]
fn applying_a_change_keeps_the_selection_of_the_receiver() {
    let mut s = s();
    s.execute("selection.set", json!({"range": "C3:D4"})).unwrap();
    let before = s.doc().unwrap().selection.clone();
    s.execute("collab.apply", json!({"op": {"id": "cell.set", "params": {"cell": "A1", "input": "hi"}}})).unwrap();
    assert_eq!(s.doc().unwrap().selection, before, "the receiver keeps its own selection");
}

#[test]
fn an_op_for_a_sheet_that_is_not_here_fails_with_a_clear_error() {
    let mut s = s();
    let err = s
        .execute("collab.apply", json!({"op": {"id": "cell.set", "params": {"cell": "A1", "input": "hi", "sheet": "Nope"}}}))
        .unwrap_err();
    assert!(err.to_string().contains("Nope"), "the error names the sheet: {err}");
    assert_eq!(v(&s, "A1"), Value::Empty, "nothing was written");
}

#[test]
fn an_op_that_is_not_a_change_another_machine_can_send_is_refused() {
    let mut s = s();
    let err = s.execute("collab.apply", json!({"op": {"id": "edit.undo", "params": {}}})).unwrap_err();
    assert!(err.to_string().contains("edit.undo"), "the error names the command: {err}");
}

#[test]
fn a_command_that_fails_sends_no_op() {
    let mut s = s();
    let (ops, _) = recorder(&mut s);
    assert!(s.execute("cell.set", json!({"cell": "A1"})).is_err(), "no input to enter");
    assert!(ops_of(&ops).is_empty(), "a command that failed changed nothing");
}

#[test]
fn the_op_count_goes_up_by_one_and_never_back() {
    let mut s = s();
    let (ops, _) = recorder(&mut s);
    for cell in ["A1", "A2", "A3"] {
        s.execute("cell.set", json!({"cell": cell, "input": "1"})).unwrap();
    }
    let seqs: Vec<u64> = ops_of(&ops).iter().map(|op| op.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3], "the count goes up by one per op");
    // The journal is cut, the count is not: it is the session's own, not the journal's index.
    s.truncate_journal(0);
    s.execute("cell.set", json!({"cell": "A4", "input": "1"})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.last().unwrap().seq, 4, "the count does not follow the journal");
}

#[test]
fn a_command_the_collaboration_does_not_carry_sends_a_warning() {
    let mut s = s();
    let (ops, warnings) = recorder(&mut s);
    s.execute("home.fontName", json!({"range": "A1", "name": "Georgia"})).unwrap();
    assert!(ops_of(&ops).is_empty(), "the change is not carried");
    let warnings = warnings_of(&warnings);
    assert_eq!(warnings.len(), 1, "the other machines are told");
    assert_eq!(warnings[0].id, "home.fontName");
    assert!(warnings[0].reason.contains("whole file"), "{}", warnings[0].reason);
}

#[test]
fn two_sessions_come_out_with_the_same_workbook() {
    let mut a = s();
    let (ops, _) = recorder(&mut a);
    a.execute("cell.set", json!({"cell": "A1", "input": "hello"})).unwrap();
    a.execute("home.bold", json!({"range": "A1"})).unwrap();
    a.execute("home.insertRows", json!({"rows": "2", "count": 1})).unwrap();
    a.execute("sheet.rename", json!({"sheet": 0, "name": "Renamed"})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 4, "one op per change");

    let mut b = s();
    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    assert_eq!(a.doc().unwrap().wb, b.doc().unwrap().wb, "the two workbooks are the same");
    assert_eq!(b.doc().unwrap().wb.sheets[0].name, "Renamed");
}
