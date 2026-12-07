//! The fill commands in the collaboration: what a session sends about a fill, and what the
//! other machine makes of it.
//!
//! A fill is carried when the other machine can make the same one: the op names the cells it
//! fills, the cells it comes from and the way it runs. A fill that leaves the rows a filter
//! hides as they are, or that adjusts its formulas from the cell that was active here, is not
//! carried: the other machine would fill other cells.

use std::sync::{Arc, Mutex, MutexGuard};

use gridcraft_core::{CellRef, Value};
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

/// The text a cell shows.
fn shown(s: &Session, at: &str) -> String {
    let d = s.doc().unwrap();
    crate::display::cell_text(&d.wb, d.wb.active().unwrap(), CellRef::parse(at).unwrap())
}

/// A sheet with a filter that hides a row, and the selection on the data.
fn filtered_sheet() -> Session {
    let mut s = s();
    let rows = [["Name", "Status"], ["John", "Active"], ["Mary", "Inactive"]];
    s.execute("range.setValues", json!({"range": "A1", "values": rows})).unwrap();
    s.execute("selection.set", json!({"cell": "A1"})).unwrap();
    s.execute("data.filter", json!({})).unwrap();
    s.execute("data.filterBy", json!({"column": "B", "values": ["Active"]})).unwrap();
    s
}

#[test]
fn a_fill_down_sends_the_area_it_filled() {
    let mut s = s();
    s.execute("range.setValues", json!({"range": "A1", "values": [[1], [2], [3]]})).unwrap();
    s.execute("selection.set", json!({"range": "A1:A3"})).unwrap();
    let (ops, warnings) = recorder(&mut s);
    s.execute("edit.fillDown", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1, "one command, one op");
    assert_eq!(ops[0].id, "edit.fillDown");
    assert_eq!(ops[0].params["range"], json!("A1:A3"), "the area it filled");
    assert_eq!(ops[0].params["sheet"], json!("Sheet1"));
    assert_eq!(ops[0].sheet, "Sheet1");
    assert!(warnings_of(&warnings).is_empty(), "a fill the other machine can make is not a warning");
    assert_eq!(v(&s, "A3"), Value::number(1.0), "the fill happened here");
}

#[test]
fn a_fill_of_several_areas_fills_the_first_one() {
    let mut s = s();
    s.execute("range.setValues", json!({"range": "A1", "values": [[1], [2], [3]]})).unwrap();
    s.execute("selection.set", json!({"range": "A1:A3,C1:C3"})).unwrap();
    let (ops, _) = recorder(&mut s);
    s.execute("edit.fillDown", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].params["range"], json!("A1:A3"), "the fill works on the first area only");
    assert_eq!(v(&s, "A2"), Value::number(1.0), "the first area is filled");
    assert_eq!(v(&s, "C2"), Value::Empty, "the other area is left as it is");
}

#[test]
fn a_fill_names_the_sheet_it_filled() {
    let mut s = s();
    s.execute("home.insertSheet", json!({"name": "Data"})).unwrap();
    s.execute("range.setValues", json!({"range": "Data!A1", "values": [[1], [2], [3]]})).unwrap();
    s.execute("selection.set", json!({"sheet": "Data", "range": "A1:A3"})).unwrap();
    let (ops, _) = recorder(&mut s);
    s.execute("edit.fillDown", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].sheet, "Data", "the sheet it worked on");
    assert_eq!(ops[0].params["sheet"], json!("Data"), "and the parameters name it too");
    assert_eq!(ops[0].params["range"], json!("A1:A3"));
}

#[test]
fn a_fill_that_leaves_the_rows_the_filter_hides_alone_is_not_carried() {
    let mut s = filtered_sheet();
    s.execute("selection.set", json!({"range": "A1:B3"})).unwrap();
    let (ops, warnings) = recorder(&mut s);
    s.execute("edit.fillDown", json!({})).unwrap();
    assert!(ops_of(&ops).is_empty(), "the fill is not carried");
    let warnings = warnings_of(&warnings);
    assert_eq!(warnings.len(), 1, "the other machines are told");
    assert_eq!(warnings[0].id, "edit.fillDown");
    assert!(warnings[0].reason.contains("filter"), "{}", warnings[0].reason);
    assert_eq!(v(&s, "A2"), Value::text("Name"), "the row the filter shows is filled");
    assert_eq!(v(&s, "A3"), Value::text("Mary"), "the row the filter hides is left as it is");
}

#[test]
fn a_fill_away_from_the_rows_the_filter_hides_is_carried() {
    let mut s = filtered_sheet();
    s.execute("selection.set", json!({"range": "A1:B2"})).unwrap();
    let (ops, warnings) = recorder(&mut s);
    s.execute("edit.fillDown", json!({})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1, "the fill touches no hidden row");
    assert_eq!(ops[0].params["range"], json!("A1:B2"));
    assert!(warnings_of(&warnings).is_empty());
}

#[test]
fn a_fill_with_a_relative_formula_is_not_carried() {
    let mut s = s();
    s.execute("selection.set", json!({"range": "B2:C3", "active": "B2"})).unwrap();
    let (ops, warnings) = recorder(&mut s);
    s.execute("range.fill", json!({"input": "=A1"})).unwrap();
    assert!(ops_of(&ops).is_empty(), "the formulas are adjusted from the cell that was active here");
    let warnings = warnings_of(&warnings);
    assert_eq!(warnings.len(), 1, "the other machines are told");
    assert_eq!(warnings[0].id, "range.fill");
    assert!(warnings[0].reason.contains("active"), "{}", warnings[0].reason);
}

