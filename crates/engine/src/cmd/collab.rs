//! Collaboration: the read-only mode a host page turns on for a viewer.
//!
//! The mode belongs to the session, not to a workbook: while it is on, every command that would
//! change the workbook is refused ([`Session::execute`]), and the ones that only look, move the
//! view or the selection still run.

use serde_json::{Value as Json, json};

use super::{CommandSpec, EngineError, Result, always, bool_param, cmd};
use crate::Session;

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        query "collab.setReadOnly",
        "Read Only",
        [],
        None,
        "{on?: bool} (without `on` it turns the mode the other way) → {on}: the workbook is read-only, so every command that would change it is refused",
        always,
        set_read_only
    )]
}

/// Turns the read-only mode on or off.
///
/// The flag is a state of the session, so it is only set between commands: a command that runs
/// now (a macro, a script) would leave the workbook half changed if the mode turned on in the
/// middle of it. The command is never refused by the mode it sets.
fn set_read_only(s: &mut Session, p: &Json) -> Result<Json> {
    // A command run by another command (a macro's step, a script's step) is one level deeper.
    if s.depth() > 1 {
        return Err(EngineError::Other(
            "The read-only mode cannot be turned on or off while a command is running.".into(),
        ));
    }
    let on = bool_param(p, "on").unwrap_or(!s.is_read_only());
    s.set_read_only(on);
    Ok(json!({ "on": on }))
}
