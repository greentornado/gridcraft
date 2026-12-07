//! The session that is behind the other machines: the whole file is needed again.
//!
//! A change the collaboration cannot carry, a change that could not be sent, or a change the
//! server skipped leaves the session behind. The host then sends the whole file again, and the
//! session says it has it (`collab.resynced`).

use std::sync::{Arc, Mutex};

use serde_json::{Value as Json, json};

use super::s;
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

/// The number of changes waiting for an answer, as the session says it.
fn pending(s: &mut Session) -> u64 {
    s.execute("collab.status", json!({})).unwrap()["pending"].as_u64().unwrap()
}

/// A command the collaboration does not carry: it changes the workbook, and no op describes it.
const NOT_CARRIED: &str = "home.fontName";

#[test]
fn a_change_the_collaboration_cannot_carry_needs_the_whole_file_again() {
    let mut s = s();
    let (_ops, warnings) = recorder(&mut s);
    s.execute(NOT_CARRIED, json!({"range": "A1", "name": "Georgia"})).unwrap();
    assert!(s.needs_resync(), "the session cannot follow the other machines any more");
    assert_eq!(s.resync_reason(), Some("unsupported_change"), "the reason says why");
    let warnings = warnings.lock().unwrap_or_else(|e| e.into_inner());
    assert!(!warnings.is_empty(), "the host is told");
    assert!(warnings[0].reason.contains("whole file"), "the host knows what to do: {}", warnings[0].reason);
}

#[test]
fn a_change_from_another_machine_waits_for_the_whole_file() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    s.execute(NOT_CARRIED, json!({"range": "A1", "name": "Georgia"})).unwrap();
    let before = s.doc().unwrap().wb.clone();
    let err = s
        .execute("collab.receive", json!({"op": {"id": "cell.set", "params": {"cell": "B1", "input": "other"}}}))
        .unwrap_err();
    assert!(err.to_string().contains("resync_needed"), "the error says what is needed: {err}");
    assert_eq!(*s.doc().unwrap().wb, *before, "the workbook keeps the local change");
}

#[test]
fn a_change_that_would_change_the_workbook_waits_for_the_whole_file_too() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    s.execute(NOT_CARRIED, json!({"range": "A1", "name": "Georgia"})).unwrap();
    let before = s.doc().unwrap().wb.clone();
    let err = s
        .execute("collab.apply", json!({"op": {"id": "cell.set", "params": {"cell": "B1", "input": "other"}}}))
        .unwrap_err();
    assert!(err.to_string().contains("resync_needed"), "the error says what is needed: {err}");
    assert_eq!(*s.doc().unwrap().wb, *before, "the workbook keeps the local change");
}

#[test]
fn a_local_change_still_runs_while_the_session_is_behind() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    s.execute("cell.set", json!({"cell": "A1", "input": "one"})).unwrap();
    assert_eq!(pending(&mut s), 1, "the change waits for an answer");
    s.execute(NOT_CARRIED, json!({"range": "A1", "name": "Georgia"})).unwrap();
    s.execute("cell.set", json!({"cell": "A2", "input": "two"})).unwrap();
    assert_eq!(
        s.execute("cell.get", json!({"cell": "A2"})).unwrap()["value"],
        json!("two"),
        "the local change runs"
    );
    assert_eq!(pending(&mut s), 1, "but it does not wait for an answer: the whole file is needed again");
}

#[test]
fn the_whole_file_the_host_sent_clears_the_state() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    s.execute("cell.set", json!({"cell": "A1", "input": "one"})).unwrap();
    s.execute(NOT_CARRIED, json!({"range": "A1", "name": "Georgia"})).unwrap();
    assert!(s.needs_resync());
    s.execute("collab.resynced", json!({"serverSeq": 7})).unwrap();
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["needsResync"], json!(false), "the session follows the other machines again");
    assert!(status["reason"].is_null(), "and there is no reason left");
    assert_eq!(status["pending"], json!(0), "the changes that were waiting are in the file");
    assert_eq!(status["lastServerSeq"], json!(7), "the number the server gave is remembered");
}

#[test]
fn a_session_that_collaborates_with_nobody_never_needs_the_whole_file_again() {
    let mut s = s();
    // No sink: the session keeps its changes to itself, as it did before.
    s.execute(NOT_CARRIED, json!({"range": "A1", "name": "Georgia"})).unwrap();
    assert!(!s.needs_resync(), "a session that sends nothing to nobody needs nothing from anyone");
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["needsResync"], json!(false));
    assert_eq!(status["pending"], json!(0));
}

/// The op another machine sent: a row put in at the second row.
fn insert_row() -> Json {
    json!({"id": "home.insertRows", "params": {"rows": "2:2", "count": 1, "sheet": "Sheet1"}, "sheet": "Sheet1"})
}

