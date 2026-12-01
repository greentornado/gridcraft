//! The collaboration op: how a session tells the other machines about a change.
//!
//! A session with an op sink ([`Session::set_op_sink`]) sends every change it makes as an
//! [`OpRecord`]: the command's id and its parameters, made explicit enough for another machine
//! to apply them. The parameters name the sheet and the range the command worked on, because
//! the other machine's selection is not ours: a command that read the selection here (`home.bold`
//! with nothing else) would work on another machine's cells.
//!
//! The commands the collaboration carries are the ones whose effect another machine can
//! reproduce from the parameters alone (see [`carried`]). A command that changes the workbook in
//! any other way is not carried: the session says so through the warning channel
//! ([`Session::set_op_warning_sink`]), and the other machines need the whole file again.

use gridcraft_core::{CellRef, RangeRef, Value, col_to_letters};
use gridcraft_model::{Cell, Color, PatternType, StyleId, Workbook};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::Selection;
use crate::cmd::{f64_param, parse_lines, split_sheet, str_param, u32_param};

/// One change to the workbook, as it travels to another machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpRecord {
    /// The sending session's own count of the ops it has sent. It goes up by one per op and
    /// never falls, whatever the journal does (the journal drops its oldest entries).
    pub seq: u64,
    /// The command's id (`cell.set`, `home.bold`…).
    pub id: String,
    /// The command's parameters, made explicit: the sheet and the range are written out, so
    /// the command can be applied on a machine whose selection is not ours.
    pub params: Json,
    /// The sheet the command worked on, by name.
    pub sheet: String,
    /// The document the command worked on, as the sending session knows it. It means nothing
    /// outside that session: the host uses it to send the op to the right document.
    pub doc: Option<u64>,
}

/// A change the collaboration does not carry: the other machines need the whole file again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpWarning {
    /// The command's id.
    pub id: String,
    /// What the receiver must do about it.
    pub reason: String,
}

/// Where a session sends the ops it makes.
///
/// The sink says whether the op went out. A sink that cannot send it — the page that frames the
/// app is gone — says so, and the session does not keep the op as one that waits for an answer
/// that will never come: the whole file is needed again.
pub type OpSink = Box<dyn Fn(OpRecord) -> std::result::Result<(), String> + Send + Sync>;
/// Where a session sends the warnings about the changes it does not carry.
pub type OpWarningSink = Box<dyn Fn(OpWarning) + Send + Sync>;

/// What a command that ran says about the change it made.
pub(crate) enum Emission {
    /// The op to send.
    Op { id: String, params: Json, sheet: String },
    /// The ops to send, in order: a change that empties a place, then one that fills it.
    Ops(Vec<Emitted>),
    /// Nothing to send: the command changes nothing the other machines need to know.
    Silent,
    /// The command changes the workbook in a way the collaboration does not carry.
    Unsupported(String),
}

/// One change to send: the command's id, its parameters and the sheet it worked on.
#[derive(Clone, Debug)]
pub(crate) struct Emitted {
    pub id: String,
    pub params: Json,
    pub sheet: String,
}

impl Emitted {
    fn new(id: &str, params: Json, sheet: &str) -> Emitted {
        Emitted { id: id.to_string(), params, sheet: sheet.to_string() }
    }
}

/// The commands the collaboration carries: the ones whose effect another machine can reproduce
/// from the parameters alone.
///
/// The list is the small one a first version can carry: entering and clearing cells, the font
/// and the alignment, the number format, the size of the lines, inserting and deleting them,
/// the sheets themselves, and the fills. A fill names the cells it fills (and the cells it
/// comes from), so the other machine fills the same ones.
///
/// A paste, a move and a flash fill are carried too, but not by their own parameters: they are
/// carried by the state they leave behind, written out as [`range.writeCells`]. The other
/// machine has no clipboard to read and no pattern to guess, so the sender says what the cells
/// hold afterwards.
pub(crate) fn carried(id: &str) -> bool {
    matches!(
        id,
        "cell.set"
            | "range.setValues"
            | "range.writeCells"
            | "edit.paste"
            | "edit.pasteSpecial"
            | "range.move"
            | "edit.flashFill"
            | "edit.clearAll"
            | "edit.clearFormats"
            | "edit.clearContents"
            | "edit.clearComments"
            | "edit.clearHyperlinks"
            | "edit.fillDown"
            | "edit.fillRight"
            | "edit.fillUp"
            | "edit.fillLeft"
            | "edit.autoFill"
            | "edit.fillSeries"
            | "range.fill"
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
            | "home.alignBottom"
            | "home.insertRows"
            | "home.insertColumns"
            | "home.deleteRows"
            | "home.deleteColumns"
            | "home.columnWidth"
            | "home.rowHeight"
            | "sheet.rename"
            | "home.insertSheet"
            | "home.deleteSheet"
    )
}

