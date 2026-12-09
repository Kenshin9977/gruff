//! The intermediate representation: a flat, stack-based instruction list per script function, so
//! that a thread can be suspended anywhere (a `wait` inside a call inside an expression) and the
//! VM stays a simple loop.
//!
//! Shared contract between `lower.rs` (task B, producer) and `vm.rs` (task C, consumer). Every
//! stack effect below is normative: change one only with a note in both modules and README.md.
//!
//! Notation: `[a b] -> [c]` means the instruction pops `b` (top) then `a`, and pushes `c`.

use std::rc::Rc;

use gsc_sema::{DefId, FileId};

use crate::value::{BinOp, UnOp, Value};

/// A lowered script function.
#[derive(Clone, Debug)]
pub struct Function {
    pub def: DefId,
    /// The file the function is defined in (`def.file`), for traces.
    pub file: FileId,
    /// The name as defined (identifier case), `ns::name` not included.
    pub name: Rc<str>,
    /// The namespace in effect at the definition (from the workspace facts).
    pub ns: Rc<str>,
    /// Parameters, in order. Parameter `i` is local slot `i`.
    pub params: Vec<Param>,
    /// T8+ `...`: extra arguments go, as an array, into the local slot `params.len()` named
    /// `vararg`.
    pub vararg: bool,
    /// Every local slot's name: parameters first, then (vararg), then locals in first-write
    /// order, then hidden temporaries (names starting with `$`, e.g. `$keys0` for a foreach).
    /// Locals start Undefined.
    pub locals: Vec<Rc<str>>,
    pub code: Vec<Instr>,
    /// `lines[i]` is the 1-based source line of `code[i]` (same length as `code`).
    pub lines: Vec<u32>,
    /// The 1-based line of the definition (its first significant token).
    pub line: u32,
}

impl Function {
    /// The line of instruction `pc` (the function's line when out of range).
    pub fn line_at(&self, pc: usize) -> u32 {
        self.lines.get(pc).copied().unwrap_or(self.line)
    }

    /// The slot of a local by name (case-insensitive, as GSC identifiers).
    pub fn local(&self, name: &str) -> Option<u16> {
        self.locals
            .iter()
            .position(|l| l.eq_ignore_ascii_case(name))
            .map(|i| i as u16)
    }
}

/// A parameter.
#[derive(Clone, Debug)]
pub struct Param {
    pub name: Rc<str>,
    /// `&p` (T7+ by-reference parameter; the VM may treat it by value and note it).
    pub by_ref: bool,
    /// `p = default`. The default is computed by a prologue the lowerer emits at the start of
    /// `code`: `LoadLocal p; JumpIfDefined L; <default>; StoreLocal p; L:` (so the VM needs no
    /// special support).
    pub has_default: bool,
}

/// The implicit objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Global {
    Level,
    Game,
    Anim,
    /// T8+ `world`.
    World,
    /// `self` of the current frame.
    SelfObj,
}

impl Global {
    pub fn name(self) -> &'static str {
        match self {
            Global::Level => "level",
            Global::Game => "game",
            Global::Anim => "anim",
            Global::World => "world",
            Global::SelfObj => "self",
        }
    }
}

/// What a call calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Callee {
    /// `f()`, `ns::f()`, `path\file::f()`: resolved at run time by the linker
    /// ([`crate::link::Linker::resolve_call`]) from the calling function's definition, else a
    /// builtin, else Unknown("unresolved call <name>").
    Named { ns: Option<Rc<str>>, name: Rc<str> },
    /// `[[ f ]]()`: the function value is on the stack (see [`Instr::Call`]).
    Pointer,
}

/// `thread`, `childthread` or a plain call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallMode {
    Normal,
    /// `thread f()`: f runs at once until its first suspension; the caller then continues and
    /// gets Undefined (or f's result if it returned without suspending: profile
    /// `thread_call_result`).
    Thread,
    /// `childthread f()`: like Thread, and the child dies with its parent thread.
    ChildThread,
}

