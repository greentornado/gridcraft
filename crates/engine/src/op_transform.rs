//! Moving a pending change onto the sheet another machine has already changed.
//!
//! Two machines can change the same sheet at the same time. The change one machine has not sent
//! yet (the pending change) names its cells by the grid as it was before the change the other
//! machine made (the remote change) landed. When that change put rows or columns in, or took
//! them away, the pending change names the wrong cells: this module moves it onto the grid the
//! remote change left behind.
//!
//! The rules are the ones Excel follows. A row inserted above a cell pushes the cell down; a row
//! deleted under a cell pulls it up; a range that crosses the change grows or shrinks with it. A
//! cell the remote change deleted outright is gone, so the pending change cannot be applied and
//! is dropped with a reason. A change that names a sheet follows it to its new name, and a change
//! on a sheet the remote change deleted is dropped too.
//!
//! The change is a plain function: it reads the two ops and writes the op the pending change
//! becomes. It touches no workbook, so the same answer comes out on every machine.

use gridcraft_core::{CellRef, RangeRef, col_to_letters, letters_to_col, split_areas, split_sheet};
use gridcraft_formula::SheetSel;
use serde_json::{Value as Json, json};

use crate::cmd::u32_param;
use crate::op::OpRecord;

/// The reason a change that carries a formula is dropped when another machine changed the cells
/// the formula reads.
pub const FORMULA_CONFLICT: &str = "formula_conflict";

/// The most lines one change may name when it is moved onto another machine's grid.
///
/// A change that names more cannot be moved: the list of lines would be bigger than the change
/// it describes, and moving it would cost more than the change is worth.
const MAX_TRANSFORM_LINES: u32 = 100_000;

/// The most cells one moved block may hold: the same bound the collaboration carries.
const MAX_TRANSFORM_CELLS: u64 = 100_000;

/// What a pending change becomes once the change another machine made is known.
#[derive(Clone, Debug, PartialEq)]
pub enum Transformed {
    /// The change, moved to where the other machine's change left it.
    Keep(OpRecord),
    /// The change cannot be applied: the reason says why.
    Drop { reason: String },
}

/// The axis of a sheet a change of its shape works on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    Rows,
    Cols,
}

/// The lines a change put in or took away.
#[derive(Clone, Debug)]
enum LineChange {
    /// `count` lines went in at `at`.
    Insert { at: u32, count: u32 },
    /// These lines came away (0-based, both ends included).
    Delete { bands: Vec<(u32, u32)> },
}

/// Moves a pending change onto the grid the other machine's change left behind.
///
/// The pending change is the one that has not been applied yet; the remote change is the one
/// that has. A change on another sheet, or a remote change that did not move anything, leaves
/// the pending change as it is: the last writer wins there.
pub fn transform_op(pending: &OpRecord, remote: &OpRecord) -> Transformed {
    if !pending.params.is_object() {
        return Transformed::Drop { reason: "the change's parameters cannot be read".into() };
    }
    // A change that carries a formula cannot be moved onto a grid another machine changed: the
    // formula reads cells that moved, and the workbook it was written against is not the one it
    // will be sent on. The change is dropped, and the host tells the person to enter it again.
    if formula_conflict(pending, remote) {
        return Transformed::Drop { reason: FORMULA_CONFLICT.into() };
    }
    match remote.id.as_str() {
        "home.insertRows" => lines_change(pending, remote, Axis::Rows, "rows", true),
        "home.insertColumns" => lines_change(pending, remote, Axis::Cols, "cols", true),
        "home.deleteRows" => lines_change(pending, remote, Axis::Rows, "rows", false),
        "home.deleteColumns" => lines_change(pending, remote, Axis::Cols, "cols", false),
        "sheet.rename" => rename_change(pending, remote),
        "home.deleteSheet" => delete_sheet_change(pending, remote),
        _ => Transformed::Keep(pending.clone()),
    }
}

/// What another machine's change did to the shape of the workbook.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Shape {
    /// Lines put in or taken away on a sheet: the cells of that sheet moved.
    Moved { sheet: String },
    /// A sheet taken away: the cells of that sheet are gone.
    Deleted { sheet: String },
    /// A sheet given another name: the cells stayed, but the name did not.
    Renamed { sheet: String },
}

