//! Lowering: a script function's typed AST (gsc_syntax) to [`ir::Function`].
//!
//! Owner: task B. Covers every `Stmt`/`Expr` kind (DESIGN.md, "IR and lowering"); what cannot be
//! lowered becomes [`ir::Instr::Unsupported`] rather than an error, so the rest of the function
//! still runs. [`LowerError`] is for functions that cannot be lowered at all (no body, not a
//! function definition, a parse error inside).

use std::fmt;

use gsc_sema::{DefId, DefKind, Workspace};
use gsc_syntax::ast::{AstNode, FunctionDef};
use gsc_syntax::{LineIndex, TextSize};

use crate::ir;

/// Why a function could not be lowered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LowerError {
    pub def: DefId,
    /// The function name, for messages.
    pub name: String,
    /// 1-based line, 0 when not about one line.
    pub line: u32,
    pub message: String,
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line > 0 {
            write!(f, "{} (line {}): {}", self.name, self.line, self.message)
        } else {
            write!(f, "{}: {}", self.name, self.message)
        }
    }
}

impl std::error::Error for LowerError {}

/// Lower the function `def` (a function or method definition of the workspace).
pub fn lower(ws: &Workspace, def: DefId) -> Result<ir::Function, LowerError> {
    // Task B: implement. `function_syntax` finds the node, `line_of` gives instruction lines.
    let d = ws.def(def);
    Err(LowerError {
        def,
        name: d.name.clone(),
        line: 0,
        message: "lowering not implemented yet".to_owned(),
    })
}

/// The syntax node of a function or method definition (`None` for other kinds, or when the
/// node is not found).
pub fn function_syntax(ws: &Workspace, def: DefId) -> Option<FunctionDef> {
    let d = ws.def(def);
    if !matches!(d.kind, DefKind::Function | DefKind::Method) {
        return None;
    }
    ws.file(def.file)
        .syntax()
        .descendants()
        .filter_map(FunctionDef::cast)
        .find(|f| f.syntax().text_range() == d.range)
}

/// The 1-based line of `offset` in `text`, given the file's line index.
pub fn line_of(index: &LineIndex, text: &str, offset: TextSize) -> u32 {
    index.line_col(text, offset).line
}
