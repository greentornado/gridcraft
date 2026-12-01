//! The paste, the move and the flash fill in the collaboration: what a session sends about
//! them, and what the other machine makes of them.
//!
//! A paste, a move and a flash fill are carried by the state they leave behind: the other
//! machine has no clipboard to read and no pattern to guess, so the sender writes the cells out
//! as they stand after the change (`range.writeCells`). A cut empties the place the cells came
//! from, so it sends that emptying as well, before the cells land.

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

/// A sheet with three rows of three numbers in it.
fn numbers(s: &mut Session) {
    s.execute("range.setValues", json!({"range": "A1", "values": [[1, 2, 3], [4, 5, 6], [7, 8, 9]]})).unwrap();
}

#[test]
fn a_paste_of_three_by_three_values_sends_one_op_and_the_other_machine_pastes_the_same() {
    let mut a = s();
    numbers(&mut a);
    let mut b = s();
    numbers(&mut b);
    a.execute("edit.copy", json!({"range": "A1:C3"})).unwrap();
    let (ops, warnings) = recorder(&mut a);
    a.execute("selection.set", json!({"range": "E1"})).unwrap();
    a.execute("edit.paste", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1, "one command, one op");
    assert_eq!(ops[0].id, "range.writeCells", "the cells are written out, not the paste");
    assert_eq!(ops[0].params["range"], json!("E1:G3"), "the area the paste wrote");
    assert_eq!(ops[0].params["sheet"], json!("Sheet1"));
    assert_eq!(ops[0].sheet, "Sheet1");
    assert_eq!(
        ops[0].params["cells"],
        json!([[{"value": 1.0, "style": {}}, {"value": 2.0, "style": {}}, {"value": 3.0, "style": {}}],
                [{"value": 4.0, "style": {}}, {"value": 5.0, "style": {}}, {"value": 6.0, "style": {}}],
                [{"value": 7.0, "style": {}}, {"value": 8.0, "style": {}}, {"value": 9.0, "style": {}}]]),
        "the cells as they stand after the paste"
    );
    assert!(warnings_of(&warnings).is_empty(), "a paste the other machine can make is not a warning");

    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    assert_eq!(v(&b, "E1"), Value::number(1.0));
    assert_eq!(v(&b, "G3"), Value::number(9.0));
    assert_eq!(a.doc().unwrap().wb, b.doc().unwrap().wb, "the two workbooks are the same");
}

#[test]
fn a_paste_of_a_relative_formula_writes_it_adjusted_for_the_cell_it_lands_in() {
    let mut a = s();
    a.execute("cell.set", json!({"cell": "A1", "input": "10"})).unwrap();
    a.execute("cell.set", json!({"cell": "A2", "input": "20"})).unwrap();
    a.execute("cell.set", json!({"cell": "B1", "input": "=A1*2"})).unwrap();
    a.execute("edit.copy", json!({"range": "B1"})).unwrap();
    let (ops, _) = recorder(&mut a);
    a.execute("selection.set", json!({"range": "B2"})).unwrap();
    a.execute("edit.paste", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1);
    assert_eq!(
        ops[0].params["cells"],
        json!([[{"input": "=A2*2", "style": {}}]]),
        "the formula is written as it stands in the cell it landed in"
    );
    assert_eq!(v(&a, "B2"), Value::number(40.0), "the formula reads the cell above it");
}

#[test]
fn a_cut_and_paste_empties_the_place_the_cells_came_from_on_the_other_machine() {
    let mut a = s();
    numbers(&mut a);
    let mut b = s();
    numbers(&mut b);
    a.execute("edit.cut", json!({"range": "A1:C3"})).unwrap();
    let (ops, _) = recorder(&mut a);
    a.execute("selection.set", json!({"range": "E1"})).unwrap();
    a.execute("edit.paste", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 2, "the place the cells came from is emptied, then the cells land");
    assert_eq!(ops[0].params["range"], json!("A1:C3"), "the place the cells came from");
    assert_eq!(ops[0].params["cells"], json!([[null, null, null], [null, null, null], [null, null, null]]));
    assert_eq!(ops[1].params["range"], json!("E1:G3"), "where the cells land");

    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    assert_eq!(v(&b, "A1"), Value::Empty, "the place the cells came from is empty there too");
    assert_eq!(v(&b, "C3"), Value::Empty);
    assert_eq!(v(&b, "E1"), Value::number(1.0), "and the cells landed");
    assert_eq!(a.doc().unwrap().wb, b.doc().unwrap().wb, "the two workbooks are the same");
}