impl Shape {
    /// The sheet the change is about.
    fn sheet(&self) -> &str {
        match self {
            Shape::Moved { sheet } | Shape::Deleted { sheet } | Shape::Renamed { sheet } => sheet,
        }
    }
}

/// The shape another machine's change gave the workbook, when it gave it one.
///
/// A change that only writes cells says nothing about the shape: the cells a formula reads are
/// where they were.
fn shape_of(remote: &OpRecord) -> Option<Shape> {
    let sheet = || sheet_of(remote).map(|sheet| sheet.to_string());
    match remote.id.as_str() {
        "home.insertRows" | "home.deleteRows" | "home.insertColumns" | "home.deleteColumns" => {
            sheet().map(|sheet| Shape::Moved { sheet })
        }
        "home.deleteSheet" => sheet().map(|sheet| Shape::Deleted { sheet }),
        "sheet.rename" => sheet().map(|sheet| Shape::Renamed { sheet }),
        _ => None,
    }
}

/// Whether another machine's change moved the cells a formula reads.
fn formula_conflict(pending: &OpRecord, remote: &OpRecord) -> bool {
    let Some(shape) = shape_of(remote) else { return false };
    let own = sheet_of(pending).unwrap_or_default().to_string();
    formulas_of(pending).iter().any(|formula| reads_changed_sheet(formula, &shape, &own))
}

/// The formulas a change carries.
///
/// A cell that is entered carries its formula in `input`, and a block of cells that is written
/// carries it in the `input` of each cell: a paste, a move and a flash fill are carried that
/// way.
fn formulas_of(op: &OpRecord) -> Vec<&str> {
    let mut formulas = Vec::new();
    if let Some(input) = op.params.get("input").and_then(Json::as_str)
        && gridcraft_core::parse::starts_formula(input)
    {
        formulas.push(input);
    }
    if let Some(cells) = op.params.get("cells").and_then(Json::as_array) {
        for row in cells {
            for cell in row.as_array().into_iter().flatten() {
                if let Some(input) = cell.get("input").and_then(Json::as_str)
                    && gridcraft_core::parse::starts_formula(input)
                {
                    formulas.push(input);
                }
            }
        }
    }
    formulas
}

/// Whether a formula reads the cells another machine's change moved.
///
/// A formula names the sheet it reads with `Sheet!`. A formula that names no sheet reads the
/// sheet it is on. A sheet that was given another name kept its cells, so a formula that reads
/// its own sheet still reads them.
fn reads_changed_sheet(formula: &str, shape: &Shape, own: &str) -> bool {
    let Ok(expr) = gridcraft_formula::parse(formula) else { return false };
    expr.references().iter().any(|reference| match &reference.sheet {
        // The formula names the sheet it reads: a sheet that moved, went away or was renamed is
        // a sheet the formula no longer reads.
        SheetSel::Named(name) => same_sheet(name, shape.sheet()),
        // A span of sheets: the sheets in between are not known here, so the formula is taken to
        // read the sheet that changed.
        SheetSel::Span(..) => true,
        // The formula names no sheet: it reads the sheet the change is on.
        SheetSel::Current => !matches!(shape, Shape::Renamed { .. }) && same_sheet(own, shape.sheet()),
    })
}

/// Whether two names name the same sheet.
fn same_sheet(a: &str, b: &str) -> bool {
    gridcraft_formula::same_name(a, b)
}

/// Moves the pending change when the other machine's change put lines in or took them away.
///
/// The two changes work on the same sheet. A change on another sheet says nothing about the
/// sheet the pending change is on, so the pending change stays as it is.
fn lines_change(pending: &OpRecord, remote: &OpRecord, axis: Axis, key: &str, insert: bool) -> Transformed {
    if !names_same_sheet(sheet_of(pending), sheet_of(remote)) {
        return Transformed::Keep(pending.clone());
    }
    let change = match read_change(remote, key, axis, insert) {
        Ok(change) => change,
        Err(reason) => return Transformed::Drop { reason },
    };
    translate(pending, axis, &change)
}