/// The commands that change nothing the other machines need: the reader's own view, the
/// selection, the clipboard, undo and redo, and the collaboration's own commands.
pub(crate) fn local_only(id: &str) -> bool {
    id.starts_with("selection.")
        || id.starts_with("view.")
        || id.starts_with("window.")
        || id.starts_with("collab.")
        || matches!(
            id,
            "sheet.activate"
                | "sheet.next"
                | "sheet.previous"
                | "edit.undo"
                | "edit.redo"
                | "edit.beginEdit"
                | "edit.copy"
                | "edit.cut"
                | "edit.clearClipboard"
                | "file.save"
                | "file.saveAs"
                | "file.saveBytes"
                | "file.export"
                | "file.exportCsv"
                | "file.exportHtml"
                | "file.options"
                | "file.properties"
                | "automate.recordActions"
        )
}

/// Why a command that is not carried is not carried.
fn unsupported_reason(id: &str) -> String {
    let what = match id {
        "home.insertCopiedCells" => "moves cells with this machine's clipboard",
        "file.open" | "file.new" | "file.close" => "replaces the workbook",
        _ => "changes the workbook in a way the collaboration does not carry",
    };
    format!("`{id}` {what}: the other machines need the whole file again.")
}

/// The sheet a command worked on: the `sheet` parameter (a name or an index), else the sheet a
/// reference names, else the active one.
///
/// The workbook is the one as it was before the command ran, so a command that renames or
/// deletes a sheet still names the sheet it worked on.
fn sheet_index(wb: &Workbook, params: &Json, lines_too: bool) -> usize {
    match params.get("sheet") {
        Some(Json::String(name)) => wb.sheet_index(name).unwrap_or_else(|| wb.active_sheet()),
        Some(Json::Number(n)) => {
            let i = n.as_u64().unwrap_or(0) as usize;
            if i < wb.sheets.len() { i } else { wb.active_sheet() }
        }
        _ => {
            let mut keys: Vec<&str> = vec!["range", "cell"];
            if lines_too {
                keys.push("rows");
                keys.push("cols");
            }
            for key in keys {
                if let Some(t) = params.get(key).and_then(Json::as_str)
                    && let Some(name) = split_sheet(t).0
                    && let Some(i) = wb.sheet_index(&name)
                {
                    return i;
                }
            }
            wb.active_sheet()
        }
    }
}

/// The name of the sheet at `index`.
fn sheet_name(wb: &Workbook, index: usize) -> String {
    wb.sheet(index).map(|s| s.name.clone()).unwrap_or_default()
}

/// The areas a command worked on, written out: the `range` parameter, else the selection's.
fn areas(selection: &Selection, params: &Json) -> String {
    match params.get("range").and_then(Json::as_str) {
        Some(t) => t.split(',').map(|part| split_sheet(part.trim()).1.to_string()).collect::<Vec<_>>().join(","),
        None => selection.a1(),
    }
}

/// The one area a command worked on: the first of the areas it names.
fn first_area(selection: &Selection, params: &Json) -> String {
    match params.get("range").and_then(Json::as_str) {
        Some(t) => split_sheet(t.split(',').next().unwrap_or(t).trim()).1.to_string(),
        None => selection.ranges.first().map(|r| r.a1()).unwrap_or_else(|| selection.active.a1()),
    }
}