#[test]
fn a_fill_with_a_value_is_carried() {
    let mut s = s();
    s.execute("selection.set", json!({"range": "B2:C3"})).unwrap();
    let (ops, warnings) = recorder(&mut s);
    s.execute("range.fill", json!({"input": "hello"})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].id, "range.fill");
    assert_eq!(ops[0].params["range"], json!("B2:C3"), "the areas it filled");
    assert_eq!(ops[0].params["input"], json!("hello"), "the input it typed");
    assert_eq!(ops[0].params["origin"], json!("B2"), "the cell the input was typed in");
    assert!(warnings_of(&warnings).is_empty());
}

#[test]
fn a_refused_fill_sends_no_op() {
    let mut s = s();
    s.execute("range.setValues", json!({"range": "A1", "values": [[1], [2]]})).unwrap();
    let (ops, warnings) = recorder(&mut s);
    assert!(
        s.execute("edit.autoFill", json!({"source": "A2:A3", "target": "A1:A5"})).is_err(),
        "the target does not hold the source in a corner"
    );
    assert!(ops_of(&ops).is_empty(), "a fill that changed nothing is nothing to send");
    assert!(warnings_of(&warnings).is_empty(), "and nothing to warn about");
}

#[test]
fn a_flash_fill_is_carried_as_the_cells_it_filled() {
    let mut s = s();
    let rows = json!([["John Smith", "Smith"], ["Ada Lovelace", "Lovelace"], ["Alan Turing", null]]);
    s.execute("range.setValues", json!({"range": "A1", "values": rows})).unwrap();
    s.execute("selection.set", json!({"range": "B2:B3"})).unwrap();
    let (ops, warnings) = recorder(&mut s);
    let r = s.execute("edit.flashFill", json!({})).unwrap();
    assert_eq!(r["filled"], json!(1), "the pattern was found");
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1, "the cells the fill put values in are sent");
    assert_eq!(ops[0].id, "range.writeCells", "the pattern is not sent, the cells it filled are");
    assert_eq!(ops[0].params["range"], json!("B3"));
    assert!(warnings_of(&warnings).is_empty(), "a fill the other machine can make is not a warning");
}

#[test]
fn a_date_series_fills_the_same_dates_on_the_other_machine() {
    let mut a = s();
    a.execute("range.setValues", json!({"range": "A1", "values": [["2024-01-15"], ["2024-01-16"]]})).unwrap();
    a.execute("selection.set", json!({"range": "A1:A3"})).unwrap();
    let (ops, _) = recorder(&mut a);
    a.execute("edit.autoFill", json!({"source": "A1:A2", "target": "A1:A3"})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].id, "edit.autoFill");
    assert_eq!(ops[0].params["source"], json!("A1:A2"), "the cells it continues");
    assert_eq!(ops[0].params["target"], json!("A1:A3"), "the cells it fills");
    assert_eq!(ops[0].params["mode"], json!("series"));
    assert!(shown(&a, "A3").contains("2024"), "the date continues: {}", shown(&a, "A3"));

    let mut b = s();
    b.execute("range.setValues", json!({"range": "A1", "values": [["2024-01-15"], ["2024-01-16"]]})).unwrap();
    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    assert_eq!(shown(&a, "A3"), shown(&b, "A3"), "the other machine fills the same dates");
}

#[test]
fn the_two_sessions_come_out_with_the_same_workbook() {
    let mut a = s();
    a.execute("range.setValues", json!({"range": "A1", "values": [["Date", "Count"], ["2024-01-15", 1], ["2024-01-16", 2]]})).unwrap();
    let (ops, _) = recorder(&mut a);
    // The dates continue, the counts are filled down, and a series runs beside them.
    a.execute("selection.set", json!({"range": "A2:A4"})).unwrap();
    a.execute("edit.autoFill", json!({"source": "A2:A3", "target": "A2:A4"})).unwrap();
    a.execute("selection.set", json!({"range": "B2:B4"})).unwrap();
    a.execute("edit.fillDown", json!({})).unwrap();
    a.execute("cell.set", json!({"cell": "C2", "input": "10"})).unwrap();
    a.execute("selection.set", json!({"range": "C2:C4"})).unwrap();
    a.execute("edit.fillSeries", json!({"range": "C2:C4", "type": "linear", "step": 5})).unwrap();
    let ops = ops_of(&ops);
    assert_eq!(ops.len(), 4, "one op per change");

    let mut b = s();
    b.execute("range.setValues", json!({"range": "A1", "values": [["Date", "Count"], ["2024-01-15", 1], ["2024-01-16", 2]]})).unwrap();
    for op in ops.iter() {
        b.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
    }
    assert_eq!(a.doc().unwrap().wb, b.doc().unwrap().wb, "the two workbooks are the same");
    assert_eq!(shown(&a, "A4"), shown(&b, "A4"));
    assert_eq!(v(&a, "B4"), Value::number(1.0), "the count is filled down");
    assert_eq!(v(&a, "C4"), Value::number(20.0), "the series runs beside it");
}
