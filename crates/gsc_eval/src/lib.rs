//! Partial evaluation and simulation of GSC functions, outside the engine. Design: `DESIGN.md`
//! in this crate; module ownership and contracts: `README.md`.
//!
//! - [`constants`]: constant propagation over one function, no execution.
//! - [`simulate`]: run one entry function on a virtual clock, with threads, events and fuel.
//! - [`sim_interest`]: a cheap static score of how much a function is worth simulating.
//!
//! Calls resolve through the gruff [`Workspace`]; engine builtins come from a stub table; what
//! the engine would provide is an input or an [`Value::Unknown`] that says why. Nothing but GSC
//! semantics on values runs: no file, process or network access.

pub mod api;
pub mod builtins;
pub mod consts;
pub mod interest;
pub mod ir;
pub mod link;
pub mod lower;
pub mod value;
pub mod vm;

use gsc_sema::{DefId, Workspace};

pub use api::{
    Assumption, AssumptionKind, ConstLine, ConstReport, ConstValue, Inputs, Limit, LoopTiming,
    MonteCarlo, Outcome, Players, ScheduledNotify, SimReport, SimRequest, Stats, TraceLine,
    UnknownBranch, WaitingThread,
};
pub use builtins::{BuiltinCtx, BuiltinResult};
pub use interest::{sim_interest, Interest};
pub use link::{find_function, Linker};
pub use lower::{lower, LowerError};
pub use value::{BinOp, Truth, UnOp, Value};
pub use vm::Vm;

/// Level 1: constant propagation over the function `def` (no execution).
pub fn constants(ws: &Workspace, def: DefId) -> ConstReport {
    consts::constants(ws, def)
}

/// [`constants`] with a server frame of `frame_s` seconds (waits round up to whole frames).
pub fn constants_with_frame(ws: &Workspace, def: DefId, frame_s: f64) -> ConstReport {
    consts::constants_with_frame(ws, def, frame_s)
}

/// Level 2: run `req.entry` and report. `req.runs > 1`: Monte Carlo (one run per seed, the
/// report carries the distributions in `monte_carlo`).
pub fn simulate(ws: &Workspace, req: &SimRequest) -> SimReport {
    Vm::new(ws).simulate(req)
}