/// The value in a cell of the workbook on the screen.
fn value(s: &mut Session, at: &str) -> String {
    s.execute("cell.get", json!({"cell": at})).unwrap()["value"].as_str().unwrap_or_default().to_string()
}

#[test]
fn a_change_the_server_sent_again_is_left_alone() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    // The number the server gave the last change it sent, right after this session joined.
    s.execute("collab.setBase", json!({"serverSeq": 5})).unwrap();
    s.execute("cell.set", json!({"cell": "A3", "input": "below"})).unwrap();
    // The change lands.
    let out = s.execute("collab.apply", json!({"op": insert_row(), "serverSeq": 6})).unwrap();
    assert_eq!(out["applied"], json!(true), "the change lands");
    assert_eq!(value(&mut s, "A4"), "below", "the row that came in pushed the cell down");
    let before = s.doc().unwrap().wb.clone();
    // The server sends it again.
    let out = s.execute("collab.apply", json!({"op": insert_row(), "serverSeq": 6})).unwrap();
    assert_eq!(out["duplicate"], json!(true), "the server sent it again");
    assert_eq!(*s.doc().unwrap().wb, *before, "the row is not put in twice");
    // A change older than the one this session has is one it already has too.
    let out = s.execute("collab.apply", json!({"op": insert_row(), "serverSeq": 5})).unwrap();
    assert_eq!(out["duplicate"], json!(true), "the server sent it again");
    assert_eq!(*s.doc().unwrap().wb, *before, "the row is not put in twice");
}

#[test]
fn a_change_the_server_sent_again_is_not_taken_a_second_time() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    s.execute("collab.setBase", json!({"serverSeq": 5})).unwrap();
    let out = s.execute("collab.receive", json!({"op": insert_row(), "serverSeq": 6})).unwrap();
    assert_eq!(out["applied"], json!(true), "the change lands");
    let before = s.doc().unwrap().wb.clone();
    let out = s.execute("collab.receive", json!({"op": insert_row(), "serverSeq": 6})).unwrap();
    assert_eq!(out["duplicate"], json!(true), "the server sent it again");
    assert_eq!(*s.doc().unwrap().wb, *before, "the workbook is the one it was");
}

#[test]
fn a_change_that_skips_one_asks_for_the_whole_file_again() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    s.execute("collab.setBase", json!({"serverSeq": 5})).unwrap();
    let before = s.doc().unwrap().wb.clone();
    let err = s.execute("collab.receive", json!({"op": insert_row(), "serverSeq": 7})).unwrap_err();
    assert!(err.to_string().contains("resync_needed"), "the error says what is needed: {err}");
    assert_eq!(*s.doc().unwrap().wb, *before, "the workbook is the one it was");
    assert!(s.needs_resync(), "the session cannot follow the other machines any more");
    assert_eq!(s.resync_reason(), Some("gap"), "the reason says why");
}

#[test]
fn the_changes_the_server_sends_in_order_land_one_by_one() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    s.execute("collab.setBase", json!({"serverSeq": 5})).unwrap();
    let out = s.execute("collab.receive", json!({"op": insert_row(), "serverSeq": 6})).unwrap();
    assert_eq!(out["applied"], json!(true), "the change lands");
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["lastServerSeq"], json!(6), "the number the server gave is remembered");
    assert_eq!(status["needsResync"], json!(false), "and the session is not behind");
}

#[test]
fn a_change_without_a_number_is_taken_as_it_was() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    // A host that does not number the changes it sends still works.
    let out = s.execute("collab.receive", json!({"op": insert_row()})).unwrap();
    assert_eq!(out["applied"], json!(true), "the change lands");
    let status = s.execute("collab.status", json!({})).unwrap();
    assert!(status["lastServerSeq"].is_null(), "there is no number to remember");
}

/// The last change this machine made — the one the server answers.
fn own_op(ops: &Ops) -> OpRecord {
    ops.lock().unwrap_or_else(|e| e.into_inner()).last().expect("the machine made a change").clone()
}

#[test]
fn an_answer_that_carries_the_servers_number_moves_the_mark() {
    let mut s = s();
    let (ops, _warnings) = recorder(&mut s);
    // The number the server gave the last change it sent, right after this session joined.
    s.execute("collab.setBase", json!({"serverSeq": 0})).unwrap();
    s.execute("cell.set", json!({"cell": "A1", "input": "one"})).unwrap();
    let op = own_op(&ops);
    // The server confirms the change of this machine, with the number it gave it.
    s.execute("collab.ack", json!({"seq": op.seq, "serverSeq": 1})).unwrap();
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["lastServerSeq"], json!(1), "the mark moves on with the answer");
    // The change that comes next is the one after it: no gap.
    let out = s.execute("collab.receive", json!({"op": insert_row(), "serverSeq": 2})).unwrap();
    assert_eq!(out["applied"], json!(true), "the change lands");
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["needsResync"], json!(false), "the session is not behind");
}

