//! The pending change, moved onto the sheet another machine has changed.

use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value as Json, json};

use super::s;
use crate::op_transform::{Transformed, transform_op};
use crate::{OpRecord, OpSink, Session};

/// The ops a session has sent.
type Ops = Arc<Mutex<Vec<OpRecord>>>;

/// A session that keeps every op it makes.
fn recorder(s: &mut Session) -> Ops {
    let ops: Ops = Arc::new(Mutex::new(Vec::new()));
    let sink: OpSink = {
        let ops = ops.clone();
        Box::new(move |op| {
            ops.lock().unwrap_or_else(|e| e.into_inner()).push(op);
            Ok(())
        })
    };
    s.set_op_sink(Some(sink));
    ops
}

/// The ops a session has sent.
fn ops_of(ops: &Ops) -> MutexGuard<'_, Vec<OpRecord>> {
    ops.lock().unwrap_or_else(|e| e.into_inner())
}

/// The op one command made, read from a session that really made it.
fn op_from(s: &mut Session, id: &str, params: Json) -> OpRecord {
    let ops = recorder(s);
    s.execute(id, params).unwrap();
    let mut ops = ops_of(&ops);
    assert!(!ops.is_empty(), "`{id}` sent an op");
    ops.pop().unwrap()
}

/// The op one command made, kept as it is.
fn an_op(id: &str, params: Json) -> OpRecord {
    op_from(&mut s(), id, params)
}

/// The op one command made on a sheet of its own.
///
/// The sheet is added first, so it is the sheet the command works on.
fn op_on(sheet: &str, id: &str, params: Json) -> OpRecord {
    let mut s = s();
    s.execute("home.insertSheet", json!({"name": sheet})).unwrap();
    op_from(&mut s, id, params)
}

/// The op one command made, in a workbook that has a sheet to spare.
///
/// A workbook keeps at least one sheet, so taking one away needs another.
fn op_with_a_spare_sheet(id: &str, params: Json) -> OpRecord {
    let mut s = s();
    s.execute("home.insertSheet", json!({"name": "Spare"})).unwrap();
    op_from(&mut s, id, params)
}

/// What a pending op became: the op itself.
fn kept(result: Transformed) -> OpRecord {
    match result {
        Transformed::Keep(op) => op,
        Transformed::Drop { reason } => panic!("the change was dropped: {reason}"),
    }
}

/// Why a pending op was dropped.
fn dropped(result: Transformed) -> String {
    match result {
        Transformed::Keep(op) => panic!("the change was kept: {op:?}"),
        Transformed::Drop { reason } => reason,
    }
}

/// The cell a change writes on, read from the op it became.
fn cell_of(op: &OpRecord) -> String {
    op.params["cell"].as_str().unwrap_or_default().to_string()
}

/// The range a change works on, read from the op it became.
fn range_of(op: &OpRecord) -> String {
    op.params["range"].as_str().unwrap_or_default().to_string()
}

/// The rows or columns a change works on, read from the op it became.
fn band_of(op: &OpRecord, key: &str) -> String {
    op.params[key].as_str().unwrap_or_default().to_string()
}

/// Applies an op to a workbook, the way another machine's change lands.
fn apply(s: &mut Session, op: &OpRecord) {
    s.execute("collab.apply", json!({"op": op, "origin": "other"})).unwrap();
}