/// One instruction. Stack effects in the module doc's notation.
#[derive(Clone, Debug)]
pub enum Instr {
    /// `[] -> [v]`
    Const(Value),
    /// `[] -> [locals[i]]`
    LoadLocal(u16),
    /// `[v] -> []`, `locals[i] = v`
    StoreLocal(u16),
    /// `[v] -> []`
    Pop,
    /// `[v] -> [v v]`
    Dup,
    /// `[a b] -> [b a]`
    Swap,
    /// `[] -> [g]`
    LoadGlobal(Global),
    /// `[obj] -> [obj.name]`. Name already lower-case. `x.size` is [`Instr::Size`], not this.
    LoadField(Rc<str>),
    /// `[obj v] -> []`, `obj.name = v`.
    StoreField(Rc<str>),
    /// `[obj key] -> [obj[key]]`
    LoadIndex,
    /// `[obj key v] -> [obj']`: sets `obj[key] = v` and pushes the container, which is a NEW
    /// array when `obj` was Undefined (engine auto-creation). The lowerer then stores `obj'`
    /// back where `obj` came from (StoreLocal / StoreField / StoreIndex), or Pops it when `obj`
    /// was already an array reference that cannot have been Undefined.
    StoreIndex,
    /// `[x] -> [x.size]`: array entries, string length; Undefined otherwise.
    Size,
    /// `[a b] -> [a op b]`. `BinOp::And`/`Or` are never emitted (lowered to jumps).
    Bin(BinOp),
    /// `[v] -> [op v]`
    Un(UnOp),
    /// `[v] -> [0/1]`: `v is <type>` (T8+ `is defined`, `is true`, `is struct`...): the type
    /// name as written, lower-case.
    IsType(Rc<str>),
    /// Unconditional jump to the absolute instruction index.
    Jump(u32),
    /// `[c] -> []`, jump when `c` is false. On an Unknown truth: the request's `assume` for this
    /// `file:line`, else the thread stops ("condition unknown because <why>").
    JumpIfFalse(u32),
    /// `[c] -> []`, jump when `c` is true. Unknown truth: as [`Instr::JumpIfFalse`].
    JumpIfTrue(u32),
    /// `[v] -> []`, jump when `v` is not Undefined (parameter defaults, `??`, `?.`). Unknown:
    /// as [`Instr::JumpIfFalse`].
    JumpIfDefined(u32),
    /// `[v0 .. vn-1] -> [array]`, keys 0..n.
    MakeArray(u16),
    /// `[k0 v0 .. kn-1 vn-1] -> [array]`: T8+ keyed array literal.
    MakeArrayKeyed(u16),
    /// `[v0 .. vn-1] -> [struct]`: a closed struct with these fields (lower-case), in order.
    MakeStruct(Vec<Rc<str>>),
    /// `[x y z] -> [vector]`
    MakeVector,
    /// `[] -> [Func]`: `&name` / `&ns::name`, resolved at run time like [`Callee::Named`]
    /// (unresolved: `FuncRef::Unresolved`, an Unknown when called).
    FuncRef { ns: Option<Rc<str>>, name: Rc<str> },
    /// Stack, bottom to top: `self` (iff `has_self`), the function value (iff
    /// `Callee::Pointer`), then `argc` arguments in SOURCE order (arg 0 deepest). Pops all of
    /// them, pushes the result (Undefined for a thread call; see [`CallMode::Thread`]).
    /// Arguments are evaluated left to right (open question: the engine may evaluate right to
    /// left; noted in README.md).
    Call {
        target: Callee,
        argc: u8,
        mode: CallMode,
        has_self: bool,
    },
    /// Return Undefined.
    Return,
    /// `[v] -> ` return v.
    ReturnValue,
    /// `[t] -> []`: sleep `t` seconds, rounded up to whole server frames (at least one).
    Wait,
    /// `[n] -> []`: sleep `n` frames (`waitframe()`: the lowerer pushes `Const(Int(1))`).
    WaitFrame,
    /// `[t] -> []`: `waitrealtime t` (same as Wait on the virtual clock).
    WaitRealTime,
    /// `waittillframeend`: resume at the end of the current frame, after every thread runnable
    /// at this time.
    WaittillFrameEnd,
    /// `[self ev a1 .. an-1] -> []` with `argc = n` (event included): `self notify(ev, ...)`.
    Notify(u8),
    /// `[self ev1 .. evn] -> [result b1 .. bm]` with `events = n`, `binds = m`: wait for any
    /// of the events on `self`. On wake pushes `result` (T8+ waittill struct with `_notify` and
    /// the args, else Undefined) and then the first `m` notify arguments (Undefined-padded); the
    /// lowerer stores the bindings (top first: `bm` .. `b1`) and Pops `result` in statement
    /// position.
    Waittill { events: u8, binds: u8 },
    /// `[self ev match] -> [result b1 .. bm]`: `waittillmatch(ev, match)`, same pushes as
    /// [`Instr::Waittill`].
    WaittillMatch { binds: u8 },
    /// `[self ev1 .. evn] -> []`: end this thread when any of the events is notified on `self`
    /// (and when `self` is an entity that is deleted / notified "death").
    Endon(u8),
    /// foreach: `[array] -> [keys]`, a snapshot array of the keys (getarraykeys order), so that
    /// writes during the loop do not change the iteration. Non-array: an empty array, and a
    /// note.
    IterKeys,
    /// Not lowered (goto, profiler, class `new`, an unexpanded macro...): running it stops the
    /// thread with this reason. Lowering never fails for these, so the rest of the function
    /// still runs.
    Unsupported(Rc<str>),
}