#[test]
fn a_move_of_cells_carries_both_the_move_and_the_place_it_came_from() {
    let mut a = s();
    numbers(&mut a);
    let mut b = s();
    numbers(&mut b);
    let (ops, _) = recorder(&mut a);
    a.execute("range.move", json!({"range": "A1:C3", "to": "E1"})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 2, "the place the cells came from is emptied, then the cells land");
    assert_eq!(ops[0].params["range"], json!("A1:C3"));
    assert_eq!(ops[1].params["range"], json!("E1:G3"));
    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    assert_eq!(v(&b, "A1"), Value::Empty, "the cells left their place");
    assert_eq!(v(&b, "E1"), Value::number(1.0), "and landed in the new one");
    assert_eq!(a.doc().unwrap().wb, b.doc().unwrap().wb, "the two workbooks are the same");
}

#[test]
fn a_flash_fill_gives_the_other_machine_the_same_cells() {
    let rows = json!([["John Smith", "Smith"], ["Ada Lovelace", "Lovelace"], ["Alan Turing", null]]);
    let mut a = s();
    a.execute("range.setValues", json!({"range": "A1", "values": rows})).unwrap();
    let mut b = s();
    b.execute("range.setValues", json!({"range": "A1", "values": rows})).unwrap();
    a.execute("selection.set", json!({"range": "B2:B3"})).unwrap();
    let (ops, _) = recorder(&mut a);
    a.execute("edit.flashFill", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1, "one command, one op");
    assert_eq!(ops[0].id, "range.writeCells");
    assert_eq!(ops[0].params["range"], json!("B3"), "the cells the fill put values in");
    assert_eq!(ops[0].params["cells"], json!([[{"value": "Turing", "style": {}}]]));
    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    assert_eq!(v(&b, "B3"), Value::text("Turing"), "the other machine fills the same cell");
    assert_eq!(a.doc().unwrap().wb, b.doc().unwrap().wb, "the two workbooks are the same");
}

#[test]
fn a_paste_over_a_formula_replaces_it_on_the_other_machine_too() {
    let mut a = s();
    a.execute("cell.set", json!({"cell": "A1", "input": "7"})).unwrap();
    a.execute("cell.set", json!({"cell": "B1", "input": "=A1*2"})).unwrap();
    a.execute("edit.copy", json!({"range": "A1"})).unwrap();
    let (ops, _) = recorder(&mut a);
    a.execute("selection.set", json!({"range": "B1"})).unwrap();
    a.execute("edit.paste", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].params["cells"], json!([[{"value": 7.0, "style": {}}]]), "the value, not the formula");
    let mut b = s();
    b.execute("cell.set", json!({"cell": "A1", "input": "7"})).unwrap();
    b.execute("cell.set", json!({"cell": "B1", "input": "=A1*2"})).unwrap();
    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    assert_eq!(v(&b, "B1"), Value::number(7.0), "the formula is gone there too");
    let cell = b.doc().unwrap().wb.active().unwrap().cell(gridcraft_core::CellRef::parse("B1").unwrap()).cloned();
    assert!(cell.unwrap().formula.is_none(), "the formula is not there any more");
}

#[test]
fn a_cell_written_as_null_is_cleared() {
    let mut s = s();
    s.execute("cell.set", json!({"cell": "A1", "input": "x"})).unwrap();
    s.execute("range.writeCells", json!({"range": "A1", "cells": [[null]]})).unwrap();
    assert_eq!(v(&s, "A1"), Value::Empty, "the cell is cleared");
    assert!(s.doc().unwrap().wb.active().unwrap().cell(gridcraft_core::CellRef::parse("A1").unwrap()).is_none());
}

#[test]
fn a_block_of_cells_that_does_not_fit_its_range_is_refused() {
    let mut s = s();
    let err = s.execute("range.writeCells", json!({"range": "A1:B2", "cells": [[{"value": 1.0}, {"value": 2.0}, {"value": 3.0}]]}));
    assert!(err.is_err(), "three cells do not fit two columns");
    let err = s.execute("range.writeCells", json!({"range": "A1:B2", "cells": [[5]]}));
    assert!(err.is_err(), "a cell must be an object or null");
    let err = s.execute("range.writeCells", json!({"range": "A1"}));
    assert!(err.is_err(), "the cells are missing");
}