#[test]
fn an_answer_that_skips_a_number_needs_the_whole_file_again() {
    let mut s = s();
    let (ops, _warnings) = recorder(&mut s);
    s.execute("collab.setBase", json!({"serverSeq": 0})).unwrap();
    s.execute("cell.set", json!({"cell": "A1", "input": "one"})).unwrap();
    let op = own_op(&ops);
    // The number skips one: this session missed a change of the server.
    let err = s.execute("collab.ack", json!({"seq": op.seq, "serverSeq": 3})).unwrap_err();
    assert!(err.to_string().contains("resync_needed"), "the error says what is needed: {err}");
    assert!(s.needs_resync(), "the session cannot follow the other machines any more");
    assert_eq!(s.resync_reason(), Some("gap"), "the reason says why");
    assert_eq!(pending(&mut s), 1, "the change of this machine still waits: the file has it");
}

#[test]
fn an_answer_with_a_number_the_server_sent_again_is_not_an_error() {
    let mut s = s();
    let (ops, _warnings) = recorder(&mut s);
    s.execute("collab.setBase", json!({"serverSeq": 5})).unwrap();
    s.execute("cell.set", json!({"cell": "A1", "input": "one"})).unwrap();
    let op = own_op(&ops);
    // A number this session already has is one the server sent again: not an error.
    s.execute("collab.ack", json!({"seq": op.seq, "serverSeq": 4})).unwrap();
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["lastServerSeq"], json!(5), "the mark does not go back");
    assert_eq!(status["needsResync"], json!(false), "the session is not behind");
    assert_eq!(pending(&mut s), 0, "the change of this machine is confirmed");
}

#[test]
fn an_answer_without_a_number_leaves_the_mark_where_it_was() {
    let mut s = s();
    let (ops, _warnings) = recorder(&mut s);
    s.execute("collab.setBase", json!({"serverSeq": 5})).unwrap();
    s.execute("cell.set", json!({"cell": "A1", "input": "one"})).unwrap();
    let op = own_op(&ops);
    // A host that does not number the changes it sends still works.
    s.execute("collab.ack", json!({"seq": op.seq})).unwrap();
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["lastServerSeq"], json!(5), "the mark stays where it was");
    assert_eq!(pending(&mut s), 0, "the change of this machine is confirmed");
}

#[test]
fn an_answer_still_confirms_a_change_while_the_session_is_read_only() {
    let mut s = s();
    let (_ops, _warnings) = recorder(&mut s);
    s.execute("cell.set", json!({"cell": "A1", "input": "mine"})).unwrap();
    // The mode turns on between the change and its answer: the mode stops the person looking
    // at the sheet, not the collaboration — the replay onto the confirmed workbook still runs.
    s.execute("collab.setReadOnly", json!({"on": true})).unwrap();
    s.execute("collab.ack", json!({"seq": 1})).unwrap();
    assert!(!s.needs_resync(), "the replay is not refused: the session is not behind");
    // The next change from another machine starts from the confirmed workbook: mine is in it.
    let out = s
        .execute("collab.receive", json!({"op": {"id": "cell.set", "params": {"cell": "B1", "input": "theirs"}}, "serverSeq": 5}))
        .unwrap();
    assert_eq!(out["applied"], json!(true), "a change of another machine still lands while read-only");
    assert_eq!(value(&mut s, "A1"), "mine", "my change is part of the confirmed workbook");
    assert_eq!(value(&mut s, "B1"), "theirs");
}

#[test]
fn an_answer_for_a_change_that_cannot_go_into_the_confirmed_workbook_needs_the_whole_file() {
    let mut s = s();
    let (ops, warnings) = recorder(&mut s);
    s.execute("cell.set", json!({"cell": "A1", "input": "one"})).unwrap();
    let op = own_op(&ops);
    // The workbook closes before the answer arrives: the confirmed workbook is gone, and the
    // change cannot be put on it. (The sink goes with the closing: the closed workbook sends
    // nothing.)
    s.set_op_sink(None);
    s.execute("file.close", json!({"force": true})).unwrap();
    s.execute("collab.ack", json!({"seq": op.seq})).unwrap();
    assert!(s.needs_resync(), "the change leaving the waiting list quietly would leave the two apart");
    assert_eq!(s.resync_reason(), Some("confirm_failed"), "the reason says why");
    let warnings = warnings.lock().unwrap_or_else(|e| e.into_inner());
    assert!(
        warnings.iter().any(|w| w.reason.contains("could not be applied")),
        "the host is told: {warnings:?}"
    );
}

/// The first change this machine made — an answer may name it while another workbook is on
/// the screen.
fn first_own_op(ops: &Ops) -> OpRecord {
    ops.lock().unwrap_or_else(|e| e.into_inner()).first().expect("the machine made a change").clone()
}