/// Moves the pending change when the other machine gave a sheet another name.
fn rename_change(pending: &OpRecord, remote: &OpRecord) -> Transformed {
    let from = sheet_of(remote).unwrap_or_default().to_string();
    let Some(to) = remote.params.get("name").and_then(Json::as_str) else {
        return Transformed::Drop { reason: "the rename does not say what the sheet is renamed to".into() };
    };
    if !names_same_sheet(sheet_of(pending), Some(&from)) {
        return Transformed::Keep(pending.clone());
    }
    let mut op = pending.clone();
    op.sheet = to.to_string();
    set_param(&mut op, "sheet", json!(to));
    Transformed::Keep(op)
}

/// Moves the pending change when the other machine took the sheet away.
fn delete_sheet_change(pending: &OpRecord, remote: &OpRecord) -> Transformed {
    let name = sheet_of(remote).unwrap_or_default().to_string();
    if !names_same_sheet(sheet_of(pending), Some(&name)) {
        return Transformed::Keep(pending.clone());
    }
    Transformed::Drop { reason: format!("the sheet `{name}` was deleted by another machine") }
}

/// Reads what the other machine's op did to the sheet.
fn read_change(remote: &OpRecord, key: &str, axis: Axis, insert: bool) -> Result<LineChange, String> {
    let Some(bands) = read_bands(remote, key, axis) else {
        return Err(format!("the change does not say which {key} it works on"));
    };
    let Some(&(start, end)) = bands.first() else {
        return Err(format!("the change does not say which {key} it works on"));
    };
    if insert {
        // An insert puts its lines in at the start of the band it names; the count says how many.
        let count = u32_param(&remote.params, "count").unwrap_or(end.saturating_sub(start).saturating_add(1)).max(1);
        return Ok(LineChange::Insert { at: start, count });
    }
    // A delete that carries a count takes that many lines from where its band starts; one without
    // a count takes every line its bands name.
    let bands = match u32_param(&remote.params, "count") {
        Some(count) => vec![(start, start.saturating_add(count.saturating_sub(1)))],
        None => bands,
    };
    Ok(LineChange::Delete { bands: merge(bands) })
}

/// Moves the pending change onto the changed grid.
fn translate(pending: &OpRecord, axis: Axis, change: &LineChange) -> Transformed {
    match pending.id.as_str() {
        "cell.set" => shift_cell(pending, axis, change),
        "range.writeCells" => shift_write_cells(pending, axis, change),
        "range.setValues"
        | "edit.clearAll"
        | "edit.clearFormats"
        | "edit.clearContents"
        | "edit.clearComments"
        | "edit.clearHyperlinks"
        | "home.bold"
        | "home.italic"
        | "home.underline"
        | "home.fillColor"
        | "home.fontColor"
        | "home.numberFormat"
        | "home.alignLeft"
        | "home.alignCenter"
        | "home.alignRight"
        | "home.alignTop"
        | "home.alignMiddle"
        | "home.alignBottom" => shift_areas(pending, axis, change),
        "home.insertRows" if axis == Axis::Rows => shift_insert(pending, "rows", Axis::Rows, change),
        "home.insertColumns" if axis == Axis::Cols => shift_insert(pending, "cols", Axis::Cols, change),
        "home.deleteRows" if axis == Axis::Rows => shift_delete(pending, "rows", Axis::Rows, change),
        "home.deleteColumns" if axis == Axis::Cols => shift_delete(pending, "cols", Axis::Cols, change),
        "home.rowHeight" if axis == Axis::Rows => shift_size(pending, "rows", Axis::Rows, change),
        "home.columnWidth" if axis == Axis::Cols => shift_size(pending, "cols", Axis::Cols, change),
        _ => Transformed::Keep(pending.clone()),
    }
}

/// Moves the cell a change writes on.
fn shift_cell(pending: &OpRecord, axis: Axis, change: &LineChange) -> Transformed {
    let Some(text) = pending.params.get("cell").and_then(Json::as_str) else {
        return Transformed::Drop { reason: "the change does not say which cell it works on".into() };
    };
    let Some(cell) = CellRef::parse(text) else {
        return Transformed::Drop { reason: format!("`{text}` is not a cell") };
    };
    let moved = match axis {
        Axis::Rows => match change.moved_line(cell.row) {
            Some(row) => CellRef::new(row, cell.col),
            None => return Transformed::Drop { reason: format!("the row of `{text}` was deleted by another machine") },
        },
        Axis::Cols => match change.moved_line(cell.col) {
            Some(col) => CellRef::new(cell.row, col),
            None => return Transformed::Drop { reason: format!("the column of `{text}` was deleted by another machine") },
        },
    };
    let mut op = pending.clone();
    set_param(&mut op, "cell", json!(moved.a1()));
    Transformed::Keep(op)
}