#[test]
fn a_paste_of_text_from_the_system_clipboard_is_carried_too() {
    let mut a = s();
    let (ops, warnings) = recorder(&mut a);
    a.execute("edit.paste", json!({"at": "A1", "text": "one\ttwo\nthree\tfour\n"})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1, "one command, one op");
    assert_eq!(ops[0].id, "range.writeCells");
    assert_eq!(ops[0].params["range"], json!("A1:B2"), "the cells the text filled");
    assert_eq!(
        ops[0].params["cells"],
        json!([[{"value": "one", "style": {}}, {"value": "two", "style": {}}],
                [{"value": "three", "style": {}}, {"value": "four", "style": {}}]])
    );
    assert!(warnings_of(&warnings).is_empty());
    let mut b = s();
    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    assert_eq!(v(&b, "A1"), Value::text("one"));
    assert_eq!(v(&b, "B2"), Value::text("four"));
    assert_eq!(a.doc().unwrap().wb, b.doc().unwrap().wb, "the two workbooks are the same");
}

#[test]
fn a_paste_onto_another_sheet_is_carried_onto_that_sheet() {
    let mut a = s();
    a.execute("home.insertSheet", json!({"name": "Other"})).unwrap();
    a.execute("sheet.activate", json!({"sheet": "Sheet1"})).unwrap();
    a.execute("range.setValues", json!({"range": "Sheet1!A1", "values": [[1, 2]]})).unwrap();
    a.execute("edit.copy", json!({"range": "A1:B1"})).unwrap();
    let (ops, _) = recorder(&mut a);
    a.execute("edit.pasteSpecial", json!({"what": "all", "at": "A1", "sheet": "Other"})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].sheet, "Other", "the sheet the paste wrote on");
    assert_eq!(ops[0].params["sheet"], json!("Other"));
    assert_eq!(ops[0].params["range"], json!("A1:B1"));
    let mut b = s();
    b.execute("home.insertSheet", json!({"name": "Other"})).unwrap();
    b.execute("sheet.activate", json!({"sheet": "Sheet1"})).unwrap();
    b.execute("range.setValues", json!({"range": "Sheet1!A1", "values": [[1, 2]]})).unwrap();
    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    let other = b.doc().unwrap().wb.sheet_index("Other").unwrap();
    assert_eq!(b.doc().unwrap().wb.sheets[other].value(gridcraft_core::CellRef::parse("B1").unwrap()), Value::number(2.0));
}

#[test]
fn a_paste_that_is_refused_sends_no_op() {
    let mut s = s();
    s.execute("edit.copy", json!({"range": "A1"})).unwrap();
    s.set_read_only(true);
    let (ops, warnings) = recorder(&mut s);
    assert!(s.execute("edit.paste", json!({})).is_err(), "a read-only session refuses the paste");
    assert!(ops_of(&ops).is_empty(), "a paste that changed nothing is nothing to send");
    assert!(warnings_of(&warnings).is_empty());
}

#[test]
fn a_paste_that_fails_sends_no_op() {
    let mut s = s();
    let (ops, warnings) = recorder(&mut s);
    assert!(s.execute("edit.paste", json!({})).is_err(), "there is nothing to paste");
    assert!(ops_of(&ops).is_empty(), "a command that failed changed nothing");
    assert!(warnings_of(&warnings).is_empty(), "and nothing to warn about");
}

#[test]
fn a_paste_that_does_not_fit_on_the_sheet_is_refused_as_it_is_and_sends_no_op() {
    let mut s = s();
    numbers(&mut s);
    s.execute("edit.copy", json!({"range": "A1:A3"})).unwrap();
    let (ops, _) = recorder(&mut s);
    let err = s.execute("edit.paste", json!({"at": "A1048576"}));
    assert!(err.is_err(), "the copied cells do not fit on the sheet");
    assert!(ops_of(&ops).is_empty(), "the paste changed nothing, so there is nothing to send");
}

#[test]
fn a_paste_of_a_format_the_collaboration_does_not_carry_is_a_warning() {
    let mut s = s();
    s.execute("range.setValues", json!({"range": "A1", "values": [[1]]})).unwrap();
    s.execute("home.borders", json!({"range": "A1", "preset": "all"})).unwrap();
    s.execute("edit.copy", json!({"range": "A1"})).unwrap();
    let (ops, warnings) = recorder(&mut s);
    s.execute("selection.set", json!({"range": "C1"})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert!(ops_of(&ops).is_empty(), "the format cannot be carried, so the paste is not");
    let warnings = warnings_of(&warnings);
    assert_eq!(warnings.len(), 1, "the other machines are told");
    assert_eq!(warnings[0].id, "edit.paste");
    assert!(warnings[0].reason.contains("whole file"), "{}", warnings[0].reason);
}
