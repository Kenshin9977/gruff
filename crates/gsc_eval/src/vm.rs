//! The VM: runs lowered functions with GSC threads, a cooperative scheduler on a virtual clock,
//! notify / waittill / endon, and bounded fuel.
//!
//! Owner: task C. Consumes the IR as documented in `ir.rs` (stack effects are normative), calls
//! the [`Linker`] for script calls and [`crate::builtins::call_builtin`] for the rest.
//! Scheduling rules: DESIGN.md, "VM". The clock is `ctx.now_ms` (integer milliseconds, so frame
//! sums do not drift).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::rc::Rc;

use gsc_sema::Workspace;

use crate::api::{SimReport, SimRequest, TraceLine};
use crate::builtins::BuiltinCtx;
use crate::ir;
use crate::link::Linker;
use crate::value::Value;

/// A GSC thread id, dense in spawn order (the entry thread is 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThreadId(pub u32);

/// The identity of an object for events: [`Value::object_id`].
pub type ObjId = usize;

/// One call frame.
#[derive(Clone, Debug)]
pub struct Frame {
    pub func: Rc<ir::Function>,
    /// The next instruction.
    pub pc: usize,
    pub locals: Vec<Value>,
    /// The operand stack.
    pub stack: Vec<Value>,
    pub self_obj: Value,
    /// How the caller called this frame (a `Thread`/`ChildThread` frame is the bottom of its
    /// thread).
    pub mode: ir::CallMode,
}

/// What a thread is doing.
#[derive(Clone, Debug)]
pub enum ThreadState {
    /// In the scheduler queue.
    Ready,
    /// `wait`: in the scheduler queue until this time.
    Sleeping { until_ms: u64 },
    /// `waittill` / `waittillmatch` on `obj` for any of `events`.
    Waiting {
        obj: ObjId,
        /// For messages: "level", "self", "players[0]".
        obj_label: Rc<str>,
        events: Vec<Rc<str>>,
        /// `waittillmatch`: the first notify argument must equal this.
        match_value: Option<Value>,
        binds: u8,
    },
    /// `waittillframeend`: runs after every thread ready at the current time.
    EndOfFrame,
    /// Returned (bottom frame): its value.
    Done(Value),
    /// Stopped by an unknown branch, an unsupported instruction or a script error.
    Stopped { reason: String, line: u32 },
    /// Ended by an `endon` event or its parent's death (childthread).
    Killed { by: String },
}

/// A GSC thread: a stack of frames.
#[derive(Clone, Debug)]
pub struct Thread {
    pub id: ThreadId,
    pub frames: Vec<Frame>,
    pub state: ThreadState,
    /// For `childthread`: the parent; the child dies with it.
    pub parent: Option<ThreadId>,
    /// `endon` registrations: (object, event).
    pub endons: Vec<(ObjId, Rc<str>)>,
    /// Spawn order, the scheduler's tie-breaker.
    pub seq: u64,
}

/// The objects every function sees.
#[derive(Clone, Debug)]
pub struct Globals {
    pub level: Value,
    pub game: Value,
    pub anim: Value,
    pub world: Value,
}

/// The simulator.
pub struct Vm<'ws> {
    pub linker: Linker<'ws>,
    /// The builtins' view: clock, rng, dvars, inputs, unknown log.
    pub ctx: BuiltinCtx,
    pub globals: Option<Globals>,
    pub threads: Vec<Thread>,
    /// Ready and sleeping threads: (wake time ms, spawn seq, thread).
    pub queue: BinaryHeap<Reverse<(u64, u64, ThreadId)>>,
    /// Threads at `waittillframeend`, in order.
    pub end_of_frame: Vec<ThreadId>,
    /// Waiters by (object, event), FIFO.
    pub waiters: HashMap<(ObjId, Rc<str>), Vec<ThreadId>>,
    /// Endon registrations by (object, event).
    pub endons: HashMap<(ObjId, Rc<str>), Vec<ThreadId>>,
    pub steps: u64,
    pub trace: Vec<TraceLine>,
    pub notes: Vec<String>,
    next_seq: u64,
}

impl<'ws> Vm<'ws> {
    pub fn new(ws: &'ws Workspace) -> Vm<'ws> {
        Vm {
            linker: Linker::new(ws),
            ctx: BuiltinCtx::default(),
            globals: None,
            threads: Vec::new(),
            queue: BinaryHeap::new(),
            end_of_frame: Vec::new(),
            waiters: HashMap::new(),
            endons: HashMap::new(),
            steps: 0,
            trace: Vec::new(),
            notes: Vec::new(),
            next_seq: 0,
        }
    }

    /// Run `req` once, resetting the per-run state first (the linker cache is kept, so Monte
    /// Carlo runs in [`crate::simulate`] reuse one `Vm`).
    pub fn run(&mut self, req: &SimRequest) -> SimReport {
        // Task C: implement.
        self.next_seq = 0;
        let entry = self.linker.ws.def(req.entry).qualified();
        match self.linker.function(req.entry) {
            Ok(_) => SimReport::stopped(&entry, "the VM is not implemented yet"),
            Err(e) => SimReport::stopped(&entry, e.to_string()),
        }
    }
}
