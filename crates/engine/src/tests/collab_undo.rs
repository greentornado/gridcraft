//! Undo while several people edit the same file: the refusal, and the history that goes.
//!
//! A session that sends its changes to another machine cannot undo: its history is a snapshot
//! of this workbook alone, so restoring one would leave the other machines with a different
//! file. A change that came from another machine has the same problem the other way round: the
//! steps this session kept are of a workbook that change has just left behind.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gridcraft_core::Value;
use serde_json::json;

use super::{s, v};
use crate::{OpRecord, OpSink, Session};

/// A session that sends every change it makes to another machine, with the count of the ops it
/// sent.
fn collaborating(s: &mut Session) -> Arc<AtomicUsize> {
    let sent = Arc::new(AtomicUsize::new(0));
    let sink: OpSink = {
        let sent = sent.clone();
        Box::new(move |_op: OpRecord| {
            sent.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
    };
    s.set_op_sink(Some(sink));
    sent
}

#[test]
fn undo_and_redo_are_refused_while_the_session_sends_its_changes_elsewhere() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    let wb = s.doc().unwrap().wb.clone();
    collaborating(&mut s);
    for id in ["edit.undo", "edit.redo"] {
        let err = s.execute(id, json!({})).unwrap_err();
        assert_eq!(err.code(), "collab_undo", "{id}");
        assert!(err.to_string().contains("Undo is off while several people edit this file"), "{err}");
    }
    // The workbook is the one it was: nothing was undone and nothing was redone.
    assert!(Arc::ptr_eq(&s.doc().unwrap().wb, &wb), "the workbook changed");
    assert_eq!(v(&s, "A1"), Value::Number(1.0));
}

#[test]
fn the_refusal_comes_before_the_history_is_looked_at() {
    // A session with nothing to undo is refused for the same reason: the history of a
    // collaboration is not this machine's to step through.
    let mut s = s();
    collaborating(&mut s);
    let err = s.execute("edit.undo", json!({})).unwrap_err();
    assert_eq!(err.code(), "collab_undo");
}

#[test]
fn without_a_sink_undo_runs_as_before() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v(&s, "A1"), Value::Empty);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(v(&s, "A1"), Value::Number(1.0));
}

#[test]
fn taking_the_sink_away_lets_undo_run_again() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    collaborating(&mut s);
    assert_eq!(s.execute("edit.undo", json!({})).unwrap_err().code(), "collab_undo");
    s.set_op_sink(None);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v(&s, "A1"), Value::Empty);
}

#[test]
fn a_change_from_another_machine_leaves_no_steps_behind() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    s.execute("home.bold", json!({"range": "A1"})).unwrap();
    assert!(!s.doc().unwrap().undo.is_empty(), "the edits made steps");
    s.execute("collab.apply", json!({"op": {"id": "cell.set", "params": {"cell": "B1", "input": "2"}}})).unwrap();
    let d = s.doc().unwrap();
    assert!(d.undo.is_empty(), "the old steps are gone");
    assert!(d.redo.is_empty(), "and so is the redo history");
}

#[test]
fn a_change_that_does_not_land_leaves_no_steps_behind_either() {
    // The change failed, so the workbook may be in any state: the steps are of one that no
    // longer holds, and they go with it.
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    assert!(!s.doc().unwrap().undo.is_empty(), "the edit made a step");
    assert!(
        s.execute("collab.apply", json!({"op": {"id": "cell.set", "params": {"cell": "A1", "input": "2", "sheet": "Nope"}}})).is_err(),
        "the change could not land"
    );
    assert!(s.doc().unwrap().undo.is_empty(), "the stale steps are gone");
}

#[test]
fn the_read_only_mode_still_refuses_the_undo() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "1"})).unwrap();
    s.set_read_only(true);
    let err = s.execute("edit.undo", json!({})).unwrap_err();
    assert_eq!(err.code(), "read_only");
    assert_eq!(v(&s, "A1"), Value::Number(1.0), "the cell kept its value");
}