#[test]
fn an_answer_notes_the_server_number_on_the_workbook_the_change_was_made_in() {
    let mut s = s();
    let (ops, _warnings) = recorder(&mut s);
    s.execute("collab.setBase", json!({"serverSeq": 0})).unwrap();
    s.execute("cell.set", json!({"cell": "A1", "input": "first"})).unwrap();
    let first = first_own_op(&ops);
    // Another workbook becomes the one on the screen, with its own number.
    s.new_workbook();
    s.execute("collab.setBase", json!({"serverSeq": 10})).unwrap();
    // The answer for the first workbook's change arrives while the second one is on the
    // screen: the check and the mark belong to the workbook the change was made in.
    s.execute("collab.ack", json!({"seq": first.seq, "serverSeq": 1})).unwrap();
    assert!(!s.needs_resync(), "1 is the next number of the first workbook: no gap");
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["lastServerSeq"], json!(10), "the workbook on the screen keeps its own mark");
    s.set_active(0);
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["lastServerSeq"], json!(1), "the mark moved on for the workbook the change was made in");
}

#[test]
fn an_answer_whose_number_skips_one_for_its_own_workbook_needs_the_whole_file() {
    let mut s = s();
    let (ops, _warnings) = recorder(&mut s);
    s.execute("collab.setBase", json!({"serverSeq": 0})).unwrap();
    s.execute("cell.set", json!({"cell": "A1", "input": "first"})).unwrap();
    let first = first_own_op(&ops);
    s.new_workbook();
    s.execute("collab.setBase", json!({"serverSeq": 10})).unwrap();
    // 5 skips the first workbook's mark (0): a gap for THAT workbook — even though the
    // workbook on the screen has number 10.
    let err = s.execute("collab.ack", json!({"seq": first.seq, "serverSeq": 5})).unwrap_err();
    assert!(err.to_string().contains("resync_needed"), "the error says what is needed: {err}");
    assert_eq!(s.resync_reason(), Some("gap"), "the reason says why");
    // The change stays waiting in the workbook it was made in.
    s.set_active(0);
    assert_eq!(pending(&mut s), 1, "the change of this machine still waits: the file has it");
    // And the workbook on the screen keeps its own mark.
    s.set_active(1);
    let status = s.execute("collab.status", json!({})).unwrap();
    assert_eq!(status["lastServerSeq"], json!(10), "the second workbook's mark is untouched");
}

#[test]
fn a_change_that_could_not_be_sent_needs_the_whole_file_again() {
    let mut s = s();
    let (_ops, warnings) = recorder(&mut s);
    // A sink that cannot send the change: the page that frames the app is gone.
    let sink: OpSink = Box::new(|_op| Err("the page is gone".to_string()));
    s.set_op_sink(Some(sink));
    s.execute("cell.set", json!({"cell": "A1", "input": "one"})).unwrap();
    assert!(s.needs_resync(), "the session cannot follow the other machines any more");
    assert_eq!(s.resync_reason(), Some("send_failed"), "the reason says why");
    let warnings = warnings.lock().unwrap_or_else(|e| e.into_inner());
    assert!(!warnings.is_empty(), "the host is told");
    assert!(warnings[0].reason.contains("resync_needed"), "the reason says why: {}", warnings[0].reason);
    // The change that did not go out is not waiting for an answer that will never come.
    assert_eq!(pending(&mut s), 0, "the change is not waiting for an answer");
}

#[test]
fn the_changes_of_two_workbooks_wait_on_their_own() {
    let mut s = s();
    let (ops, _warnings) = recorder(&mut s);
    // A change in the first workbook.
    s.execute("cell.set", json!({"cell": "A1", "input": "first"})).unwrap();
    let first = ops.lock().unwrap_or_else(|e| e.into_inner()).last().unwrap().clone();
    // Another workbook, and a change in it.
    s.new_workbook();
    s.execute("cell.set", json!({"cell": "A1", "input": "second"})).unwrap();
    let second = ops.lock().unwrap_or_else(|e| e.into_inner()).last().unwrap().clone();
    // Back to the first workbook: its change is still waiting there.
    s.set_active(0);
    assert_eq!(pending(&mut s), 1, "the first workbook's change waits");
    // The answer for that change is about the workbook it was made in.
    s.execute("collab.ack", json!({"seq": first.seq})).unwrap();
    assert_eq!(pending(&mut s), 0, "the first workbook's change is confirmed");
    // The change of the second workbook is still waiting there.
    s.set_active(1);
    assert_eq!(pending(&mut s), 1, "the second workbook's change still waits");
    s.execute("collab.ack", json!({"seq": second.seq})).unwrap();
    assert_eq!(pending(&mut s), 0, "and it is confirmed too");
}
