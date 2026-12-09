//! Level 1: constant propagation over one function, without running it.
//!
//! Owner: task A. Works on the AST directly (not the IR), so it does not depend on lowering. For
//! each assignment to a local and each `level.x` / `self.x` field write: the value when known
//! (literals, arithmetic of known values via [`crate::value::binary`], locals set before); a
//! local written inside a loop is "varies (in loop at line N)". Also reports loop timing (waits
//! with known durations inside loops).

use gsc_sema::{DefId, Workspace};

use crate::api::ConstReport;

/// Constant propagation over the function `def`.
pub fn constants(ws: &Workspace, def: DefId) -> ConstReport {
    // Task A: implement.
    let d = ws.def(def);
    ConstReport {
        function: d.qualified(),
        file: ws.file(def.file).meta.rel.clone(),
        notes: vec!["constant propagation not implemented yet".to_owned()],
        ..ConstReport::default()
    }
}
