//! The read-only mode: what it refuses, what it still runs, and what it leaves alone.

use gridcraft_core::Value;
use serde_json::json;

use super::{s, v};
use crate::Session;

/// The commands that would change the workbook, and the parameters each one needs.
fn changes() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        ("cell.set", json!({"cell": "A1", "input": "2"})),
        ("range.setValues", json!({"range": "A1", "values": [[2]]})),
        ("home.bold", json!({"range": "A1"})),
        ("home.fillColor", json!({"range": "A1", "color": "#FF0000"})),
        ("home.insertRows", json!({"range": "A1", "count": 1})),
        ("sheet.rename", json!({"sheet": 0, "name": "Other"})),
        ("edit.undo", json!({})),
        ("edit.redo", json!({})),
        ("edit.paste", json!({})),
        ("edit.clearContents", json!({"range": "A1"})),
        ("edit.fillDown", json!({"range": "A1:A2"})),
        ("file.save", json!({"path": "gridcraft-read-only-test.xlsx"})),
        ("file.new", json!({})),
    ]
}

#[test]
fn a_read_only_session_refuses_every_command_that_would_change_the_workbook() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    s.execute("home.bold", json!({"range": "A1"})).unwrap();
    let wb = s.doc().unwrap().wb.clone();
    let undo = s.doc().unwrap().undo.len();
    s.set_read_only(true);
    for (id, params) in changes() {
        let err = s.execute(id, params).unwrap_err();
        assert_eq!(err.code(), "read_only", "{id}");
    }
    // The workbook is the one it was: nothing changed, and nothing was undone either.
    assert!(std::sync::Arc::ptr_eq(&s.doc().unwrap().wb, &wb), "the workbook was replaced");
    assert_eq!(v(&s, "A1"), Value::Number(1.0));
    assert_eq!(s.doc().unwrap().undo.len(), undo, "the history changed");
    assert_eq!(s.doc().unwrap().wb.sheet(0).unwrap().name, "Sheet1");
}

#[test]
fn a_read_only_session_still_runs_the_commands_that_only_look() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    s.set_read_only(true);
    // The selection and the view are the reader's own.
    s.execute("selection.set", json!({"range": "B2:C3"})).unwrap();
    let sel = &s.doc().unwrap().selection;
    assert_eq!(sel.active, gridcraft_core::CellRef::new(1, 1), "B2 is the active cell");
    assert_eq!(sel.ranges, vec![gridcraft_core::RangeRef::parse("B2:C3").unwrap()]);
    s.execute("view.zoom", json!({"percent": 120})).unwrap();
    assert_eq!(s.doc().unwrap().wb.active().unwrap().zoom, 120);
    // Copying and looking still work.
    let copied = s.execute("edit.copy", json!({"range": "A1"})).unwrap();
    assert_eq!(copied["text"], json!("1\n"), "the cell's text, as it is copied");
    let got = s.execute("cell.get", json!({"cell": "A1"})).unwrap();
    assert_eq!(got["value"], json!(1.0));
}

#[test]
fn turning_the_mode_off_lets_the_commands_run_again() {
    let mut s = s();
    s.set_read_only(true);
    assert!(s.execute("cell.set", json!({"cell": "A1", "input": "1"})).is_err());
    s.set_read_only(false);
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    assert_eq!(v(&s, "A1"), Value::Number(1.0));
}

#[test]
fn the_command_that_sets_the_mode_is_never_refused_by_it() {
    let mut s = s();
    let r = s.execute("collab.setReadOnly", json!({"on": true})).unwrap();
    assert_eq!(r["on"], json!(true));
    assert!(s.is_read_only());
    // The mode is on, and the command that turns it off still runs.
    let r = s.execute("collab.setReadOnly", json!({"on": false})).unwrap();
    assert_eq!(r["on"], json!(false));
    assert!(!s.is_read_only());
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    assert_eq!(v(&s, "A1"), Value::Number(1.0));
}

#[test]
fn turning_the_mode_on_and_off_writes_no_journal_entry() {
    let mut s = s();
    let journal = s.journal.len();
    s.execute("collab.setReadOnly", json!({"on": true})).unwrap();
    s.execute("collab.setReadOnly", json!({"on": false})).unwrap();
    assert_eq!(s.journal.len(), journal, "the mode is not an action of the workbook");
}

#[test]
fn a_command_run_by_another_command_is_refused_too() {
    // A command that edits a cell: with the mode on, the edit inside it is refused.
    crate::cmd::register_test_command("test.readOnlyNestedEdit", |s: &mut Session, _| {
        s.execute("cell.set", json!({"cell": "A1", "input": "1"}))?;
        Ok(json!({}))
    });
    let mut s = s();
    s.set_read_only(true);
    let err = s.execute("test.readOnlyNestedEdit", json!({})).unwrap_err();
    assert_eq!(err.code(), "read_only");
    assert_eq!(v(&s, "A1"), Value::Empty);
}

#[test]
fn a_command_that_turns_the_mode_on_while_it_runs_leaves_nothing_half_done() {
    // A command that edits a cell and then tries to turn the mode on: the mode is a state of the
    // session between commands, so the attempt is refused and the command fails as a whole.
    crate::cmd::register_test_command("test.readOnlyEditThenLock", |s: &mut Session, _| {
        s.execute("cell.set", json!({"cell": "A1", "input": "1"}))?;
        s.execute("collab.setReadOnly", json!({"on": true}))?;
        Ok(json!({}))
    });
    let mut s = s();
    let r = s.grouped("Test", |s| s.execute("test.readOnlyEditThenLock", json!({})));
    assert!(r.is_err(), "the mode cannot be turned on while a command runs");
    // The workbook is as it was: the failed step took its edit with it.
    assert_eq!(v(&s, "A1"), Value::Empty);
    assert!(!s.is_read_only(), "the mode stayed as it was");
}