/// The lines (rows or columns) an insert works on: the `rows` or `cols` parameter, else the
/// `range` parameter, else the selection's current area.
fn insert_lines(selection: &Selection, params: &Json, rows: bool) -> (u32, u32) {
    let key = if rows { "rows" } else { "cols" };
    let r = params
        .get(key)
        .and_then(Json::as_str)
        .or_else(|| params.get("range").and_then(Json::as_str))
        .and_then(parse_lines)
        .unwrap_or(selection.current());
    if rows { (r.start.row, r.end.row) } else { (r.start.col, r.end.col) }
}

/// The lines a delete works on: with a `count`, the current area; else every area of the
/// selection.
fn delete_lines(selection: &Selection, params: &Json, rows: bool) -> Vec<(u32, u32)> {
    let key = if rows { "rows" } else { "cols" };
    let span = |r: &gridcraft_core::RangeRef| if rows { (r.start.row, r.end.row) } else { (r.start.col, r.end.col) };
    if u32_param(params, "count").is_some() {
        let (a, b) = insert_lines(selection, params, rows);
        return vec![(a, b)];
    }
    if let Some(t) = params.get(key).and_then(Json::as_str).or_else(|| params.get("range").and_then(Json::as_str)) {
        return t.split(',').filter_map(|part| parse_lines(part.trim())).map(|r| span(&r)).collect();
    }
    selection.ranges.iter().map(span).collect()
}