#[test]
fn a_cell_the_other_machine_pushed_down_moves_down() {
    let pending = an_op("cell.set", json!({"cell": "A5", "input": "x"}));
    let remote = an_op("home.insertRows", json!({"rows": "3:3", "count": 2}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(cell_of(&op), "A7", "the two rows the other machine put in came before it");
}

#[test]
fn a_cell_the_other_machine_deleted_is_dropped() {
    let pending = an_op("cell.set", json!({"cell": "A5", "input": "x"}));
    let remote = an_op("home.deleteRows", json!({"rows": "5:5"}));
    let reason = dropped(transform_op(&pending, &remote));
    assert!(reason.contains("deleted"), "the reason says why: {reason}");
}

#[test]
fn a_cell_below_the_deleted_rows_moves_up() {
    let pending = an_op("cell.set", json!({"cell": "A8", "input": "x"}));
    let remote = an_op("home.deleteRows", json!({"rows": "5:6"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(cell_of(&op), "A6", "the two rows that went away took their place with them");
}

#[test]
fn a_range_the_inserted_row_became_part_of_grows() {
    let pending = an_op("home.bold", json!({"range": "A2:B4"}));
    let remote = an_op("home.insertRows", json!({"rows": "3:3", "count": 1}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(range_of(&op), "A2:B5", "the row that came in belongs to the range now");
}

#[test]
fn a_range_that_lost_some_of_its_rows_shrinks() {
    let pending = an_op("home.bold", json!({"range": "A4:B8"}));
    let remote = an_op("home.deleteRows", json!({"rows": "5:6"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(range_of(&op), "A4:B6", "the rows that are left of it are the rows it works on");
}

#[test]
fn a_range_the_deleted_rows_took_whole_of_is_dropped() {
    let pending = an_op("home.bold", json!({"range": "A5:B6"}));
    let remote = an_op("home.deleteRows", json!({"rows": "5:6"}));
    let reason = dropped(transform_op(&pending, &remote));
    assert!(reason.contains("deleted"), "the reason says why: {reason}");
}

#[test]
fn a_cell_the_other_machine_pushed_right_moves_right() {
    let pending = an_op("cell.set", json!({"cell": "C1", "input": "x"}));
    let remote = an_op("home.insertColumns", json!({"cols": "B:B", "count": 1}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(cell_of(&op), "D1", "the column the other machine put in came before it");
}

#[test]
fn a_cell_in_a_deleted_column_is_dropped() {
    let pending = an_op("cell.set", json!({"cell": "B1", "input": "x"}));
    let remote = an_op("home.deleteColumns", json!({"cols": "B:C"}));
    let reason = dropped(transform_op(&pending, &remote));
    assert!(reason.contains("deleted"), "the reason says why: {reason}");
}

#[test]
fn a_cell_below_the_deleted_columns_moves_left() {
    let pending = an_op("cell.set", json!({"cell": "E1", "input": "x"}));
    let remote = an_op("home.deleteColumns", json!({"cols": "B:C"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(cell_of(&op), "C1", "the two columns that went away took their place with them");
}

#[test]
fn a_column_letter_past_z_is_written_again() {
    let pending = an_op("cell.set", json!({"cell": "AA1", "input": "x"}));
    let remote = an_op("home.insertColumns", json!({"cols": "Z:Z", "count": 1}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(cell_of(&op), "AB1", "the column it names is one further right now");
}

#[test]
fn a_band_the_inserted_row_became_part_of_grows() {
    let mut s = s();
    s.execute("selection.set", json!({"range": "A2:C4"})).unwrap();
    let pending = op_from(&mut s, "home.rowHeight", json!({"height": 20}));
    let remote = an_op("home.insertRows", json!({"rows": "3:3", "count": 1}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(band_of(&op, "rows"), "2:5", "the row that came in belongs to the band now");
}

#[test]
fn a_band_that_lost_a_row_shrinks() {
    let mut s = s();
    s.execute("selection.set", json!({"range": "A2:C4"})).unwrap();
    let pending = op_from(&mut s, "home.rowHeight", json!({"height": 20}));
    let remote = an_op("home.deleteRows", json!({"rows": "3:3"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(band_of(&op, "rows"), "2:3", "the row that went away is not a row of the band now");
}

#[test]
fn a_band_of_one_row_moves_with_the_rows_above_it() {
    let pending = an_op("home.deleteRows", json!({"rows": "3"}));
    let remote = an_op("home.insertRows", json!({"rows": "2:2", "count": 1}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(band_of(&op, "rows"), "4:4", "the one row it names moved down by one");
}

#[test]
fn a_band_of_one_column_moves_with_the_columns_before_it() {
    let pending = an_op("home.deleteColumns", json!({"cols": "C"}));
    let remote = an_op("home.insertColumns", json!({"cols": "A:A", "count": 2}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(band_of(&op, "cols"), "E:E", "the two columns the other machine put in came before it");
}

#[test]
fn a_column_band_past_z_is_read_as_it_is_written() {
    let pending = an_op("home.deleteColumns", json!({"cols": "AA:AB"}));
    let remote = an_op("home.insertColumns", json!({"cols": "A:A", "count": 1}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(band_of(&op, "cols"), "AB:AC", "the columns it names moved right by one");
}

#[test]
fn a_pending_insert_moves_with_the_rows_the_other_machine_inserted() {
    let pending = an_op("home.insertRows", json!({"rows": "3:3", "count": 1}));
    let remote = an_op("home.insertRows", json!({"rows": "1:1", "count": 2}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(band_of(&op, "rows"), "5:5", "the two rows the other machine put in came before it");
}

#[test]
fn a_pending_delete_moves_with_the_rows_the_other_machine_deleted() {
    let pending = an_op("home.deleteRows", json!({"rows": "5:6"}));
    let remote = an_op("home.deleteRows", json!({"rows": "2:2"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(band_of(&op, "rows"), "4:5", "the row that went away took its place with them");
}

#[test]
fn a_sheet_the_other_machine_renamed_is_followed() {    let pending = an_op("cell.set", json!({"cell": "A1", "input": "x"}));
    let remote = an_op("sheet.rename", json!({"name": "Sales"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(op.sheet, "Sales", "the sheet has another name now");
    assert_eq!(op.params["sheet"], json!("Sales"), "and the change names it by that name");
}

#[test]
fn a_sheet_with_a_space_in_its_name_is_followed() {
    let pending = op_on("My Sheet", "cell.set", json!({"cell": "A1", "input": "x"}));
    let remote = op_on("My Sheet", "sheet.rename", json!({"name": "Sales"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(op.sheet, "Sales", "the sheet has another name now");
}

#[test]
fn a_sheet_with_a_quote_in_its_name_is_followed() {
    let pending = op_on("Bob's Sheet", "cell.set", json!({"cell": "A1", "input": "x"}));
    let remote = op_on("Bob's Sheet", "sheet.rename", json!({"name": "Sales"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(op.sheet, "Sales", "the sheet has another name now");
}

#[test]
fn a_change_on_a_sheet_the_other_machine_deleted_is_dropped() {
    let pending = an_op("cell.set", json!({"cell": "A1", "input": "x"}));
    let remote = op_with_a_spare_sheet("home.deleteSheet", json!({"sheet": "Sheet1"}));
    let reason = dropped(transform_op(&pending, &remote));
    assert!(reason.contains("deleted"), "the reason says why: {reason}");
}

#[test]
fn a_change_on_another_sheet_is_left_alone() {
    let mut s = s();
    s.execute("home.insertSheet", json!({"name": "Other"})).unwrap();
    let pending = op_from(&mut s, "cell.set", json!({"sheet": "Other", "cell": "A1", "input": "x"}));
    let remote = an_op("home.insertRows", json!({"sheet": "Sheet1", "rows": "3:3", "count": 2}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(cell_of(&op), "A1", "the other machine changed another sheet");
}

#[test]
fn a_change_that_moved_nothing_is_left_alone() {
    let pending = an_op("cell.set", json!({"cell": "A1", "input": "x"}));
    let remote = an_op("cell.set", json!({"cell": "B2", "input": "y"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(cell_of(&op), "A1", "the other machine wrote a cell, and wrote nothing else");
}

#[test]
fn a_change_whose_parameters_cannot_be_read_is_dropped() {
    let mut pending = an_op("cell.set", json!({"cell": "A1", "input": "x"}));
    pending.params["cell"] = json!("not a cell");
    let remote = an_op("home.insertRows", json!({"rows": "3:3", "count": 2}));
    let reason = dropped(transform_op(&pending, &remote));
    assert!(!reason.is_empty(), "the reason says why: {reason}");
}

#[test]
fn a_change_the_other_machine_could_not_describe_is_dropped() {
    let pending = an_op("cell.set", json!({"cell": "A1", "input": "x"}));
    let mut remote = an_op("home.insertRows", json!({"rows": "3:3", "count": 2}));
    remote.params["rows"] = json!("not a band");
    let reason = dropped(transform_op(&pending, &remote));
    assert!(!reason.is_empty(), "the reason says why: {reason}");
}

#[test]
fn a_block_of_cells_the_other_machine_pushed_down_moves_down() {
    let pending = an_op(
        "range.writeCells",
        json!({"range": "A5:B6", "cells": [[{"value": 1.0}, {"value": 2.0}], [{"value": 3.0}, {"value": 4.0}]]}),
    );
    let remote = an_op("home.insertRows", json!({"rows": "3:3", "count": 2}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(range_of(&op), "A7:B8", "the two rows the other machine put in came before it");
    assert_eq!(
        op.params["cells"],
        json!([[{"value": 1.0}, {"value": 2.0}], [{"value": 3.0}, {"value": 4.0}]]),
        "the cells go with the block"
    );
}

#[test]
fn a_block_of_cells_loses_the_row_the_other_machine_deleted() {
    let pending = an_op(
        "range.writeCells",
        json!({"range": "A1:B3", "cells": [[{"value": 1.0}, {"value": 2.0}], [{"value": 3.0}, {"value": 4.0}], [{"value": 5.0}, {"value": 6.0}]]}),
    );
    let remote = an_op("home.deleteRows", json!({"rows": "2:2"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(range_of(&op), "A1:B2", "the block is one row shorter");
    assert_eq!(
        op.params["cells"],
        json!([[{"value": 1.0}, {"value": 2.0}], [{"value": 5.0}, {"value": 6.0}]]),
        "the cells of the deleted row go with it"
    );
}

#[test]
fn a_block_of_cells_the_other_machine_deleted_whole_is_dropped() {
    let pending = an_op("range.writeCells", json!({"range": "A1:B2", "cells": [[{"value": 1.0}], [{"value": 2.0}]]}));
    let remote = an_op("home.deleteRows", json!({"rows": "1:2"}));
    let reason = dropped(transform_op(&pending, &remote));
    assert!(reason.contains("deleted"), "the reason says why: {reason}");
}

#[test]
fn a_block_of_cells_the_other_machine_pushed_right_moves_right() {
    let pending = an_op("range.writeCells", json!({"range": "A1:B1", "cells": [[{"value": 1.0}, {"value": 2.0}]]}));
    let remote = an_op("home.insertColumns", json!({"cols": "A:A", "count": 1}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(range_of(&op), "B1:C1", "the column the other machine put in came before it");
    assert_eq!(op.params["cells"], json!([[{"value": 1.0}, {"value": 2.0}]]), "the cells go with the block");
}

#[test]
fn the_two_ways_round_come_to_the_same_cells() {
    let pending = an_op(
        "range.writeCells",
        json!({"range": "A5:B6", "cells": [[{"value": 1.0}, {"value": 2.0}], [{"value": 3.0}, {"value": 4.0}]]}),
    );
    let remote = an_op("home.insertRows", json!({"rows": "3:3", "count": 2}));

    let mut first = s();
    apply(&mut first, &remote);
    apply(&mut first, &kept(transform_op(&pending, &remote)));

    let mut second = s();
    apply(&mut second, &pending);
    apply(&mut second, &kept(transform_op(&remote, &pending)));

    assert_eq!(first.doc().unwrap().wb, second.doc().unwrap().wb, "the block and the rows");
}

/// The two ways round come to the same sheet: the change the other machine made first, then the
/// pending change moved onto it, and the other way round.
#[test]
fn the_two_ways_round_come_to_the_same_sheet() {    for (cell, rows) in [("A1", "1:1"), ("A3", "2:2"), ("A5", "2:2"), ("C7", "4:4")] {
        let pending = an_op("cell.set", json!({"cell": cell, "input": "x"}));
        let remote = an_op("home.insertRows", json!({"rows": rows, "count": 2}));

        let mut first = s();
        apply(&mut first, &remote);
        apply(&mut first, &kept(transform_op(&pending, &remote)));

        let mut second = s();
        apply(&mut second, &pending);
        apply(&mut second, &kept(transform_op(&remote, &pending)));

        assert_eq!(first.doc().unwrap().wb, second.doc().unwrap().wb, "the cell `{cell}` and the rows `{rows}`");
    }
}

/// Every kind of change the other machine can make, against every kind of change that waits.
///
/// Each pair finds its way: the change either moves, or says why it cannot be applied.
#[test]
fn every_pair_of_changes_finds_its_way() {
    let mut sized = s();
    sized.execute("selection.set", json!({"range": "A2:E5"})).unwrap();
    let pendings = [
        ("cell.set", an_op("cell.set", json!({"cell": "A5", "input": "x"}))),
        ("range.writeCells", an_op("range.writeCells", json!({"range": "A1:B2", "cells": [[{"value": 1.0}], [{"value": 2.0}]]}))),
        ("home.bold", an_op("home.bold", json!({"range": "A1:B2"}))),
        ("home.insertRows", an_op("home.insertRows", json!({"rows": "3:3", "count": 1}))),
        ("home.deleteRows", an_op("home.deleteRows", json!({"rows": "5:6"}))),
        ("home.rowHeight", op_from(&mut sized, "home.rowHeight", json!({"height": 20}))),
    ];
    let remotes = [
        ("home.insertRows", an_op("home.insertRows", json!({"rows": "2:2", "count": 2}))),
        ("home.deleteRows", an_op("home.deleteRows", json!({"rows": "2:3"}))),
        ("home.insertColumns", an_op("home.insertColumns", json!({"cols": "B:B", "count": 1}))),
        ("home.deleteColumns", an_op("home.deleteColumns", json!({"cols": "B:C"}))),
        ("sheet.rename", an_op("sheet.rename", json!({"name": "Sales"}))),
        ("home.deleteSheet", op_with_a_spare_sheet("home.deleteSheet", json!({"sheet": "Sheet1"}))),
        ("cell.set", an_op("cell.set", json!({"cell": "B2", "input": "y"}))),
    ];
    for (pending_id, pending) in &pendings {
        for (remote_id, remote) in &remotes {
            match transform_op(pending, remote) {
                Transformed::Keep(op) => assert_eq!(op.id, pending.id, "`{pending_id}` against `{remote_id}` keeps its command"),
                Transformed::Drop { reason } => assert!(!reason.is_empty(), "`{pending_id}` against `{remote_id}` says why"),
            }
        }
    }
}

#[test]
fn a_formula_that_reads_the_sheet_another_machine_changed_is_dropped() {
    // The formula is on Sheet2 and reads Sheet1, and the other machine changed Sheet1.
    let pending = op_on("Sheet2", "cell.set", json!({"cell": "A1", "input": "=Sheet1!A5"}));
    let remote = an_op("home.insertRows", json!({"rows": "2:2", "count": 1, "sheet": "Sheet1"}));
    let reason = dropped(transform_op(&pending, &remote));
    assert_eq!(reason, "formula_conflict", "the formula reads cells that moved");
}

#[test]
fn a_formula_that_reads_the_sheet_that_changed_is_dropped() {
    let pending = an_op("cell.set", json!({"cell": "A1", "input": "=A5+1"}));
    let remote = an_op("home.insertRows", json!({"rows": "2:2", "count": 1}));
    let reason = dropped(transform_op(&pending, &remote));
    assert_eq!(reason, "formula_conflict", "the formula reads cells that moved");
}

#[test]
fn a_formula_that_reads_another_sheet_is_kept() {
    // The formula reads Sheet2, and the other machine changed Sheet1.
    let pending = op_on("Sheet2", "cell.set", json!({"cell": "A1", "input": "=Sheet2!A5"}));
    let remote = an_op("home.insertRows", json!({"rows": "2:2", "count": 1, "sheet": "Sheet1"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(op.params["cell"], json!("A1"), "the change is where it was");
}

#[test]
fn a_number_is_moved_as_it_was() {
    // A change without a formula is moved as it was before.
    let pending = op_on("Sheet2", "cell.set", json!({"cell": "A1", "input": "5"}));
    let remote = an_op("home.insertRows", json!({"rows": "2:2", "count": 1, "sheet": "Sheet1"}));
    let op = kept(transform_op(&pending, &remote));
    assert_eq!(op.params["cell"], json!("A1"), "the number is where it was");
}

#[test]
fn a_paste_that_carries_a_formula_is_dropped_when_the_sheet_changed() {
    // A paste is carried by the cells it leaves behind, formulas included.
    let pending = op_on("Sheet2", "edit.paste", json!({"at": "A1", "text": "=Sheet1!A5"}));
    let remote = an_op("home.insertRows", json!({"rows": "2:2", "count": 1, "sheet": "Sheet1"}));
    let reason = dropped(transform_op(&pending, &remote));
    assert_eq!(reason, "formula_conflict", "the formula reads cells that moved");
}

#[test]
fn a_formula_that_reads_the_sheet_that_was_renamed_is_dropped() {
    let pending = an_op("cell.set", json!({"cell": "A1", "input": "=Sheet1!A5"}));
    let remote = an_op("sheet.rename", json!({"name": "Sales"}));
    let reason = dropped(transform_op(&pending, &remote));
    assert_eq!(reason, "formula_conflict", "the sheet the formula reads has another name now");
}

#[test]
fn a_change_that_names_too_many_lines_is_dropped() {
    // A change that names more lines than a list may hold cannot be moved: the list would be
    // bigger than the change it describes.
    let pending = OpRecord {
        seq: 1,
        id: "home.deleteRows".into(),
        params: json!({"rows": "1:1", "count": 200_000, "sheet": "Sheet1"}),
        sheet: "Sheet1".into(),
        doc: None,
    };
    let remote = an_op("home.insertRows", json!({"rows": "1:1", "count": 1}));
    let reason = dropped(transform_op(&pending, &remote));
    assert!(reason.contains("too many"), "the reason says why: {reason}");
}

#[test]
fn a_change_that_names_too_many_lines_to_delete_is_dropped() {
    let pending = OpRecord {
        seq: 1,
        id: "home.deleteRows".into(),
        params: json!({"rows": "1:200000", "sheet": "Sheet1"}),
        sheet: "Sheet1".into(),
        doc: None,
    };
    let remote = an_op("home.insertRows", json!({"rows": "1:1", "count": 1}));
    let reason = dropped(transform_op(&pending, &remote));
    assert!(reason.contains("too many"), "the reason says why: {reason}");
}