/// Moves the areas a change works on.
///
/// An area the other machine's change took away is left out: the change still works on the areas
/// that are left. When none is left, the change cannot be applied and is dropped.
fn shift_areas(pending: &OpRecord, axis: Axis, change: &LineChange) -> Transformed {
    let Some(text) = pending.params.get("range").and_then(Json::as_str) else {
        return Transformed::Drop { reason: "the change does not say which cells it works on".into() };
    };
    let mut moved = Vec::new();
    for part in split_areas(text) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let body = split_sheet(part).1;
        let Some(area) = RangeRef::parse(body) else {
            return Transformed::Drop { reason: format!("`{part}` is not a range of cells") };
        };
        if let Some(area) = shift_area(area, axis, change) {
            moved.push(area);
        }
    }
    if moved.is_empty() {
        return Transformed::Drop { reason: "the cells the change works on were deleted by another machine".into() };
    }
    let mut op = pending.clone();
    set_param(&mut op, "range", json!(moved.iter().map(|a| a.a1()).collect::<Vec<_>>().join(",")));
    Transformed::Keep(op)
}

/// Moves one area: the lines the change touched, and only those.
///
/// An area that covers every row keeps covering every row, and one that covers every column
/// keeps covering every column: lines coming and going do not move the other way round.
fn shift_area(area: RangeRef, axis: Axis, change: &LineChange) -> Option<RangeRef> {
    match axis {
        Axis::Rows if area.is_full_cols() => Some(area),
        Axis::Cols if area.is_full_rows() => Some(area),
        Axis::Rows => {
            let (start, end) = change.moved_span(area.start.row, area.end.row)?;
            Some(RangeRef::new(CellRef::new(start, area.start.col), CellRef::new(end, area.end.col)))
        }
        Axis::Cols => {
            let (start, end) = change.moved_span(area.start.col, area.end.col)?;
            Some(RangeRef::new(CellRef::new(area.start.row, start), CellRef::new(area.end.row, end)))
        }
    }
}

/// Moves the place a change puts its lines in.
///
/// The place is the start of the band the change names: the lines that came above it move it
/// down, and the lines that went away take it up.
fn shift_insert(pending: &OpRecord, key: &str, axis: Axis, change: &LineChange) -> Transformed {
    let Some(bands) = read_bands(pending, key, axis) else {
        return Transformed::Drop { reason: format!("the change does not say which {key} it works on") };
    };
    let Some(&(start, end)) = bands.first() else {
        return Transformed::Drop { reason: format!("the change does not say which {key} it works on") };
    };
    let count = u32_param(&pending.params, "count").unwrap_or(end.saturating_sub(start).saturating_add(1)).max(1);
    let at = change.moved_place(start);
    let mut op = pending.clone();
    set_param(&mut op, key, json!(write_bands(&[(at, at.saturating_add(end.saturating_sub(start)))], axis)));
    set_param(&mut op, "count", json!(count));
    Transformed::Keep(op)
}