/// The lines as the `rows` or `cols` parameter writes them: "2:5" for rows, "B:D" for columns.
fn lines_text(spans: &[(u32, u32)], rows: bool) -> String {
    spans
        .iter()
        .map(|(a, b)| {
            if rows {
                format!("{}:{}", a + 1, b + 1)
            } else {
                format!("{}:{}", col_to_letters(*a), col_to_letters(*b))
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The areas a fill worked on: the `range` parameter, else the selection's areas.
fn fill_areas(selection: &Selection, params: &Json) -> Vec<RangeRef> {
    match str_param(params, "range").or_else(|| str_param(params, "cell")) {
        Some(t) => {
            let (_, body) = split_sheet(t);
            body.split(',').filter_map(|part| RangeRef::parse(part.trim())).collect()
        }
        None => selection.ranges.clone(),
    }
}

/// The one area a fill worked on: the first of the areas it names. A fill works on one area,
/// even when the selection holds several.
fn fill_area(selection: &Selection, params: &Json) -> RangeRef {
    fill_areas(selection, params).first().copied().unwrap_or_else(|| RangeRef::cell(selection.active))
}

/// The area a fill of whole rows or columns works on: the sheet's content, cut to the rows or
/// the columns the fill names. `None` when the sheet holds nothing there.
fn fill_area_of_sheet(wb: &Workbook, sheet: usize, area: RangeRef) -> Option<RangeRef> {
    if !(area.is_full_cols() || area.is_full_rows()) {
        return Some(area);
    }
    wb.sheet(sheet).and_then(|sh| sh.used_range()).and_then(|used| area.intersection(&used))
}

/// Whether the rows of `area` an applied filter hides are among them: a fill leaves those rows
/// as they are. Rows hidden by hand are not among them: a fill fills them like the rest.
fn hides_filtered_rows(sh: &gridcraft_model::Sheet, area: RangeRef) -> bool {
    let spans = sh.filter_row_spans();
    if spans.is_empty() {
        return false;
    }
    sh.rows
        .range(area.start.row..=area.end.row)
        .any(|(row, info)| info.hidden && spans.iter().any(|&(first, last)| *row >= first && *row <= last))
}

/// The parameters of a command, with `sets` written into them.
pub(crate) fn with(params: &Json, sets: &[(&str, Json)]) -> Json {
    let mut map = match params {
        Json::Object(o) => o.clone(),
        _ => serde_json::Map::new(),
    };
    for (key, value) in sets {
        map.insert((*key).to_string(), value.clone());
    }
    Json::Object(map)
}

/// The most cells one carried block holds. A bigger block is not carried: the op would be
/// bigger than the change it describes.
const MAX_CARRIED_CELLS: u64 = 100_000;

/// The cell as the other machine can write it: what it holds and the format it wears.
///
/// `None` when the cell holds something the op cannot carry: a picture, a Python cell, a value
/// that is not a number, or a format the op does not know.
fn cell_state(wb: &Workbook, sheet: usize, at: CellRef) -> Option<Json> {
    let sh = wb.sheet(sheet)?;
    // A picture in a cell is content the op cannot carry.
    if sh.cell_pictures.contains_key(&at) {
        return None;
    }
    let Some(cell) = sh.cell(at) else {
        // The cell is not there: the other machine clears it.
        return Some(Json::Null);
    };
    // A Python cell's code is not a formula.
    if cell.py.is_some() {
        return None;
    }
    let style = style_patch(wb, cell.style)?;
    let mut obj = serde_json::Map::new();
    if let Some(f) = &cell.formula {
        // The formula as it stands, already adjusted for the cell it is in.
        obj.insert("input".into(), json!(format!("={}", f.text)));
    } else {
        match &cell.value {
            Value::Empty => {}
            Value::Number(n) => {
                if !n.is_finite() {
                    return None;
                }
                obj.insert("value".into(), json!(n));
            }
            Value::Text(t) => {
                obj.insert("value".into(), json!(t.as_ref()));
            }
            Value::Bool(b) => {
                obj.insert("value".into(), json!(b));
            }
            Value::Error(e) => {
                obj.insert("error".into(), json!(e.as_str()));
            }
            Value::Array(_) => return None,
        }
    }
    obj.insert("style".into(), style);
    Some(Json::Object(obj))
}

/// The format of a cell as the op carries it: the attributes that differ from the workbook's own
/// default.
///
/// `None` when the format says more than the op carries (a border, an alignment, a font of its
/// own): the change is then not carried at all, rather than carried wrongly.
fn style_patch(wb: &Workbook, style: StyleId) -> Option<Json> {
    let default = wb.styles.get(StyleId::DEFAULT);
    let st = wb.styles.get(style);
    let mut obj = serde_json::Map::new();
    if st.num_fmt != default.num_fmt {
        obj.insert("numFmt".into(), json!(st.num_fmt.as_str()));
    }
    if st.font.bold != default.font.bold {
        obj.insert("bold".into(), json!(st.font.bold));
    }
    if st.font.italic != default.font.italic {
        obj.insert("italic".into(), json!(st.font.italic));
    }
    if st.font.color != default.font.color {
        let Color::Rgb(v) = st.font.color else { return None };
        obj.insert("fontColor".into(), json!(format!("#{v:06X}")));
    }
    if st.fill != default.fill {
        let (PatternType::Solid, Color::Rgb(v)) = (st.fill.pattern, st.fill.fg) else { return None };
        obj.insert("fillColor".into(), json!(format!("#{v:06X}")));
    }
    // The parts the op does not carry: the format has to be the default's in every other way.
    if st.font.name != default.font.name
        || st.font.size != default.font.size
        || st.font.underline != default.font.underline
        || st.font.strike != default.font.strike
        || st.font.vert != default.font.vert
        || st.font.charset != default.font.charset
        || st.font.family != default.font.family
        || st.font.minor != default.font.minor
        || st.font.outline != default.font.outline
        || st.borders != default.borders
        || st.align != default.align
        || st.protection != default.protection
        || st.dxf_stated != default.dxf_stated
    {
        return None;
    }
    Some(Json::Object(obj))
}

/// The cells of an area as the other machine can write them.
fn cells_of(wb: &Workbook, sheet: usize, area: RangeRef) -> Option<Vec<Json>> {
    let mut rows = Vec::new();
    for r in area.start.row..=area.end.row {
        let mut row = Vec::new();
        for c in area.start.col..=area.end.col {
            row.push(cell_state(wb, sheet, CellRef::new(r, c))?);
        }
        rows.push(Json::Array(row));
    }
    Some(rows)
}

/// The cells of an area as the other machine can write them: the cells the command changed, and
/// the cells it left as they are.
fn cells_of_changed(before: &Workbook, after: &Workbook, sheet: usize, area: RangeRef) -> Option<Vec<Json>> {
    let mut rows = Vec::new();
    for r in area.start.row..=area.end.row {
        let mut row = Vec::new();
        for c in area.start.col..=area.end.col {
            let at = CellRef::new(r, c);
            let was = before.sheet(sheet).and_then(|sh| sh.cell(at));
            let now = after.sheet(sheet).and_then(|sh| sh.cell(at));
            if same_content(was, now) {
                row.push(json!({"unchanged": true}));
            } else {
                row.push(cell_state(after, sheet, at)?);
            }
        }
        rows.push(Json::Array(row));
    }
    Some(rows)
}

/// Whether two cells hold the same thing.
fn same_content(a: Option<&Cell>, b: Option<&Cell>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.value == b.value && a.formula.as_ref().map(|f| f.text.as_str()) == b.formula.as_ref().map(|f| f.text.as_str())
        }
        _ => false,
    }
}

/// What a command that ran changed: the workbook and the selection as they were before it ran,
/// and the ones it left behind.
pub(crate) struct Change<'a> {
    /// The workbook before the command ran.
    pub before: &'a std::sync::Arc<Workbook>,
    /// The selection before the command ran.
    pub selection: &'a Selection,
    /// The workbook and the selection after the command ran.
    pub after: Option<(&'a Workbook, &'a Selection)>,
}

/// What a command that ran says about the change it made.
///
/// The workbook and the selection are as they were before the command ran: the command may have
/// changed both (a new sheet resets the selection), and the op has to describe the change as it
/// was made. `after` is the state the command left behind: a change the other machine cannot
/// work out for itself (a paste, a move, a flash fill) is described by the cells it left, not
/// by the parameters it ran with.
pub(crate) fn emission(change: &Change<'_>, id: &str, params: &Json, result: &Json) -> Emission {
    let (wb, selection, after) = (change.before.as_ref(), change.selection, change.after);
    if !carried(id) {
        return if local_only(id) { Emission::Silent } else { Emission::Unsupported(unsupported_reason(id)) };
    }
    let sheet = sheet_index(wb, params, matches!(id, "home.columnWidth" | "home.rowHeight"));
    let name = sheet_name(wb, sheet);
    match id {
        // Entering a cell: the cell and the sheet it went into.
        "cell.set" => {
            if params.get("array").and_then(Json::as_bool).unwrap_or(false) {
                return Emission::Unsupported(
                    "an array formula covers the selection, which the other machine does not have: the other machines need the whole file again."
                        .into(),
                );
            }
            let at = match params.get("cell").and_then(Json::as_str) {
                Some(t) => CellRef::parse(split_sheet(t).1).unwrap_or(selection.active),
                None => selection.active,
            };
            Emission::Op { id: id.into(), params: with(params, &[("cell", json!(at.a1())), ("sheet", json!(name))]), sheet: name }
        }
        // Writing a block of cells: the block it started at.
        "range.setValues" => {
            Emission::Op { id: id.into(), params: with(params, &[("range", json!(first_area(selection, params))), ("sheet", json!(name))]), sheet: name }
        }
        // Writing a block of cells as they are: the block, the cells and the sheet.
        "range.writeCells" => {
            let area = fill_area(selection, params);
            Emission::Op {
                id: id.into(),
                params: with(params, &[("range", json!(area.a1())), ("sheet", json!(name))]),
                sheet: name,
            }
        }
        // A paste, a move: the cells the paste wrote, as they stand now. The other machine has
        // no clipboard to read, so the state the paste left behind is what it is given.
        "edit.paste" | "edit.pasteSpecial" | "range.move" => {
            // Only the pastes that write cells are carried: a paste of formats alone, of notes
            // or of column widths says nothing about the cells.
            if id == "edit.pasteSpecial" {
                let what = str_param(params, "what").unwrap_or("all");
                if !matches!(what, "all" | "values" | "formulas") {
                    return Emission::Unsupported(format!(
                        "`{id}` pastes {what}, which the collaboration does not carry: the other machines need the whole file again."
                    ));
                }
            }
            let Some((after, after_selection)) = after else {
                return Emission::Unsupported(unsupported_reason(id));
            };
            let area = after_selection.current();
            if area.count() > MAX_CARRIED_CELLS {
                return Emission::Unsupported(format!(
                    "`{id}` writes {} cells, more than the collaboration carries: the other machines need the whole file again.",
                    area.count()
                ));
            }
            let Some(cells) = cells_of(after, sheet, area) else {
                return Emission::Unsupported(format!(
                    "`{id}` writes a cell the collaboration cannot carry (a picture, a Python cell or a format it does not know): the other machines need the whole file again."
                ));
            };
            let mut ops = Vec::new();
            // A cut empties the place the cells came from: the other machine empties it too.
            // The emptying comes first, as the cut does: the cells land on top of it.
            if let Some(cleared) = result.get("cleared") {
                let range = cleared.get("range").and_then(Json::as_str).unwrap_or_default();
                let sheet_name = cleared.get("sheet").and_then(Json::as_str).unwrap_or_default();
                let Some(cleared_area) = RangeRef::parse(range) else {
                    return Emission::Unsupported(format!("`{id}` does not say which cells it emptied: the other machines need the whole file again."));
                };
                let Some(index) = after.sheet_index(sheet_name) else {
                    return Emission::Unsupported(format!("`{id}` emptied cells on a sheet that is not there: the other machines need the whole file again."));
                };
                let Some(cells) = cells_of(after, index, cleared_area) else {
                    return Emission::Unsupported(format!(
                        "`{id}` writes a cell the collaboration cannot carry (a picture, a Python cell or a format it does not know): the other machines need the whole file again."
                    ));
                };
                ops.push(Emitted::new(
                    "range.writeCells",
                    json!({"sheet": sheet_name, "range": cleared_area.a1(), "cells": cells}),
                    sheet_name,
                ));
            }
            ops.push(Emitted::new("range.writeCells", json!({"sheet": name, "range": area.a1(), "cells": cells}), &name));
            Emission::Ops(ops)
        }
        // A flash fill: the cells it filled, as they stand now. The other machine has no pattern
        // to guess, so the state the fill left behind is what it is given.
        "edit.flashFill" => {
            let Some((after, _)) = after else {
                return Emission::Unsupported(unsupported_reason(id));
            };
            let Some(text) = result.get("range").and_then(Json::as_str) else {
                return Emission::Unsupported(format!("`{id}` does not say which cells it filled: the other machines need the whole file again."));
            };
            let Some(area) = RangeRef::parse(text) else {
                return Emission::Unsupported(format!("`{id}` does not say which cells it filled: the other machines need the whole file again."));
            };
            if area.count() > MAX_CARRIED_CELLS {
                return Emission::Unsupported(format!(
                    "`{id}` writes {} cells, more than the collaboration carries: the other machines need the whole file again.",
                    area.count()
                ));
            }
            let Some(cells) = cells_of_changed(wb, after, sheet, area) else {
                return Emission::Unsupported(format!(
                    "`{id}` writes a cell the collaboration cannot carry (a picture, a Python cell or a format it does not know): the other machines need the whole file again."
                ));
            };
            Emission::Op {
                id: "range.writeCells".into(),
                params: json!({"sheet": name, "range": area.a1(), "cells": cells}),
                sheet: name,
            }
        }
        // A fill of a direction (Fill Down, Fill Right, Fill Up, Fill Left): the area it filled,
        // with the line it comes from.
        "edit.fillDown" | "edit.fillRight" | "edit.fillUp" | "edit.fillLeft" => {
            // Whole rows or columns fill only where the sheet has content.
            let Some(mut area) = fill_area_of_sheet(wb, sheet, fill_area(selection, params)) else {
                return Emission::Silent;
            };
            // With one row or one column selected, the fill comes from the line above or beside
            // it (Excel behaviour): the area says which line that is.
            if id == "edit.fillDown" && area.height() == 1 {
                area.start.row = area.start.row.saturating_sub(1);
            }
            if id == "edit.fillRight" && area.width() == 1 {
                area.start.col = area.start.col.saturating_sub(1);
            }
            // The rows an applied filter hides are left as they are. The filter belongs to the
            // workbook, but the other machine may not have the same one, and it would fill
            // cells this machine did not.
            if wb.sheet(sheet).is_some_and(|sh| hides_filtered_rows(sh, area)) {
                return Emission::Unsupported(format!(
                    "`{id}` leaves the rows the filter hides as they are, and the other machine may not have the same filter: the other machines need the whole file again."
                ));
            }
            Emission::Op { id: id.into(), params: with(params, &[("range", json!(area.a1())), ("sheet", json!(name))]), sheet: name }
        }
        // The fill handle: the source it continues and the target it fills.
        "edit.autoFill" => {
            let source = match str_param(params, "source").and_then(RangeRef::parse) {
                Some(src) => src,
                None => fill_area(selection, params),
            };
            let Some(target) = str_param(params, "target").and_then(RangeRef::parse) else {
                return Emission::Unsupported(format!("`{id}` does not say which cells it fills: the other machines need the whole file again."));
            };
            let mode = str_param(params, "mode").unwrap_or("series");
            Emission::Op {
                id: id.into(),
                params: with(
                    params,
                    &[("source", json!(source.a1())), ("target", json!(target.a1())), ("mode", json!(mode)), ("sheet", json!(name))],
                ),
                sheet: name,
            }
        }
        // The series: the area it fills, the way it runs, and the numbers it steps by.
        "edit.fillSeries" => {
            let area = fill_area(selection, params);
            let rows = str_param(params, "direction").map(|d| d == "rows").unwrap_or(area.width() > area.height());
            let direction = if rows { "rows" } else { "columns" };
            let kind = str_param(params, "type").unwrap_or("linear");
            let step = f64_param(params, "step").unwrap_or(1.0);
            let unit = str_param(params, "dateUnit").unwrap_or("day");
            let mut sets: Vec<(&str, Json)> = vec![
                ("range", json!(area.a1())),
                ("direction", json!(direction)),
                ("type", json!(kind)),
                ("step", json!(step)),
                ("dateUnit", json!(unit)),
                ("sheet", json!(name.clone())),
            ];
            if let Some(stop) = f64_param(params, "stop") {
                sets.push(("stop", json!(stop)));
            }
            Emission::Op { id: id.into(), params: with(params, &sets), sheet: name }
        }
        // Filling a range with one input: the areas it fills and the input itself.
        "range.fill" => {
            let areas = fill_areas(selection, params);
            let input = str_param(params, "input").unwrap_or("");
            // The relative formulas of the input are adjusted from the cell that was active
            // here. The cell that is active on the other machine is not the same one, so a
            // fill with a formula is not carried: the origin is written out below, and the
            // engine reads it from the selection until it reads it from the op.
            if gridcraft_core::parse::starts_formula(input) {
                return Emission::Unsupported(format!(
                    "`{id}` adjusts its relative formulas from the cell that was active here ({}), and the cell that is active there is not the same one: the other machines need the whole file again.",
                    selection.active.a1()
                ));
            }
            // The rows an applied filter hides are left as they are: the other machine may not
            // have the same filter, and it would fill cells this machine did not.
            if wb.sheet(sheet).is_some_and(|sh| areas.iter().any(|area| hides_filtered_rows(sh, *area))) {
                return Emission::Unsupported(format!(
                    "`{id}` leaves the rows the filter hides as they are, and the other machine may not have the same filter: the other machines need the whole file again."
                ));
            }
            let range = areas.iter().map(|area| area.a1()).collect::<Vec<_>>().join(",");
            Emission::Op {
                id: id.into(),
                params: with(
                    params,
                    &[("range", json!(range)), ("input", json!(input)), ("origin", json!(selection.active.a1())), ("sheet", json!(name))],
                ),
                sheet: name,
            }
        }
        // Clearing: the areas it cleared.
        "edit.clearAll" | "edit.clearFormats" | "edit.clearContents" | "edit.clearComments" | "edit.clearHyperlinks" => {
            Emission::Op { id: id.into(), params: with(params, &[("range", json!(areas(selection, params))), ("sheet", json!(name))]), sheet: name }
        }
        // The font: the areas, and the state it set (a toggle reads this machine's cells).
        "home.bold" | "home.italic" | "home.underline" => {
            let mut sets: Vec<(&str, Json)> = vec![("range", json!(areas(selection, params))), ("sheet", json!(name.clone()))];
            if let Some(on) = result.get("on").and_then(Json::as_bool) {
                sets.push(("on", json!(on)));
            }
            if id == "home.underline" {
                sets.push(("style", json!(params.get("style").and_then(Json::as_str).unwrap_or("single"))));
            }
            Emission::Op { id: id.into(), params: with(params, &sets), sheet: name }
        }
        // The colour, the number format, the alignment: the areas.
        "home.fillColor" | "home.fontColor" | "home.numberFormat" | "home.alignLeft" | "home.alignCenter" | "home.alignRight" | "home.alignTop"
        | "home.alignMiddle" | "home.alignBottom" => {
            Emission::Op { id: id.into(), params: with(params, &[("range", json!(areas(selection, params))), ("sheet", json!(name))]), sheet: name }
        }
        // Inserting lines: the lines they went in at, and how many.
        "home.insertRows" | "home.insertColumns" => {
            let rows = id.ends_with("Rows");
            let (a, b) = insert_lines(selection, params, rows);
            let count = u32_param(params, "count").unwrap_or(b.saturating_sub(a).saturating_add(1)).max(1);
            let key = if rows { "rows" } else { "cols" };
            Emission::Op {
                id: id.into(),
                params: with(params, &[(key, json!(lines_text(&[(a, b)], rows))), ("count", json!(count)), ("sheet", json!(name))]),
                sheet: name,
            }
        }
        // Deleting lines: the lines that went.
        "home.deleteRows" | "home.deleteColumns" => {
            let rows = id.ends_with("Rows");
            let key = if rows { "rows" } else { "cols" };
            let mut sets: Vec<(&str, Json)> =
                vec![(key, json!(lines_text(&delete_lines(selection, params, rows), rows))), ("sheet", json!(name.clone()))];
            if let Some(count) = u32_param(params, "count") {
                sets.push(("count", json!(count)));
            }
            Emission::Op { id: id.into(), params: with(params, &sets), sheet: name }
        }
        // The size of the lines: the lines it sized.
        "home.columnWidth" | "home.rowHeight" => {
            let rows = id == "home.rowHeight";
            let key = if rows { "rows" } else { "cols" };
            let spans: Vec<(u32, u32)> = selection.ranges.iter().map(|r| if rows { (r.start.row, r.end.row) } else { (r.start.col, r.end.col) }).collect();
            Emission::Op { id: id.into(), params: with(params, &[(key, json!(lines_text(&spans, rows))), ("sheet", json!(name))]), sheet: name }
        }
        // Renaming a sheet: the sheet under its old name.
        "sheet.rename" => {
            let new_name = params.get("name").and_then(Json::as_str).unwrap_or_default().to_string();
            Emission::Op { id: id.into(), params: with(params, &[("sheet", json!(name.clone())), ("name", json!(new_name))]), sheet: name }
        }
        // Adding a sheet: the name it got, and where it went in.
        "home.insertSheet" => {
            let new_name = result.get("name").and_then(Json::as_str).unwrap_or_default().to_string();
            let mut sets: Vec<(&str, Json)> = vec![("name", json!(new_name.clone()))];
            if let Some(index) = result.get("index").and_then(Json::as_u64) {
                sets.push(("before", json!(index)));
            }
            Emission::Op { id: id.into(), params: with(params, &sets), sheet: new_name }
        }
        // Deleting a sheet: the sheet that went.
        "home.deleteSheet" => {
            Emission::Op { id: id.into(), params: with(params, &[("sheet", json!(name.clone()))]), sheet: name }
        }
        _ => Emission::Unsupported(unsupported_reason(id)),
    }
}