/// Moves the lines a change takes away.
///
/// A change that carries a count takes that many lines from where its band starts; one without a
/// count takes every line its bands name. The lines that are left are the ones the change takes
/// away now.
fn shift_delete(pending: &OpRecord, key: &str, axis: Axis, change: &LineChange) -> Transformed {
    let Some(bands) = read_bands(pending, key, axis) else {
        return Transformed::Drop { reason: format!("the change does not say which {key} it works on") };
    };
    let count = u32_param(&pending.params, "count");
    let wanted: Vec<u32> = match count {
        Some(count) => {
            let Some(&(start, _)) = bands.first() else {
                return Transformed::Drop { reason: format!("the change does not say which {key} it works on") };
            };
            // A change that names more lines than a list may hold cannot be moved: the list
            // would be bigger than the change it describes.
            if count > MAX_TRANSFORM_LINES {
                return Transformed::Drop { reason: "the change names too many lines".into() };
            }
            (start..start.saturating_add(count)).collect()
        }
        None => {
            let lines: u64 = bands.iter().map(|&(a, b)| (b.saturating_sub(a).saturating_add(1)) as u64).sum();
            if lines > MAX_TRANSFORM_LINES as u64 {
                return Transformed::Drop { reason: "the change names too many lines".into() };
            }
            bands.iter().flat_map(|&(a, b)| a..=b).collect()
        }
    };
    let survivors: Vec<u32> = wanted.iter().filter_map(|&line| change.moved_line(line)).collect();
    if survivors.is_empty() {
        return Transformed::Drop { reason: format!("the {key} the change deletes were deleted by another machine") };
    }
    let moved = compress(survivors);
    let mut op = pending.clone();
    set_param(&mut op, key, json!(write_bands(&moved, axis)));
    match (count, moved.len()) {
        // The count still says how many lines the change takes: one band, one count.
        (Some(_), 1) => set_param(&mut op, "count", json!(moved[0].1.saturating_sub(moved[0].0).saturating_add(1))),
        // The lines that are left are not one band: the bands say which ones, and no count does.
        (Some(_), _) => remove_param(&mut op, "count"),
        (None, _) => {}
    }
    Transformed::Keep(op)
}

/// Moves a change that writes a block of cells onto the changed grid.
///
/// The block moves with the lines the change touched: a row inserted above it pushes it down, a
/// row deleted under it pulls it up. The cells of a row the change took away go with it, and a
/// row the change put in is a row the change does not write: the cells of the block close up
/// around it. A block whose every row the change took away cannot be applied and is dropped.
fn shift_write_cells(pending: &OpRecord, axis: Axis, change: &LineChange) -> Transformed {
    let Some(text) = pending.params.get("range").and_then(Json::as_str) else {
        return Transformed::Drop { reason: "the change does not say which cells it writes on".into() };
    };
    let body = split_sheet(text).1;
    let Some(area) = RangeRef::parse(body) else {
        return Transformed::Drop { reason: format!("`{text}` is not a range of cells") };
    };
    // The block is written cell by cell: a block that holds more cells than the collaboration
    // carries cannot be moved onto another grid.
    if area.count() > MAX_TRANSFORM_CELLS {
        return Transformed::Drop { reason: "the change writes too many cells".into() };
    }
    let Some(grid) = pending.params.get("cells").and_then(Json::as_array) else {
        return Transformed::Drop { reason: "the change does not say which cells it writes".into() };
    };
    // The rows and the columns of the block after the change: for each of them, the line of the
    // block before it, or nothing for a line the change put in.
    let (rows, first_row, last_row) = if axis == Axis::Rows {
        match moved_lines(area.start.row, area.end.row, change) {
            Some(lines) => lines,
            None => {
                return Transformed::Drop {
                    reason: "the rows the change writes on were deleted by another machine".into(),
                };
            }
        }
    } else {
        same_lines(area.start.row, area.end.row)
    };
    let (cols, first_col, last_col) = if axis == Axis::Cols {
        match moved_lines(area.start.col, area.end.col, change) {
            Some(lines) => lines,
            None => {
                return Transformed::Drop {
                    reason: "the columns the change writes on were deleted by another machine".into(),
                };
            }
        }
    } else {
        same_lines(area.start.col, area.end.col)
    };
    // The cells of the block after the change.
    let mut cells: Vec<Json> = Vec::new();
    for row in &rows {
        let mut line = Vec::new();
        for col in &cols {
            let cell = match (row, col) {
                (Some(r), Some(c)) => {
                    let r = (*r - area.start.row) as usize;
                    let c = (*c - area.start.col) as usize;
                    grid.get(r)
                        .and_then(|line| line.as_array())
                        .and_then(|line| line.get(c))
                        .cloned()
                        .unwrap_or_else(|| json!({"unchanged": true}))
                }
                // A line the change put in: the change does not write it.
                _ => json!({"unchanged": true}),
            };
            line.push(cell);
        }
        cells.push(Json::Array(line));
    }
    let area = RangeRef::new(CellRef::new(first_row, first_col), CellRef::new(last_row, last_col));
    let mut op = pending.clone();
    set_param(&mut op, "range", json!(area.a1()));
    set_param(&mut op, "cells", Json::Array(cells));
    Transformed::Keep(op)
}

/// The lines of a block after a change: for each of them, the line of the block before it (or
/// nothing, for a line the change put in), and the lines the block covers now.
///
/// `None` when the change took every line of the block away.
fn moved_lines(start: u32, end: u32, change: &LineChange) -> Option<(Vec<Option<u32>>, u32, u32)> {    match change {
        LineChange::Insert { at, count } => {
            let first = if start >= *at { start + count } else { start };
            let last = if end >= *at { end + count } else { end };
            let mut lines = Vec::new();
            for line in first..=last {
                if line >= *at && line < *at + count {
                    // A line the change put in: the block does not write it.
                    lines.push(None);
                } else if line >= *at + count {
                    lines.push(Some(line - count));
                } else {
                    lines.push(Some(line));
                }
            }
            Some((lines, first, last))
        }
        LineChange::Delete { .. } => {
            let mut lines = Vec::new();
            let mut moved = Vec::new();
            for line in start..=end {
                // A line the change took away: the block does not write it any more.
                if let Some(where_to) = change.moved_line(line) {
                    lines.push(Some(line));
                    moved.push(where_to);
                }
            }
            let first = *moved.first()?;
            let last = *moved.last()?;
            Some((lines, first, last))
        }
    }
}

/// The lines of a block the change did not touch.
fn same_lines(start: u32, end: u32) -> (Vec<Option<u32>>, u32, u32) {
    ((start..=end).map(Some).collect(), start, end)
}

/// Moves the lines a change sizes.
fn shift_size(pending: &OpRecord, key: &str, axis: Axis, change: &LineChange) -> Transformed {    let Some(bands) = read_bands(pending, key, axis) else {
        return Transformed::Drop { reason: format!("the change does not say which {key} it works on") };
    };
    let mut moved = Vec::new();
    for (start, end) in bands {
        if let Some(band) = change.moved_span(start, end) {
            moved.push(band);
        }
    }
    if moved.is_empty() {
        return Transformed::Drop { reason: format!("the {key} the change sizes were deleted by another machine") };
    }
    let mut op = pending.clone();
    set_param(&mut op, key, json!(write_bands(&moved, axis)));
    Transformed::Keep(op)
}

/// The sheet a change works on, when it works on one that already exists.
///
/// A change that adds a sheet works on no sheet: the name it carries is the name it gives the
/// sheet it creates, not a sheet that is there.
fn sheet_of(op: &OpRecord) -> Option<&str> {
    if op.id == "home.insertSheet" {
        return None;
    }
    op.params.get("sheet").and_then(Json::as_str).or(Some(op.sheet.as_str()))
}

/// Whether two names name the same sheet. Sheet names do not tell upper from lower case.
fn names_same_sheet(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

/// The bands of lines a change works on, 0-based and both ends included.
///
/// Rows are written as their numbers (`"2:5"`, counting from one), columns as their letters
/// (`"B:D"`, counting from `A`).
fn read_bands(op: &OpRecord, key: &str, axis: Axis) -> Option<Vec<(u32, u32)>> {
    let text = op.params.get(key)?.as_str()?;
    let mut bands = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let body = split_sheet(part).1;
        let (a, b) = match body.split_once(':') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => (body, body),
        };
        let band = match axis {
            Axis::Rows => {
                let a: u32 = a.parse().ok()?;
                let b: u32 = b.parse().ok()?;
                if a == 0 || b == 0 {
                    return None;
                }
                (a - 1, b - 1)
            }
            Axis::Cols => (letters_to_col(a)?, letters_to_col(b)?),
        };
        bands.push((band.0.min(band.1), band.0.max(band.1)));
    }
    (!bands.is_empty()).then_some(bands)
}

/// Writes bands of lines the way the op that named them wrote them.
fn write_bands(bands: &[(u32, u32)], axis: Axis) -> String {
    bands
        .iter()
        .map(|&(a, b)| match axis {
            Axis::Rows => format!("{}:{}", a + 1, b + 1),
            Axis::Cols => format!("{}:{}", col_to_letters(a), col_to_letters(b)),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The bands of lines as one list, with bands that touch or overlap joined.
fn merge(mut bands: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    bands.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (a, b) in bands {
        match merged.last_mut() {
            Some(last) if a <= last.1.saturating_add(1) => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    merged
}

/// The bands a list of lines makes, with the lines that follow one another in one band.
fn compress(lines: Vec<u32>) -> Vec<(u32, u32)> {
    let mut bands: Vec<(u32, u32)> = Vec::new();
    for line in lines {
        match bands.last_mut() {
            Some(last) if last.1.saturating_add(1) == line => last.1 = line,
            _ => bands.push((line, line)),
        }
    }
    bands
}

/// Writes a parameter of an op.
fn set_param(op: &mut OpRecord, key: &str, value: Json) {
    if let Json::Object(map) = &mut op.params {
        map.insert(key.to_string(), value);
    }
}

/// Takes a parameter away from an op.
fn remove_param(op: &mut OpRecord, key: &str) {
    if let Json::Object(map) = &mut op.params {
        map.remove(key);
    }
}

impl LineChange {
    /// Where the line at `index` is after the change, or `None` when the change took it away.
    fn moved_line(&self, index: u32) -> Option<u32> {
        match self {
            LineChange::Insert { at, count } => Some(if index >= *at { index.saturating_add(*count) } else { index }),
            LineChange::Delete { bands } => {
                if bands.iter().any(|&(a, b)| (a..=b).contains(&index)) {
                    None
                } else {
                    Some(index.saturating_sub(gone_above(bands, index)))
                }
            }
        }
    }

    /// Where the lines of a span are after the change, or `None` when the change took them all.
    ///
    /// A span that crosses the change keeps the lines that are left of it: the lines that came
    /// away leave a hole, and the lines that survived close it up.
    fn moved_span(&self, start: u32, end: u32) -> Option<(u32, u32)> {
        match self {
            LineChange::Insert { at, count } => {
                let moved = |i: u32| if i >= *at { i.saturating_add(*count) } else { i };
                Some((moved(start), moved(end)))
            }
            LineChange::Delete { bands } => {
                let first = first_alive(bands, start, end)?;
                let last = last_alive(bands, start, end)?;
                Some((first.saturating_sub(gone_above(bands, first)), last.saturating_sub(gone_above(bands, last))))
            }
        }
    }

    /// Where the place between two lines is after the change.
    ///
    /// A place is a line itself as far as the change is concerned: it moves with the lines
    /// above it, and it stays where it is when the lines it separates are gone.
    fn moved_place(&self, place: u32) -> u32 {
        match self {
            LineChange::Insert { at, count } => {
                if place >= *at {
                    place.saturating_add(*count)
                } else {
                    place
                }
            }
            LineChange::Delete { bands } => place.saturating_sub(gone_above(bands, place)),
        }
    }
}

/// The lines the change took away above `index`.
fn gone_above(bands: &[(u32, u32)], index: u32) -> u32 {
    bands
        .iter()
        .map(|&(a, b)| {
            if index <= a {
                0
            } else if index <= b {
                index - a
            } else {
                b - a + 1
            }
        })
        .sum()
}

/// The first line of `start..=end` the change left.
fn first_alive(bands: &[(u32, u32)], start: u32, end: u32) -> Option<u32> {
    let mut line = start;
    for &(a, b) in bands {
        if b < line {
            continue;
        }
        if a > end {
            break;
        }
        if (a..=b).contains(&line) {
            line = b.saturating_add(1);
        } else {
            return Some(line);
        }
    }
    (line <= end).then_some(line)
}

/// The last line of `start..=end` the change left.
fn last_alive(bands: &[(u32, u32)], start: u32, end: u32) -> Option<u32> {
    let mut line = end;
    for &(a, b) in bands.iter().rev() {
        if a > line {
            continue;
        }
        if b < start {
            break;
        }
        if (a..=b).contains(&line) {
            line = a.checked_sub(1)?;
        } else {
            return Some(line);
        }
    }
    (line >= start).then_some(line)
}
