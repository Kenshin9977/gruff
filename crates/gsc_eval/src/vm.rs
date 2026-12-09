//! The VM: runs lowered functions with GSC threads, a cooperative scheduler on a virtual clock,
//! notify / waittill / endon, and bounded fuel.
//!
//! Owner: task C. Consumes the IR as documented in `ir.rs` (stack effects are normative), calls
//! the [`Linker`] for script calls and [`crate::builtins::call_builtin`] for the rest.
//! Scheduling rules: DESIGN.md, "VM". The clock is `ctx.now_ms` (integer milliseconds, so frame
//! sums do not drift).

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::rc::Rc;

use gsc_sema::{DefId, FileId, Workspace};
use indexmap::IndexMap;

use crate::api::{
    Assumption, AssumptionKind, Limit, MonteCarlo, Outcome, Players, Repeat, SimReport, SimRequest,
    Stats, TraceLine, UnknownBranch, WaitingThread,
};
use crate::builtins::{self, BuiltinCtx, BuiltinResult};
use crate::ir::{self, CallMode, Callee, Global, Instr};
use crate::link::Linker;
use crate::value::{self, EntityKind, FuncRef, GscArray, Key, Semantics, Truth, Value};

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
    /// Defaults mode: where the Undefined values at these operand stack positions were read.
    pub origins: Vec<(usize, Rc<Origin>)>,
}

/// Where an Undefined on the operand stack was read from (defaults mode): its path for
/// messages, and its parent so that writing a field on it can create it.
#[derive(Debug)]
pub struct Origin {
    /// `None`: not creatable (read by index).
    pub parent: Option<Parent>,
    pub name: Rc<str>,
    pub path: String,
}

/// The parent of an [`Origin`]: an object, or an Undefined read from somewhere itself.
#[derive(Clone, Debug)]
pub enum Parent {
    Obj(Value),
    Undef(Rc<Origin>),
}

/// What a thread is doing.
#[derive(Clone, Debug)]
pub enum ThreadState {
    /// Executing (possibly paused inside a nested notify or thread start).
    Running,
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
    Stopped {
        reason: String,
        file: FileId,
        line: u32,
    },
    /// Ended by an `endon` event or its parent's death (childthread).
    Killed { by: String },
}

impl ThreadState {
    /// Not finished (running, queued or waiting).
    pub fn alive(&self) -> bool {
        !matches!(
            self,
            ThreadState::Done(_) | ThreadState::Stopped { .. } | ThreadState::Killed { .. }
        )
    }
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
    /// Spawn order.
    pub seq: u64,
    /// The queue sequence of this thread's live queue entry (stale entries are skipped).
    pub queued: Option<u64>,
}

/// The objects every function sees.
#[derive(Clone, Debug)]
pub struct Globals {
    pub level: Value,
    pub game: Value,
    pub anim: Value,
    pub world: Value,
}

/// What a queue entry wakes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Task {
    Thread(ThreadId),
    /// `req.notify_at[i]` (when its target resolved).
    Notify(u32),
}

/// Extra builtins tried before the stub table (embedders, tests); `NotABuiltin` falls through.
pub type HostFn = Box<dyn FnMut(&str, Option<&Value>, &[Value], &mut BuiltinCtx) -> BuiltinResult>;

/// Per-run settings taken from the request.
#[derive(Clone, Debug, Default)]
struct RunCfg {
    frame_ms: u64,
    max_time_ms: u64,
    max_steps: u64,
    max_depth: usize,
    max_threads: usize,
    assume: BTreeMap<String, bool>,
    sem: Semantics,
    trace_repeat: u32,
    watch: Vec<String>,
    skip: Vec<(String, Option<Value>)>,
    defaults: bool,
    branch: UnknownBranch,
    entry: Option<DefId>,
}

/// Trace folding state of one (file, line, target) key.
#[derive(Default)]
struct Fold {
    count: u32,
    slots: Vec<usize>,
}

/// The simulator.
pub struct Vm<'ws> {
    pub linker: Linker<'ws>,
    /// The builtins' view: clock, rng, dvars, inputs, unknown log.
    pub ctx: BuiltinCtx,
    pub globals: Option<Globals>,
    pub threads: Vec<Thread>,
    /// Sleeping threads and scheduled notifies: (wake time ms, queue seq, task); FIFO on ties.
    pub queue: BinaryHeap<Reverse<(u64, u64, Task)>>,
    /// Threads at `waittillframeend`, in order.
    pub end_of_frame: Vec<ThreadId>,
    /// Waiters by (object, event), FIFO.
    pub waiters: HashMap<(ObjId, Rc<str>), Vec<ThreadId>>,
    /// Endon registrations by (object, event).
    pub endons: HashMap<(ObjId, Rc<str>), Vec<ThreadId>>,
    pub steps: u64,
    pub notes: Vec<String>,
    /// See [`HostFn`].
    pub host: Option<HostFn>,
    next_seq: u64,
    cfg: RunCfg,
    limit: Option<Limit>,
    live: usize,
    trace: Vec<Option<TraceLine>>,
    folds: HashMap<(FileId, u32, String), Fold>,
    /// Paths of objects reachable from the globals ("level", "self", "level.a"): trace targets.
    paths: HashMap<ObjId, Rc<str>>,
    level_writes: IndexMap<String, Value>,
    unknowns: Vec<String>,
    entry_locals: Option<(Rc<ir::Function>, Vec<Value>)>,
    entry_returned_at: Option<u64>,
    scheduled: Vec<(Value, Rc<str>, Vec<Value>)>,
    /// Calls not run because of `req.skip`, by name, counted.
    skipped: IndexMap<String, u32>,
    /// Threads other than the entry that stopped, by (file:line, reason).
    thread_stops: IndexMap<(String, String), Vec<u32>>,
    /// Defaults mode's guesses by key.
    assumptions: IndexMap<String, Assumption>,
}

enum Target {
    Script(DefId, Rc<str>),
    Builtin(Rc<str>),
    Result(Value),
}

fn new_array(a: GscArray) -> Value {
    Value::Array(Rc::new(RefCell::new(a)))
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
            notes: Vec::new(),
            host: None,
            next_seq: 0,
            cfg: RunCfg::default(),
            limit: None,
            live: 0,
            trace: Vec::new(),
            folds: HashMap::new(),
            paths: HashMap::new(),
            level_writes: IndexMap::new(),
            unknowns: Vec::new(),
            entry_locals: None,
            entry_returned_at: None,
            scheduled: Vec::new(),
            skipped: IndexMap::new(),
            thread_stops: IndexMap::new(),
            assumptions: IndexMap::new(),
        }
    }

    /// Run `req`: once, or `req.runs` times (Monte Carlo, seeds `seed`, `seed + 1`...) with the
    /// distributions in `monte_carlo` and the details of the first run.
    pub fn simulate(&mut self, req: &SimRequest) -> SimReport {
        if req.runs <= 1 {
            return self.run(req);
        }
        let base = req.seed.unwrap_or(0);
        let mut first: Option<SimReport> = None;
        let mut times = Vec::new();
        let mut series: IndexMap<String, Vec<f64>> = IndexMap::new();
        let mut outcomes: IndexMap<String, u32> = IndexMap::new();
        for i in 0..req.runs {
            let mut r = req.clone();
            r.seed = Some(base.wrapping_add(u64::from(i)));
            r.runs = 1;
            let rep = self.run(&r);
            times.push(rep.time_s);
            for (name, v) in final_values(&rep) {
                if let Some(x) = v.as_f64() {
                    series.entry(name).or_default().push(x);
                }
            }
            *outcomes.entry(outcome_label(&rep.outcome)).or_default() += 1;
            if first.is_none() {
                first = Some(rep);
            }
        }
        let mut rep = first.expect("runs > 1");
        rep.notes.push(format!(
            "Monte Carlo: {} runs, seeds {base}..={}; trace and final state are from seed {base}",
            req.runs,
            base.wrapping_add(u64::from(req.runs) - 1)
        ));
        rep.monte_carlo = Some(MonteCarlo {
            runs: req.runs,
            time_s: stats(&mut times),
            watched: series
                .into_iter()
                .map(|(k, mut v)| (k, stats(&mut v)))
                .collect(),
            outcomes: outcomes.into_iter().collect(),
        });
        rep
    }

    /// Run `req` once, resetting the per-run state first (the linker cache is kept, so Monte
    /// Carlo runs reuse one `Vm`).
    pub fn run(&mut self, req: &SimRequest) -> SimReport {
        let req = &fresh_copy(req);
        self.reset(req);
        let entry_name = self.linker.ws.def(req.entry).qualified();
        let f = match self.linker.function(req.entry) {
            Ok(f) => f,
            Err(e) => return SimReport::stopped(&entry_name, e.to_string()),
        };
        let self_obj = self.setup_globals(req);
        for (i, n) in req.notify_at.iter().enumerate() {
            match self.resolve_path(&n.target.to_ascii_lowercase(), &self_obj) {
                Some(obj) if obj.object_id().is_some() => {
                    self.scheduled
                        .push((obj, n.event.as_str().into(), n.args.clone()));
                    let at = (n.at_s.max(0.0) * 1000.0).round() as u64;
                    let seq = self.bump();
                    let task = Task::Notify(self.scheduled.len() as u32 - 1);
                    self.queue.push(Reverse((at, seq, task)));
                }
                _ => self.notes.push(format!(
                    "notify_at[{i}]: {} is not an object; notify \"{}\" ignored",
                    n.target, n.event
                )),
            }
        }
        let locals = self.bind_args(&f, req.args.clone());
        let tid = self.spawn(None);
        self.th(tid).frames.push(Frame {
            func: f,
            pc: 0,
            locals,
            stack: Vec::new(),
            self_obj,
            mode: CallMode::Normal,
            origins: Vec::new(),
        });
        self.run_thread(tid);
        self.schedule_loop();
        self.report(entry_name)
    }

    fn reset(&mut self, req: &SimRequest) {
        let frame_ms = ((req.frame_s * 1000.0).round() as u64).max(1);
        self.cfg = RunCfg {
            frame_ms,
            max_time_ms: (req.max_time_s.max(0.0) * 1000.0).round() as u64,
            max_steps: req.max_steps,
            max_depth: req.max_depth.max(1) as usize,
            max_threads: req.max_threads.max(1) as usize,
            assume: req.assume.clone(),
            sem: req.semantics,
            trace_repeat: req.trace_repeat.max(1),
            watch: req.watch.iter().map(|w| w.to_ascii_lowercase()).collect(),
            skip: req
                .skip
                .iter()
                .map(|(w, v)| (w.to_ascii_lowercase(), v.clone()))
                .collect(),
            defaults: req.defaults,
            branch: req.on_unknown_branch,
            entry: Some(req.entry),
        };
        self.skipped.clear();
        self.assumptions.clear();
        self.thread_stops.clear();
        self.ctx = BuiltinCtx::for_request(self.linker.ws, req);
        self.ctx.frame_s = frame_ms as f64 / 1000.0;
        self.globals = None;
        self.threads.clear();
        self.queue.clear();
        self.end_of_frame.clear();
        self.waiters.clear();
        self.endons.clear();
        self.steps = 0;
        self.notes.clear();
        self.next_seq = 0;
        self.limit = None;
        self.live = 0;
        self.trace.clear();
        self.folds.clear();
        self.paths.clear();
        self.level_writes.clear();
        self.unknowns.clear();
        self.entry_locals = None;
        self.entry_returned_at = None;
        self.scheduled.clear();
    }

    /// Builds level/game/anim/world, the players and `self` from the request; returns `self`.
    fn setup_globals(&mut self, req: &SimRequest) -> Value {
        let g = Globals {
            level: Value::new_open("level"),
            game: Value::new_open("game"),
            anim: Value::new_open("anim"),
            world: Value::new_open("world"),
        };
        let self_obj = req
            .self_obj
            .clone()
            .unwrap_or_else(|| Value::new_open("self"));
        for (v, p) in [
            (&g.level, "level"),
            (&g.game, "game"),
            (&g.anim, "anim"),
            (&g.world, "world"),
            (&self_obj, "self"),
        ] {
            self.register_path(v, p);
        }
        let player = |i: usize, f: Option<&Rc<RefCell<value::Fields>>>| {
            let f = f.cloned().unwrap_or_else(|| {
                Rc::new(RefCell::new(value::Fields::open(&format!("players[{i}]"))))
            });
            {
                let mut f = f.borrow_mut();
                f.open = true;
                f.label = format!("players[{i}]").into();
            }
            Value::Entity(f, EntityKind::Player)
        };
        // The objects `BuiltinCtx::for_request` built (`players_from_inputs`): `getplayers()`,
        // `level.players` and a `"self": "players[N]"` are the same objects.
        let players: Vec<Value> = self
            .ctx
            .players
            .iter()
            .enumerate()
            .map(|(i, v)| match v {
                Value::Struct(f) => player(i, Some(f)),
                Value::Entity(f, _) => {
                    {
                        let mut f = f.borrow_mut();
                        f.open = true;
                        f.label = format!("players[{i}]").into();
                    }
                    v.clone()
                }
                v => v.clone(),
            })
            .collect();
        for (i, p) in players.iter().enumerate() {
            self.register_paths_deep(p, &format!("players[{i}]"), 3);
        }
        if req.inputs.players.is_some() {
            let arr = new_array(GscArray::from_values(players.iter().cloned()));
            self.register_path(&arr, "level.players");
            if let Some(f) = g.level.fields() {
                f.borrow_mut().set("players".into(), arr);
            }
        }
        self.ctx.players = players;
        for (path, v) in &req.inputs.paths {
            let path = path.to_ascii_lowercase();
            let names: Vec<&str> = path.split('.').collect();
            let root = match names[0] {
                "level" => g.level.clone(),
                "game" => g.game.clone(),
                "anim" => g.anim.clone(),
                "world" => g.world.clone(),
                "self" => self_obj.clone(),
                _ => {
                    self.notes.push(format!(
                        "input {path} ignored: not under level/game/anim/world/self"
                    ));
                    continue;
                }
            };
            let Some((last, inner)) = names[1..].split_last() else {
                continue;
            };
            let mut obj = root;
            let mut prefix = names[0].to_owned();
            for n in inner {
                prefix = format!("{prefix}.{n}");
                let Some(f) = obj.fields().cloned() else {
                    break;
                };
                let existing = f.borrow().map.get(*n).cloned();
                obj = match existing {
                    Some(v @ (Value::Struct(_) | Value::Entity(..))) => v,
                    _ => {
                        let o = Value::new_open(&prefix);
                        f.borrow_mut().set((*n).into(), o.clone());
                        self.register_path(&o, &prefix);
                        o
                    }
                };
            }
            match obj.fields() {
                Some(f) => {
                    f.borrow_mut().set((*last).into(), v.clone());
                    self.register_paths_deep(v, &format!("{prefix}.{last}"), 3);
                }
                None => self
                    .notes
                    .push(format!("input {path} ignored: parent not an object")),
            }
        }
        self.globals = Some(g);
        self_obj
    }

    /// `"level"`, `"self"`, `"players[0]"`, `"level.foo.bar"` -> the value.
    fn resolve_path(&self, path: &str, self_obj: &Value) -> Option<Value> {
        let g = self.globals.as_ref()?;
        let mut parts = path.split('.');
        let mut v = match parts.next()? {
            "level" => g.level.clone(),
            "game" => g.game.clone(),
            "anim" => g.anim.clone(),
            "world" => g.world.clone(),
            "self" => self_obj.clone(),
            h => {
                let i: usize = h
                    .strip_prefix("players[")?
                    .strip_suffix(']')?
                    .parse()
                    .ok()?;
                self.ctx.players.get(i)?.clone()
            }
        };
        for p in parts {
            let next = v.fields()?.borrow().map.get(p).cloned()?;
            v = next;
        }
        Some(v)
    }

    /// [`Vm::register_path`] for `v` and, `depth` levels down, its elements (`path[k]`) and
    /// fields (`path.f`): writes into input objects are traced under their input path.
    fn register_paths_deep(&mut self, v: &Value, path: &str, depth: u32) {
        let Some(id) = v.object_id() else {
            return;
        };
        if self.paths.contains_key(&id) {
            return;
        }
        self.register_path(v, path);
        if depth == 0 {
            return;
        }
        let children: Vec<(String, Value)> = match v {
            Value::Array(a) => a
                .borrow()
                .entries
                .iter()
                .map(|(k, x)| {
                    (
                        format!("{path}[{}]", value::display(&k.to_value())),
                        x.clone(),
                    )
                })
                .collect(),
            Value::Struct(f) | Value::Entity(f, _) => f
                .borrow()
                .map
                .iter()
                .map(|(k, x)| (format!("{path}.{k}"), x.clone()))
                .collect(),
            _ => Vec::new(),
        };
        for (p, x) in children {
            self.register_paths_deep(&x, &p, depth - 1);
        }
    }

    fn register_path(&mut self, v: &Value, path: &str) {
        if let Some(id) = v.object_id() {
            self.paths.entry(id).or_insert_with(|| path.into());
        }
    }

    fn bump(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    fn spawn(&mut self, parent: Option<ThreadId>) -> ThreadId {
        let id = ThreadId(self.threads.len() as u32);
        self.threads.push(Thread {
            id,
            frames: Vec::new(),
            state: ThreadState::Running,
            parent,
            endons: Vec::new(),
            seq: u64::from(id.0),
            queued: None,
        });
        self.live += 1;
        id
    }

    /// Locals of a new frame: missing arguments Undefined, extra ones dropped (or `vararg`).
    fn bind_args(&mut self, f: &ir::Function, mut args: Vec<Value>) -> Vec<Value> {
        let np = f.params.len();
        let n = f.locals.len().max(np + usize::from(f.vararg));
        let mut locals = vec![Value::Undefined; n];
        if f.params.iter().any(|p| p.by_ref) {
            self.note(format!(
                "{}: by-reference parameters treated by value",
                f.name
            ));
        }
        if f.vararg {
            let extra = if args.len() > np {
                args.split_off(np)
            } else {
                Vec::new()
            };
            locals[np] = new_array(GscArray::from_values(extra));
        }
        args.truncate(np);
        for (i, a) in args.into_iter().enumerate() {
            locals[i] = a;
        }
        locals
    }

    fn note(&mut self, s: String) {
        if !self.notes.contains(&s) {
            self.notes.push(s);
        }
    }

    fn unknown(&mut self, why: &str) {
        if !self.unknowns.iter().any(|u| u == why) {
            self.unknowns.push(why.to_owned());
        }
    }

    fn th(&mut self, tid: ThreadId) -> &mut Thread {
        &mut self.threads[tid.0 as usize]
    }

    fn alive(&self, tid: ThreadId) -> bool {
        self.threads[tid.0 as usize].state.alive()
    }

    fn frame(&mut self, tid: ThreadId) -> &mut Frame {
        self.th(tid)
            .frames
            .last_mut()
            .expect("a running thread has a frame")
    }

    fn push(&mut self, tid: ThreadId, v: Value) {
        self.frame(tid).stack.push(v);
    }

    fn pop(&mut self, tid: ThreadId) -> Value {
        let fr = self.frame(tid);
        let v = fr.stack.pop().unwrap_or(Value::Undefined);
        if !fr.origins.is_empty() {
            let n = fr.stack.len();
            fr.origins.retain(|(p, _)| *p < n);
        }
        v
    }

    fn popn(&mut self, tid: ThreadId, n: usize) -> Vec<Value> {
        let fr = self.frame(tid);
        let at = fr.stack.len().saturating_sub(n);
        fr.origins.retain(|(p, _)| *p < at);
        let mut v = fr.stack.split_off(at);
        while v.len() < n {
            v.insert(0, Value::Undefined);
        }
        v
    }

    /// Defaults mode: push an Undefined read from `origin`.
    fn push_undef(&mut self, tid: ThreadId, origin: Option<Origin>) {
        let fr = self.frame(tid);
        if let Some(o) = origin {
            fr.origins.push((fr.stack.len(), Rc::new(o)));
        }
        fr.stack.push(Value::Undefined);
    }

    /// Defaults mode: the origin of the operand `depth` places below the top of the stack.
    fn origin_at(&mut self, tid: ThreadId, depth: usize) -> Option<Rc<Origin>> {
        if !self.cfg.defaults {
            return None;
        }
        let fr = self.frame(tid);
        let pos = fr.stack.len().checked_sub(depth + 1)?;
        let o = fr.origins.iter().rev().find(|(p, _)| *p == pos)?;
        Some(o.1.clone())
    }

    /// Defaults mode: record (or count again) the guess `key`; `make` gives its text and fix.
    fn assumed(
        &mut self,
        tid: ThreadId,
        kind: AssumptionKind,
        key: &str,
        make: impl FnOnce(&Self) -> (String, String),
    ) {
        let in_entry = self.threads[tid.0 as usize]
            .frames
            .last()
            .is_some_and(|f| Some(f.func.def) == self.cfg.entry);
        if let Some(a) = self.assumptions.get(key) {
            // First made in a callee, now in the entry: it ranks with the entry's, there.
            let at = (in_entry && !a.in_entry).then(|| {
                let (file, line) = self.here(tid);
                self.at(file, line)
            });
            let a = self.assumptions.get_mut(key).expect("present");
            a.uses += 1;
            if let Some(at) = at {
                a.in_entry = true;
                a.at = at;
            }
            return;
        }
        let (file, line) = self.here(tid);
        let (text, fix) = make(self);
        let a = Assumption {
            key: key.to_owned(),
            at: self.at(file, line),
            text,
            fix,
            in_entry,
            kind,
            uses: 1,
        };
        self.assumptions.insert(key.to_owned(), a);
    }

    /// `"line N"` in the entry's file, else `"<rel>:N"`.
    fn at(&self, file: FileId, line: u32) -> String {
        if self.cfg.entry.is_some_and(|e| e.file == file) {
            format!("line {line}")
        } else {
            format!("{}:{line}", self.rel(file))
        }
    }

    /// The path of a game object for messages: its trace path, else its label.
    fn obj_path(&self, obj: &Value) -> String {
        if let Some(p) = obj.object_id().and_then(|id| self.paths.get(&id)) {
            return p.to_string();
        }
        obj.fields()
            .map(|f| f.borrow().label.to_string())
            .unwrap_or_else(|| obj.type_name().to_owned())
    }

    /// The request fragment that gives the game value at `path`.
    fn fix_for(&self, path: &str) -> String {
        if path == "level.players" {
            let fields = self
                .cfg
                .entry
                .and_then(|e| self.linker.cached(e))
                .map(|f| player_fields(&f))
                .unwrap_or_default();
            if fields.is_empty() {
                return "\"players\": N or [{...}, ...]".to_owned();
            }
            let f: Vec<String> = fields.iter().map(|f| format!("\"{f}\": ...")).collect();
            return format!(
                "\"players\": [{{{}}}, ...] (the player fields the entry reads)",
                f.join(", ")
            );
        }
        if let Some(rest) = path.strip_prefix("players[") {
            if let Some((i, field)) = rest.split_once("].") {
                return format!("\"players\": [{{\"{field}\": ...}}, ...] (entry {i})");
            }
        }
        let root = path.split(['.', '[']).next().unwrap_or("");
        if ["level", "self", "game", "anim", "world"].contains(&root) {
            format!("\"inputs\": {{\"{path}\": ...}}")
        } else {
            format!("{path} as input (ents, self or players)")
        }
    }

    /// Read field `name` of the struct or entity `obj`. Defaults mode: an unset field of an
    /// open object reads Undefined (an assumption); the second value is then its origin.
    fn read_field(
        &mut self,
        tid: ThreadId,
        obj: &Value,
        name: &Rc<str>,
    ) -> (Value, Option<Origin>) {
        let Some(f) = obj.fields() else {
            return (Value::Undefined, None);
        };
        let (v, open) = {
            let b = f.borrow();
            (b.map.get(&**name).cloned(), b.open)
        };
        match v {
            Some(v) => (v, None),
            None if open && self.cfg.defaults => {
                let path = format!("{}.{name}", self.obj_path(obj));
                self.assumed(tid, AssumptionKind::Value, &path, |vm| {
                    let to = if path.starts_with("players[") || path == "level.players" {
                        "\"players\""
                    } else {
                        "inputs"
                    };
                    (
                        format!(
                            "{path} assumed undefined (not set by the simulated code; give it \
                             in {to} to change)"
                        ),
                        vm.fix_for(&path),
                    )
                });
                let origin = Origin {
                    parent: Some(Parent::Obj(obj.clone())),
                    name: name.clone(),
                    path,
                };
                (Value::Undefined, Some(origin))
            }
            None => (f.borrow().get(name), None),
        }
    }

    /// Defaults mode: read `.name` (or `[name]`: `index`) of an Undefined whose origin may be
    /// known: Undefined, with an assumption; the origin of the result.
    fn read_of_undefined(
        &mut self,
        tid: ThreadId,
        origin: Option<Rc<Origin>>,
        name: &str,
        index: bool,
    ) -> Option<Origin> {
        let what = if index {
            format!("[{name}]")
        } else {
            format!(".{name}")
        };
        let Some(o) = origin else {
            let (file, line) = self.here(tid);
            let at = self.at(file, line);
            let key = format!("{at}: {what} of undefined");
            self.assumed(tid, AssumptionKind::Value, &key, |_| {
                (
                    format!("{what} of undefined read as undefined (the engine would stop here)"),
                    format!("the object read at {at} as input"),
                )
            });
            return None;
        };
        let path = format!("{}{what}", o.path);
        let parent_path = o.path.clone();
        self.assumed(tid, AssumptionKind::Value, &path, |vm| {
            (
                format!(
                    "{path} assumed undefined ({parent_path} is undefined; give it in inputs \
                     to change)"
                ),
                vm.fix_for(&parent_path),
            )
        });
        Some(Origin {
            parent: (!index).then(|| Parent::Undef(o)),
            name: name.into(),
            path,
        })
    }

    /// Defaults mode: create the open struct an Undefined with origin `o` stands for (the
    /// code writes a field of it), in its parent; `None` when it has no open parent.
    fn materialize(&mut self, tid: ThreadId, o: &Rc<Origin>) -> Option<Value> {
        let parent = match o.parent.as_ref()? {
            Parent::Obj(v) => v.clone(),
            Parent::Undef(p) => self.materialize(tid, p)?,
        };
        let f = parent.fields()?.clone();
        let existing = f.borrow().map.get(&o.name).cloned();
        match existing {
            Some(v @ (Value::Struct(_) | Value::Entity(..))) => return Some(v),
            Some(Value::Undefined) | None => {}
            Some(_) => return None,
        }
        if !f.borrow().open {
            return None;
        }
        let s = Value::new_open(&o.path);
        f.borrow_mut().set(o.name.clone(), s.clone());
        self.register_path(&s, &o.path);
        let path = o.path.clone();
        let uses = self.assumptions.shift_remove(&path).map_or(0, |a| a.uses);
        self.assumed(tid, AssumptionKind::Struct, &path, |vm| {
            (
                format!(
                    "assumed {path} exists as a struct (the code writes fields of it; the \
                     engine would stop on undefined)"
                ),
                vm.fix_for(&path),
            )
        });
        if let Some(a) = self.assumptions.get_mut(&path) {
            a.uses += uses;
        }
        Some(s)
    }

    /// File and line of the instruction `tid` is executing.
    fn here(&self, tid: ThreadId) -> (FileId, u32) {
        match self.threads[tid.0 as usize].frames.last() {
            Some(f) => (f.func.file, f.func.line_at(f.pc.saturating_sub(1))),
            None => (FileId(0), 0),
        }
    }

    fn rel(&self, file: FileId) -> String {
        self.linker
            .ws
            .get(file)
            .map(|f| f.meta.rel.clone())
            .unwrap_or_default()
    }

    fn enqueue(&mut self, tid: ThreadId, at: u64) {
        let seq = self.bump();
        self.th(tid).queued = Some(seq);
        self.queue.push(Reverse((at, seq, Task::Thread(tid))));
    }

    fn schedule_loop(&mut self) {
        while self.limit.is_none() {
            let next = self.queue.peek().map(|r| r.0 .0);
            if !self.end_of_frame.is_empty() && next.is_none_or(|t| t > self.ctx.now_ms) {
                for tid in std::mem::take(&mut self.end_of_frame) {
                    if matches!(self.threads[tid.0 as usize].state, ThreadState::EndOfFrame) {
                        self.th(tid).state = ThreadState::Running;
                        self.run_thread(tid);
                    }
                }
                continue;
            }
            let Some(Reverse((at, seq, task))) = self.queue.pop() else {
                break;
            };
            if at > self.cfg.max_time_ms {
                self.limit = Some(Limit::Time);
                self.ctx.now_ms = self.cfg.max_time_ms;
                break;
            }
            self.ctx.now_ms = self.ctx.now_ms.max(at);
            match task {
                Task::Thread(tid) => {
                    let t = self.th(tid);
                    if t.queued == Some(seq) && t.state.alive() {
                        t.queued = None;
                        t.state = ThreadState::Running;
                        self.run_thread(tid);
                    }
                }
                Task::Notify(i) => {
                    let (obj, ev, args) = self.scheduled[i as usize].clone();
                    self.notify(&obj, ev, args);
                }
            }
        }
    }

    /// Runs `tid` until it suspends, ends, or a limit is hit.
    fn run_thread(&mut self, tid: ThreadId) {
        loop {
            if self.limit.is_some() {
                return;
            }
            let t = &self.threads[tid.0 as usize];
            if !matches!(t.state, ThreadState::Running) {
                return;
            }
            let Some(fr) = t.frames.last() else {
                return;
            };
            let Some(instr) = fr.func.code.get(fr.pc).cloned() else {
                self.do_return(tid, Value::Undefined);
                continue;
            };
            self.steps += 1;
            if self.steps > self.cfg.max_steps {
                self.limit = Some(Limit::Steps);
                return;
            }
            self.frame(tid).pc += 1;
            self.exec(tid, instr);
        }
    }

    fn exec(&mut self, tid: ThreadId, instr: Instr) {
        match instr {
            Instr::Const(v) => self.push(tid, v),
            Instr::LoadLocal(i) => {
                let v = self.frame(tid).locals.get(i as usize).cloned();
                self.push(tid, v.unwrap_or(Value::Undefined));
            }
            Instr::StoreLocal(i) => {
                let v = self.pop(tid);
                let i = i as usize;
                let fr = self.frame(tid);
                if fr.locals.len() <= i {
                    fr.locals.resize(i + 1, Value::Undefined);
                }
                fr.locals[i] = v.clone();
                let name = fr.func.locals.get(i).cloned();
                if tid.0 == 0 && self.threads[0].frames.len() == 1 {
                    if let Some(name) = name.filter(|n| !n.starts_with('$')) {
                        self.record(tid, name.to_string(), v);
                    }
                }
            }
            Instr::Pop => {
                self.pop(tid);
            }
            Instr::Dup => {
                let origin = self.origin_at(tid, 0);
                let fr = self.frame(tid);
                let v = fr.stack.last().cloned();
                if let Some(o) = origin {
                    fr.origins.push((fr.stack.len(), o));
                }
                self.push(tid, v.unwrap_or(Value::Undefined));
            }
            Instr::Swap => {
                let fr = self.frame(tid);
                let n = fr.stack.len();
                if n >= 2 {
                    fr.stack.swap(n - 1, n - 2);
                    for (p, _) in fr.origins.iter_mut() {
                        if *p == n - 1 {
                            *p = n - 2;
                        } else if *p == n - 2 {
                            *p = n - 1;
                        }
                    }
                }
            }
            Instr::LoadGlobal(g) => {
                let v = match (g, &self.globals) {
                    (Global::SelfObj, _) | (_, None) => self.frame(tid).self_obj.clone(),
                    (Global::Level, Some(gl)) => gl.level.clone(),
                    (Global::Game, Some(gl)) => gl.game.clone(),
                    (Global::Anim, Some(gl)) => gl.anim.clone(),
                    (Global::World, Some(gl)) => gl.world.clone(),
                };
                self.push(tid, v);
            }
            Instr::LoadField(name) => {
                let origin = self.origin_at(tid, 0);
                let obj = self.pop(tid);
                match &obj {
                    Value::Struct(_) | Value::Entity(..) => {
                        let (v, from) = self.read_field(tid, &obj, &name);
                        if let Some(why) = v.why() {
                            let why = why.to_owned();
                            self.unknown(&why);
                        }
                        match from {
                            Some(o) => self.push_undef(tid, Some(o)),
                            None => self.push(tid, v),
                        }
                    }
                    Value::Unknown(_) => self.push(tid, obj),
                    Value::Array(_) => self.push(tid, Value::Undefined),
                    Value::Undefined if self.cfg.defaults => {
                        let o = self.read_of_undefined(tid, origin, &name, false);
                        self.push_undef(tid, o);
                    }
                    other => self.stop(
                        tid,
                        format!(
                            "script error: reading field {name} of {}",
                            article(other.type_name())
                        ),
                    ),
                }
            }
            Instr::StoreField(name) => {
                let origin = self.origin_at(tid, 1);
                let v = self.pop(tid);
                let mut obj = self.pop(tid);
                if let (Value::Undefined, Some(o)) = (&obj, origin) {
                    if let Some(s) = self.materialize(tid, &o) {
                        obj = s;
                    }
                }
                self.store_field(tid, &obj, name, v);
            }
            Instr::LoadIndex => {
                let origin = self.origin_at(tid, 1);
                let key = self.pop(tid);
                let obj = self.pop(tid);
                if self.cfg.defaults && matches!(obj, Value::Undefined) && !key.is_unknown() {
                    let o = self.read_of_undefined(tid, origin, &value::display(&key), true);
                    return self.push_undef(tid, o);
                }
                self.load_index(tid, obj, key);
            }
            Instr::StoreIndex => {
                let v = self.pop(tid);
                let key = self.pop(tid);
                let obj = self.pop(tid);
                self.store_index(tid, obj, key, v);
            }
            Instr::Size => {
                let x = self.pop(tid);
                let v = match &x {
                    Value::Array(a) => Value::Int(a.borrow().len() as i64),
                    Value::Str(s) | Value::IStr(s) => Value::Int(s.chars().count() as i64),
                    Value::Unknown(_) => x.clone(),
                    Value::Range { .. } => {
                        Value::unknown(format!("size of {}", value::display(&x)))
                    }
                    _ => Value::Undefined,
                };
                self.push(tid, v);
            }
            Instr::Bin(op) => {
                let b = self.pop(tid);
                let a = self.pop(tid);
                let r = value::binary_in(self.cfg.sem, op, &a, &b);
                if self.script_error(tid, &r, a.is_unknown() || b.is_unknown()) {
                    return;
                }
                self.fresh_unknown(&r, a.is_unknown() || b.is_unknown());
                self.push(tid, r);
            }
            Instr::Un(op) => {
                let a = self.pop(tid);
                let r = value::unary(op, &a);
                if self.script_error(tid, &r, a.is_unknown()) {
                    return;
                }
                self.fresh_unknown(&r, a.is_unknown());
                self.push(tid, r);
            }
            Instr::IsType(name) => {
                let v = self.pop(tid);
                self.push(tid, is_type(&v, &name));
            }
            Instr::Jump(t) => self.frame(tid).pc = t as usize,
            Instr::JumpIfFalse(t) | Instr::JumpIfTrue(t) => {
                let on = matches!(instr, Instr::JumpIfTrue(_));
                let c = self.pop(tid);
                let b = match value::truth(&c) {
                    Truth::True => Some(true),
                    Truth::False => Some(false),
                    Truth::Unknown => {
                        let fr = &self.threads[tid.0 as usize].frames;
                        let leaves = fr
                            .last()
                            .is_some_and(|f| loop_exit(&f.func.code, f.pc.saturating_sub(1)));
                        self.branch_unknown(tid, &c, leaves)
                    }
                };
                if b == Some(on) {
                    self.frame(tid).pc = t as usize;
                }
            }
            Instr::JumpIfDefined(t) => {
                let v = self.pop(tid);
                let b = match &v {
                    Value::Undefined => Some(false),
                    // Defaults mode: an unknown value is most likely a defined one.
                    Value::Unknown(_) if self.cfg.defaults => Some(true),
                    Value::Unknown(_) => self.branch_unknown(tid, &v, false),
                    _ => Some(true),
                };
                if b == Some(true) {
                    self.frame(tid).pc = t as usize;
                }
            }
            Instr::MakeArray(n) => {
                let vals = self.popn(tid, n as usize);
                self.push(tid, new_array(GscArray::from_values(vals)));
            }
            Instr::MakeArrayKeyed(n) => {
                let vals = self.popn(tid, 2 * n as usize);
                let mut a = GscArray::new();
                for kv in vals.chunks(2) {
                    match Key::from_value(&kv[0]) {
                        Some(k) => a.set(k, kv[1].clone()),
                        None => self.note(format!(
                            "array literal key {} dropped",
                            value::display(&kv[0])
                        )),
                    }
                }
                self.push(tid, new_array(a));
            }
            Instr::MakeStruct(names) => {
                let vals = self.popn(tid, names.len());
                let (_, line) = self.here(tid);
                let s = Value::new_struct(&format!("struct@line {line}"));
                if let Some(f) = s.fields() {
                    let mut f = f.borrow_mut();
                    for (n, v) in names.iter().zip(vals) {
                        f.set(n.clone(), v);
                    }
                }
                self.push(tid, s);
            }
            Instr::MakeVector => {
                let c = self.popn(tid, 3);
                let v = match (c[0].as_f64(), c[1].as_f64(), c[2].as_f64()) {
                    (Some(x), Some(y), Some(z)) => Value::Vector([x, y, z]),
                    _ => match c.iter().find(|v| v.is_unknown()) {
                        Some(u) => u.clone(),
                        None => Value::unknown(format!(
                            "vector of non-numbers ({}, {}, {})",
                            value::display(&c[0]),
                            value::display(&c[1]),
                            value::display(&c[2])
                        )),
                    },
                };
                self.push(tid, v);
            }
            Instr::FuncRef { ns, name } => {
                let from = self.frame(tid).func.def;
                let f = self.linker.func_ref(from, ns.as_deref(), &name);
                self.push(tid, Value::Func(f));
            }
            Instr::Call {
                target,
                argc,
                mode,
                has_self,
            } => self.call(tid, target, argc as usize, mode, has_self),
            Instr::Return => self.do_return(tid, Value::Undefined),
            Instr::ReturnValue => {
                let v = self.pop(tid);
                self.do_return(tid, v);
            }
            Instr::Wait | Instr::WaitRealTime => {
                let t = self.pop(tid);
                let Some(secs) = t.as_f64() else {
                    let why = abstract_why(&t, "wait duration");
                    self.unknown(&why);
                    self.stop(tid, format!("wait duration unknown because {why}"));
                    return;
                };
                let fm = self.cfg.frame_ms as f64;
                let frames = ((secs * 1000.0 - 1e-6) / fm).ceil().max(1.0) as u64;
                self.sleep(tid, frames * self.cfg.frame_ms);
            }
            Instr::WaitFrame => {
                let n = self.pop(tid);
                let Some(n) = n.as_f64() else {
                    let why = abstract_why(&n, "waitframe count");
                    self.unknown(&why);
                    self.stop(tid, format!("waitframe count unknown because {why}"));
                    return;
                };
                self.sleep(tid, n.ceil().max(1.0) as u64 * self.cfg.frame_ms);
            }
            Instr::WaittillFrameEnd => {
                self.th(tid).state = ThreadState::EndOfFrame;
                self.end_of_frame.push(tid);
            }
            Instr::Notify(argc) => {
                let mut vals = self.popn(tid, argc.max(1) as usize);
                let obj = self.pop(tid);
                let ev = vals.remove(0);
                let Some(ev) = self.event(tid, &ev, "notify") else {
                    return;
                };
                if self.event_obj(tid, &obj, "notify").is_some() {
                    self.notify(&obj, ev, vals);
                }
            }
            Instr::Waittill { events, binds } => {
                let evs = self.popn(tid, events as usize);
                let obj = self.pop(tid);
                self.waittill(tid, obj, evs, None, binds);
            }
            Instr::WaittillMatch { binds } => {
                let m = self.pop(tid);
                let ev = self.pop(tid);
                let obj = self.pop(tid);
                self.waittill(tid, obj, vec![ev], Some(m), binds);
            }
            Instr::Endon(n) => {
                let evs = self.popn(tid, n as usize);
                let obj = self.pop(tid);
                let Some(id) = self.event_obj(tid, &obj, "endon") else {
                    return;
                };
                for e in &evs {
                    if let Some(ev) = self.event(tid, e, "endon") {
                        self.th(tid).endons.push((id, ev.clone()));
                        self.endons.entry((id, ev)).or_default().push(tid);
                    }
                }
            }
            Instr::IterKeys => {
                let a = self.pop(tid);
                let v = match &a {
                    Value::Array(arr) => new_array(GscArray::from_values(
                        arr.borrow().keys().iter().map(Key::to_value),
                    )),
                    Value::Unknown(_) => a.clone(),
                    other => {
                        let (file, line) = self.here(tid);
                        let at = format!("{}:{line}", self.rel(file));
                        self.note(format!(
                            "{at}: foreach over {}: no iteration",
                            article(other.type_name())
                        ));
                        Value::new_array()
                    }
                };
                self.push(tid, v);
            }
            Instr::Unsupported(r) => self.stop(tid, format!("unsupported: {r}")),
        }
    }

    /// An operation on known operands gave a "script error: ..." Unknown (`1 / 0`,
    /// `"a" + undefined`): the engine would stop the thread there, so does the VM. True when
    /// it stopped.
    fn script_error(&mut self, tid: ThreadId, r: &Value, from_unknown: bool) -> bool {
        match r.why() {
            Some(why) if !from_unknown && why.starts_with("script error: ") => {
                let why = why.to_owned();
                self.stop(tid, why);
                true
            }
            _ => false,
        }
    }

    /// Logs the reason of an Unknown an operation produced from known operands.
    fn fresh_unknown(&mut self, r: &Value, from_unknown: bool) {
        if let (Some(why), false) = (r.why(), from_unknown) {
            let why = why.to_owned();
            self.unknown(&why);
        }
    }

    /// The truth to use for an Unknown condition: `req.assume`, else per
    /// `on_unknown_branch`: the thread stops, or the false branch is taken (an assumption;
    /// `leaves`: that exits a loop).
    fn branch_unknown(&mut self, tid: ThreadId, c: &Value, leaves: bool) -> Option<bool> {
        let (file, line) = self.here(tid);
        let key = format!("{}:{line}", self.rel(file));
        let why = abstract_why(c, "condition");
        if let Some(&b) = self.cfg.assume.get(&key) {
            self.note(format!(
                "{key}: assumed {b} (condition unknown because {why})"
            ));
            return Some(b);
        }
        self.unknown(&why);
        if self.cfg.branch == UnknownBranch::TakeFalse {
            self.assumed(tid, AssumptionKind::Branch, &key, |_| {
                let exit = if leaves { " (left the loop)" } else { "" };
                let fix =
                    given_by(&why).unwrap_or_else(|| format!("\"assume\": {{\"{key}\": true}}"));
                (
                    format!(
                        "condition unknown ({why}), took the false branch{exit}; use assume \
                         to change"
                    ),
                    fix,
                )
            });
            return Some(false);
        }
        self.stop(tid, format!("condition unknown because {why}"));
        None
    }

    fn sleep(&mut self, tid: ThreadId, ms: u64) {
        let until = self.ctx.now_ms + ms;
        self.th(tid).state = ThreadState::Sleeping { until_ms: until };
        self.enqueue(tid, until);
    }

    /// An event name: strings and hashes; anything else is reported.
    fn event(&mut self, tid: ThreadId, v: &Value, what: &str) -> Option<Rc<str>> {
        match v {
            Value::Str(s) | Value::IStr(s) => Some(s.clone()),
            Value::Hash(h) => Some(format!("#{h:016x}").into()),
            Value::Unknown(u) => {
                let why = format!("{what} event unknown because {}", u.why);
                self.unknown(&why);
                if what != "notify" {
                    self.stop(tid, why);
                }
                None
            }
            other => {
                let reason = format!(
                    "script error: {what} event is {}",
                    article(other.type_name())
                );
                self.stop(tid, reason);
                None
            }
        }
    }

    /// The object of a notify / waittill / endon.
    fn event_obj(&mut self, tid: ThreadId, obj: &Value, what: &str) -> Option<ObjId> {
        if let Some(id) = obj.object_id() {
            return Some(id);
        }
        match obj {
            Value::Unknown(u) => {
                let why = format!("{what} on an unknown object ({})", u.why);
                self.unknown(&why);
                if what == "waittill" {
                    self.stop(tid, why);
                }
            }
            other => {
                let reason = format!("script error: {what} on {}", article(other.type_name()));
                self.stop(tid, reason);
            }
        }
        None
    }

    fn waittill(
        &mut self,
        tid: ThreadId,
        obj: Value,
        evs: Vec<Value>,
        match_value: Option<Value>,
        binds: u8,
    ) {
        let Some(id) = self.event_obj(tid, &obj, "waittill") else {
            return;
        };
        let mut events = Vec::new();
        for e in &evs {
            match self.event(tid, e, "waittill") {
                Some(ev) => events.push(ev),
                None => return,
            }
        }
        for ev in &events {
            self.waiters.entry((id, ev.clone())).or_default().push(tid);
        }
        self.th(tid).state = ThreadState::Waiting {
            obj: id,
            obj_label: label_of(&obj),
            events,
            match_value,
            binds,
        };
    }

    fn unwait(&mut self, tid: ThreadId) {
        if let ThreadState::Waiting { obj, events, .. } = &self.threads[tid.0 as usize].state {
            let obj = *obj;
            for ev in events.clone() {
                if let Some(l) = self.waiters.get_mut(&(obj, ev)) {
                    l.retain(|&t| t != tid);
                }
            }
        }
    }

    /// `obj notify(ev, args)`: kills the endon threads, then wakes the waiters in FIFO order,
    /// each running at once until its next suspension.
    fn notify(&mut self, obj: &Value, ev: Rc<str>, args: Vec<Value>) {
        let Some(id) = obj.object_id() else {
            return;
        };
        let label = label_of(obj);
        if let Some(list) = self.endons.remove(&(id, ev.clone())) {
            for t in list {
                let reg = self.threads[t.0 as usize]
                    .endons
                    .iter()
                    .any(|(o, e)| *o == id && *e == ev);
                if reg && self.alive(t) {
                    let by = format!("endon \"{ev}\" on {label}");
                    self.end_thread(t, ThreadState::Killed { by });
                }
            }
        }
        let list = self
            .waiters
            .get(&(id, ev.clone()))
            .cloned()
            .unwrap_or_default();
        for t in list {
            if self.limit.is_some() {
                return;
            }
            let ThreadState::Waiting {
                obj: o,
                events,
                match_value,
                binds,
                ..
            } = &self.threads[t.0 as usize].state
            else {
                continue;
            };
            if *o != id || !events.contains(&ev) {
                continue;
            }
            if let Some(m) = match_value {
                let first = args.first().cloned().unwrap_or(Value::Undefined);
                let eq = value::binary_in(self.cfg.sem, value::BinOp::Eq, &first, m);
                if value::truth(&eq) != Truth::True {
                    continue;
                }
            }
            let binds = *binds as usize;
            self.unwait(t);
            self.th(t).state = ThreadState::Running;
            let result = Value::new_struct("waittill result");
            if let Some(f) = result.fields() {
                f.borrow_mut().set("_notify".into(), Value::Str(ev.clone()));
            }
            self.push(t, result);
            for i in 0..binds {
                let v = args.get(i).cloned().unwrap_or(Value::Undefined);
                self.push(t, v);
            }
            self.run_thread(t);
        }
    }

    /// Ends `tid` (and its childthreads) with `state`.
    fn end_thread(&mut self, tid: ThreadId, state: ThreadState) {
        if !self.alive(tid) {
            return;
        }
        self.unwait(tid);
        if tid.0 == 0 {
            if let Some(f) = self.threads[0].frames.first() {
                self.entry_locals = Some((f.func.clone(), f.locals.clone()));
            }
        }
        let t = self.th(tid);
        t.queued = None;
        t.state = state;
        self.live -= 1;
        let children: Vec<ThreadId> = self
            .threads
            .iter()
            .filter(|c| c.parent == Some(tid) && c.state.alive())
            .map(|c| c.id)
            .collect();
        for c in children {
            let by = format!("parent thread {} ended (childthread)", tid.0);
            self.end_thread(c, ThreadState::Killed { by });
        }
    }

    fn stop(&mut self, tid: ThreadId, reason: String) {
        let (file, line) = self.here(tid);
        if self.cfg.defaults && self.threads[tid.0 as usize].frames.len() > 1 {
            return self.abandon(tid, reason, file, line);
        }
        // Stopped inside a call of the entry function: say which one, it may be skippable.
        let frames = &self.threads[tid.0 as usize].frames;
        if tid.0 == 0 && frames.len() > 1 {
            let callee = self.linker.ws.def(frames[1].func.def).qualified();
            let f0 = &frames[0];
            let at = f0.func.line_at(f0.pc.saturating_sub(1));
            self.note(format!(
                "stopped inside {callee}, called at line {at}: to bypass that call pass \
                 \"skip\": {{\"{callee}\": <value it returns>}} (or [\"{callee}\"])"
            ));
        }
        if tid.0 != 0 {
            let at = format!("{}:{line}", self.rel(file));
            self.thread_stops
                .entry((at, reason.clone()))
                .or_default()
                .push(tid.0);
        }
        self.end_thread(tid, ThreadState::Stopped { reason, file, line });
    }

    /// Defaults mode: the innermost call of `tid` stopped at `file:line`; drop its frame and
    /// give its caller Unknown, with an assumption.
    fn abandon(&mut self, tid: ThreadId, reason: String, file: FileId, line: u32) {
        let Some(fr) = self.th(tid).frames.pop() else {
            return;
        };
        let callee = self.linker.ws.def(fr.func.def).qualified();
        let stopped_at = format!("{}:{line}", self.rel(file));
        let why = format!("call {callee} abandoned at {stopped_at}: {reason}");
        let key = format!("call {callee} at {stopped_at}");
        self.assumed(tid, AssumptionKind::Call, &key, |_| {
            (
                format!("{why}; it returned unknown and the caller went on"),
                format!("\"skip\": {{\"{callee}\": <value it returns>}} (or [\"{callee}\"])"),
            )
        });
        self.unknown(&why);
        self.push(tid, Value::unknown(why));
    }

    fn do_return(&mut self, tid: ThreadId, v: Value) {
        let fr = self.th(tid).frames.pop();
        if self.threads[tid.0 as usize].frames.is_empty() {
            if tid.0 == 0 {
                if let Some(fr) = fr {
                    self.entry_locals = Some((fr.func, fr.locals));
                }
                self.entry_returned_at = Some(self.ctx.now_ms);
            }
            self.end_thread(tid, ThreadState::Done(v));
        } else {
            self.push(tid, v);
        }
    }

    fn call(&mut self, tid: ThreadId, target: Callee, argc: usize, mode: CallMode, has_self: bool) {
        let args = self.popn(tid, argc);
        let ptr = matches!(target, Callee::Pointer).then(|| self.pop(tid));
        let selfv = has_self.then(|| self.pop(tid));
        let callee_self = match &selfv {
            Some(s) => s.clone(),
            None => self.frame(tid).self_obj.clone(),
        };
        let from = self.frame(tid).func.def;
        let tgt = match (target, ptr) {
            (Callee::Named { ns, name }, _) => {
                match self.linker.resolve_call(from, ns.as_deref(), &name) {
                    Some(d) => Target::Script(d, name),
                    None => Target::Builtin(name),
                }
            }
            (Callee::Pointer, Some(Value::Func(f))) => {
                match (self.linker.resolve_func_ref(from, &f), &f) {
                    (Some(d), FuncRef::Script { name, .. }) => Target::Script(d, name.clone()),
                    (Some(d), _) => Target::Script(d, f.name().into()),
                    (None, _) => Target::Builtin(f.name().into()),
                }
            }
            (Callee::Pointer, Some(u @ Value::Unknown(_))) => Target::Result(u),
            (Callee::Pointer, p) => {
                let p = p.unwrap_or(Value::Undefined);
                let reason = format!("script error: calling {}", article(p.type_name()));
                return self.stop(tid, reason);
            }
        };
        if let Some((name, given)) = self.skip_name(&tgt) {
            *self.skipped.entry(name.clone()).or_default() += 1;
            let v = match (mode, given) {
                (CallMode::Normal, Some(v)) => v,
                (CallMode::Normal, None) => Value::unknown(format!("skipped call {name}")),
                _ => Value::Undefined,
            };
            return self.push(tid, v);
        }
        match tgt {
            Target::Result(v) => self.push(tid, v),
            Target::Builtin(name) => {
                let v = self.builtin(&name, selfv.as_ref(), &args);
                if self.script_error(tid, &v, args.iter().any(Value::is_unknown)) {
                    return;
                }
                let thread = !matches!(mode, CallMode::Normal);
                self.push(tid, if thread { Value::Undefined } else { v });
                if name.eq_ignore_ascii_case("delete") {
                    if let Some(o) = selfv.filter(|o| o.object_id().is_some()) {
                        self.notify(&o, "death".into(), Vec::new());
                    }
                }
            }
            Target::Script(def, name) => match self.linker.function(def) {
                Ok(f) => self.enter(tid, f, args, callee_self, mode),
                Err(e) => {
                    let why = format!("cannot simulate {name}: {e}");
                    self.unknown(&why);
                    self.push(tid, Value::unknown(why));
                }
            },
        }
    }

    /// When `req.skip` names the call target (`name` or `ns::name`): the name to report and
    /// the value the request gives the call.
    fn skip_name(&self, tgt: &Target) -> Option<(String, Option<Value>)> {
        if self.cfg.skip.is_empty() {
            return None;
        }
        let (short, qualified) = match tgt {
            Target::Script(d, name) => (name.to_string(), self.linker.ws.def(*d).qualified()),
            Target::Builtin(name) => (name.to_string(), name.to_string()),
            Target::Result(_) => return None,
        };
        let short = short
            .rsplit("::")
            .next()
            .unwrap_or(&short)
            .to_ascii_lowercase();
        let qualified = qualified.to_ascii_lowercase();
        self.cfg
            .skip
            .iter()
            .find(|(s, _)| *s == short || *s == qualified)
            .map(|(_, v)| (qualified, v.clone()))
    }

    fn builtin(&mut self, name: &str, self_obj: Option<&Value>, args: &[Value]) -> Value {
        let lname = name.to_ascii_lowercase();
        let mut r = match self.host.as_mut() {
            Some(h) => h(&lname, self_obj, args, &mut self.ctx),
            None => BuiltinResult::NotABuiltin,
        };
        if matches!(r, BuiltinResult::NotABuiltin) {
            r = builtins::call_builtin(&lname, self_obj, args, &mut self.ctx);
        }
        match r {
            BuiltinResult::Value(v) => v,
            // `call_builtin` logged it in `ctx` (counted); a host function may not have.
            BuiltinResult::Unknown(why) => {
                if !self.ctx.unknown_counts.contains_key(&why) {
                    self.unknown(&why);
                }
                Value::unknown(why)
            }
            BuiltinResult::NotABuiltin if lname == "delete" => Value::Undefined,
            BuiltinResult::NotABuiltin => {
                let why = format!("unresolved call {name}");
                self.unknown(&why);
                Value::unknown(why)
            }
        }
    }

    fn enter(
        &mut self,
        tid: ThreadId,
        f: Rc<ir::Function>,
        args: Vec<Value>,
        self_obj: Value,
        mode: CallMode,
    ) {
        let locals = self.bind_args(&f, args);
        let frame = Frame {
            func: f,
            pc: 0,
            locals,
            stack: Vec::new(),
            self_obj,
            mode,
            origins: Vec::new(),
        };
        match mode {
            CallMode::Normal => {
                if self.threads[tid.0 as usize].frames.len() >= self.cfg.max_depth {
                    self.limit = Some(Limit::Depth);
                    return;
                }
                self.th(tid).frames.push(frame);
            }
            CallMode::Thread | CallMode::ChildThread => {
                if self.live >= self.cfg.max_threads {
                    self.limit = Some(Limit::Threads);
                    return;
                }
                self.push(tid, Value::Undefined);
                let parent = (mode == CallMode::ChildThread).then_some(tid);
                let child = self.spawn(parent);
                self.th(child).frames.push(frame);
                self.run_thread(child);
            }
        }
    }

    fn store_field(&mut self, tid: ThreadId, obj: &Value, name: Rc<str>, v: Value) {
        match obj {
            Value::Struct(f) | Value::Entity(f, _) => {
                f.borrow_mut().set(name.clone(), v.clone());
                let path = obj.object_id().and_then(|id| self.paths.get(&id)).cloned();
                if let Some(p) = path {
                    let target = format!("{p}.{name}");
                    self.register_path(&v, &target);
                    self.record(tid, target, v);
                }
            }
            Value::Unknown(u) => {
                let why = format!("write to .{name} of an unknown object dropped ({})", u.why);
                self.unknown(&why);
            }
            other => {
                let reason = format!(
                    "script error: writing field {name} of {}",
                    article(other.type_name())
                );
                self.stop(tid, reason);
            }
        }
    }

    fn load_index(&mut self, tid: ThreadId, obj: Value, key: Value) {
        let v = match (&obj, &key) {
            (Value::Unknown(_), _) => obj.clone(),
            (_, Value::Unknown(_)) => key.clone(),
            (Value::Array(a), _) => match Key::from_value(&key) {
                Some(k) => a.borrow().get(&k),
                None if key.is_abstract() => {
                    Value::unknown(format!("array index is {}", value::display(&key)))
                }
                None => {
                    let reason =
                        format!("script error: array index is {}", article(key.type_name()));
                    return self.stop(tid, reason);
                }
            },
            (Value::Str(s), Value::Int(i)) => usize::try_from(*i)
                .ok()
                .and_then(|i| s.chars().nth(i))
                .map_or(Value::Undefined, |c| Value::Str(c.to_string().into())),
            (Value::Vector(v), Value::Int(i)) if (0..3).contains(i) => Value::Float(v[*i as usize]),
            (Value::Struct(_) | Value::Entity(..), Value::Str(s)) => {
                let name: Rc<str> = s.to_ascii_lowercase().into();
                let (v, from) = self.read_field(tid, &obj, &name);
                if from.is_some() {
                    return self.push_undef(tid, from);
                }
                v
            }
            (_, k) if k.is_abstract() => Value::unknown(format!("index is {}", value::display(k))),
            _ => {
                let reason = format!(
                    "script error: indexing {} with {}",
                    article(obj.type_name()),
                    article(key.type_name())
                );
                return self.stop(tid, reason);
            }
        };
        if let Some(why) = v.why() {
            let why = why.to_owned();
            self.unknown(&why);
        }
        self.push(tid, v);
    }

    fn store_index(&mut self, tid: ThreadId, obj: Value, key: Value, v: Value) {
        let arr = match &obj {
            Value::Undefined => Value::new_array(),
            Value::Array(_) => obj.clone(),
            Value::Unknown(u) => {
                let why = format!("indexed write to an unknown container dropped ({})", u.why);
                self.unknown(&why);
                return self.push(tid, obj);
            }
            Value::Struct(_) | Value::Entity(..) => {
                let Value::Str(s) = &key else {
                    let reason = format!(
                        "script error: indexing a struct with {}",
                        article(key.type_name())
                    );
                    return self.stop(tid, reason);
                };
                let name: Rc<str> = s.to_ascii_lowercase().into();
                self.store_field(tid, &obj, name, v);
                return self.push(tid, obj);
            }
            other => {
                let reason = format!(
                    "script error: indexed write to {}",
                    article(other.type_name())
                );
                return self.stop(tid, reason);
            }
        };
        let Some(k) = Key::from_value(&key) else {
            let why = format!(
                "array written at an unknown index ({})",
                abstract_why(&key, "index")
            );
            self.unknown(&why);
            return self.push(tid, Value::unknown(why));
        };
        if let Value::Array(a) = &arr {
            a.borrow_mut().set(k, v.clone());
        }
        let path = arr.object_id().and_then(|id| self.paths.get(&id)).cloned();
        if let Some(p) = path {
            let target = format!("{p}[{}]", value::display(&key));
            self.register_path(&v, &target);
            self.record(tid, target, v);
        }
        self.push(tid, arr);
    }

    /// Entry locals (bare names), `level.*`, `self.*`, and the request's extra watch targets.
    fn watched(&self, target: &str) -> bool {
        target.starts_with("level.")
            || target.starts_with("self.")
            || !target.contains(['.', '['])
            || self.cfg.watch.iter().any(|w| {
                target == w
                    || target
                        .strip_prefix(w.as_str())
                        .is_some_and(|r| r.starts_with(['.', '[']))
            })
    }

    /// Records a write to `target` in the trace (folding repeats) and in the level writes.
    fn record(&mut self, tid: ThreadId, target: String, v: Value) {
        if target.starts_with("level.") {
            self.level_writes.insert(target.clone(), v.clone());
        }
        if !self.watched(&target) {
            return;
        }
        let (file, line) = self.here(tid);
        let time_s = self.ctx.now_ms as f64 / 1000.0;
        let base = match target.find('[') {
            Some(i) => format!("{}[]", &target[..i]),
            None => target.clone(),
        };
        let fold = self.folds.entry((file, line, base)).or_default();
        fold.count += 1;
        if fold.count <= self.cfg.trace_repeat {
            fold.slots.push(self.trace.len());
            self.trace.push(Some(TraceLine {
                time_s,
                thread: tid.0,
                file,
                line,
                target,
                value: v,
                repeat: None,
            }));
        } else {
            for &i in &fold.slots[1..] {
                self.trace[i] = None;
            }
            if let Some(Some(first)) = self.trace.get_mut(fold.slots[0]) {
                first.repeat = Some(Repeat {
                    count: fold.count,
                    last: v,
                    last_time_s: time_s,
                });
            }
        }
    }

    fn describe(&self, t: &Thread) -> Option<WaitingThread> {
        let on = match &t.state {
            ThreadState::Waiting {
                obj_label,
                events,
                match_value,
                ..
            } => {
                let evs: Vec<String> = events.iter().map(|e| format!("\"{e}\"")).collect();
                let m = match_value
                    .as_ref()
                    .map(|m| format!(" matching {}", value::display(m)))
                    .unwrap_or_default();
                format!("waittill {obj_label} {}{m}", evs.join(" | "))
            }
            ThreadState::Sleeping { until_ms } => {
                format!("wait until {} s", *until_ms as f64 / 1000.0)
            }
            ThreadState::Ready | ThreadState::Running => "ready".to_owned(),
            ThreadState::EndOfFrame => "waittillframeend".to_owned(),
            _ => return None,
        };
        let f = t.frames.last()?;
        Some(WaitingThread {
            thread: t.id.0,
            function: f.func.name.to_string(),
            line: f.func.line_at(f.pc.saturating_sub(1)),
            on,
        })
    }

    fn report(&mut self, entry: String) -> SimReport {
        let waiting: Vec<WaitingThread> = self
            .threads
            .iter()
            .filter_map(|t| self.describe(t))
            .collect();
        let t0 = &self.threads[0];
        let outcome = match (&self.limit, &t0.state) {
            (_, ThreadState::Done(v)) => Outcome::Returned(v.clone()),
            (Some(l), _) => Outcome::Limit { which: *l },
            (None, ThreadState::Stopped { reason, file, line }) => Outcome::Stopped {
                reason: reason.clone(),
                file: self.rel(*file),
                line: *line,
            },
            (None, ThreadState::Killed { by }) => {
                let (file, line) = self.here(ThreadId(0));
                Outcome::Stopped {
                    reason: format!("ended by {by}"),
                    file: self.rel(file),
                    line,
                }
            }
            (None, _) => Outcome::Waiting {
                threads: waiting.clone(),
            },
        };
        let mut notes = std::mem::take(&mut self.notes);
        for (name, n) in self.skipped.drain(..) {
            notes.push(format!("skipped {n} call(s) to {name}"));
        }
        if let (Some(l), ThreadState::Done(_), Some(at)) =
            (&self.limit, &t0.state, self.entry_returned_at)
        {
            notes.insert(
                0,
                format!(
                    "the entry function returned at {} s; threads it started ran on until \
                     the {} limit at {} s",
                    at as f64 / 1000.0,
                    l.name(),
                    self.ctx.now_ms as f64 / 1000.0
                ),
            );
        }
        for ((at, reason), ids) in self.thread_stops.drain(..) {
            notes.push(match ids.as_slice() {
                [one] => format!("thread {one} stopped at {at}: {reason}"),
                _ => format!(
                    "{} threads (thread {} ...) stopped at {at}: {reason}",
                    ids.len(),
                    ids[0]
                ),
            });
        }
        if !matches!(outcome, Outcome::Waiting { .. }) {
            let mut alive: IndexMap<(String, u32, String), Vec<u32>> = IndexMap::new();
            for w in &waiting {
                alive
                    .entry((w.function.clone(), w.line, w.on.clone()))
                    .or_default()
                    .push(w.thread);
            }
            for ((function, line, on), ids) in alive {
                notes.push(match ids.as_slice() {
                    [one] => format!("thread {one} still alive in {function} (line {line}): {on}"),
                    _ => format!(
                        "{} threads (thread {} ...) still alive in {function} (line {line}): {on}",
                        ids.len(),
                        ids[0]
                    ),
                });
            }
        }
        let snapshot = match (t0.frames.first(), &self.entry_locals) {
            (Some(f), _) => Some((f.func.clone(), f.locals.clone())),
            (None, Some((f, l))) => Some((f.clone(), l.clone())),
            (None, None) => None,
        };
        let final_locals = snapshot
            .map(|(f, l)| {
                f.locals
                    .iter()
                    .zip(l)
                    .filter(|(n, _)| !n.starts_with('$'))
                    .map(|(n, v)| (n.clone(), v))
                    .collect()
            })
            .unwrap_or_default();
        // The builtins' unknowns (with their counts), then the VM's own reasons.
        let mut unknowns = self.ctx.unknowns_with_counts();
        for u in std::mem::take(&mut self.unknowns) {
            if !self.ctx.unknown_counts.contains_key(&u) {
                unknowns.push(u);
            }
        }
        self.ctx.unknowns.clear();
        self.ctx.unknown_counts.clear();
        SimReport {
            entry,
            outcome,
            time_s: match (&self.limit, self.entry_returned_at) {
                (Some(_), Some(at)) => at as f64 / 1000.0,
                _ => self.ctx.now_ms as f64 / 1000.0,
            },
            steps: self.steps,
            trace: self.trace.drain(..).flatten().collect(),
            final_locals,
            writes_to_level: self.level_writes.drain(..).collect(),
            unknowns,
            notes,
            monte_carlo: None,
            assumptions: self.ranked_assumptions(),
        }
    }

    /// The assumptions, most influential first: made in the entry function, inputs before
    /// branches before calls, then by uses.
    fn ranked_assumptions(&mut self) -> Vec<Assumption> {
        let mut v: Vec<Assumption> = self.assumptions.drain(..).map(|(_, a)| a).collect();
        v.sort_by_key(|a| (Reverse(a.in_entry), a.kind, Reverse(a.uses)));
        v
    }
}

/// The JumpIfFalse / JumpIfTrue at `pc` leaves a loop when its false branch is taken: a
/// `while`/`for` test (jumps forward past a backward `Jump`) or a `do`-`while` test (jumps
/// back when true).
fn loop_exit(code: &[Instr], pc: usize) -> bool {
    match code.get(pc) {
        Some(Instr::JumpIfFalse(t)) => {
            let t = *t as usize;
            t > pc && matches!(code.get(t - 1), Some(Instr::Jump(b)) if (*b as usize) <= pc)
        }
        Some(Instr::JumpIfTrue(t)) => (*t as usize) <= pc,
        _ => false,
    }
}

/// The request key that supplies an unknown reason's value, when it names one.
fn given_by(why: &str) -> Option<String> {
    if why.contains("players not given") {
        return Some("\"players\": N or [{...}, ...]".to_owned());
    }
    let at = why.find("\"): dvar not given")?;
    let name = why[..at].rsplit('"').next()?;
    Some(format!("\"dvars\": {{\"{name}\": ...}}"))
}

/// The fields the function reads on the elements of `level.players` / `getplayers()` (in a
/// `foreach` or by index), in code order: what a `players` input should give.
pub fn player_fields(f: &ir::Function) -> Vec<Rc<str>> {
    let code = &f.code;
    let lists = |i: usize, arrays: &[u16]| match &code[i] {
        Instr::LoadField(n) => {
            &**n == "players" && i > 0 && matches!(code[i - 1], Instr::LoadGlobal(Global::Level))
        }
        Instr::Call {
            target: Callee::Named { name, .. },
            argc: 0,
            ..
        } => name.eq_ignore_ascii_case("getplayers"),
        Instr::LoadLocal(s) => arrays.contains(s),
        _ => false,
    };
    let mut arrays: Vec<u16> = Vec::new();
    for i in 0..code.len() {
        let store = match (code.get(i + 1), code.get(i + 2)) {
            (Some(Instr::StoreLocal(s)), _) | (Some(Instr::Dup), Some(Instr::StoreLocal(s))) => *s,
            _ => continue,
        };
        if lists(i, &arrays) && !arrays.contains(&store) {
            arrays.push(store);
        }
    }
    // `arr[k]` (foreach: `arr[keys[i]]`) stored in a local: an element.
    let mut elems: Vec<u16> = Vec::new();
    for (i, ins) in code.iter().enumerate() {
        let Instr::LoadLocal(a) = ins else { continue };
        if !arrays.contains(a) {
            continue;
        }
        for len in [2, 4] {
            if let (Some(Instr::LoadIndex), Some(Instr::StoreLocal(v))) =
                (code.get(i + len), code.get(i + len + 1))
            {
                if !elems.contains(v) {
                    elems.push(*v);
                }
            }
        }
    }
    let mut out: Vec<Rc<str>> = Vec::new();
    for w in code.windows(2) {
        if let [Instr::LoadLocal(v), Instr::LoadField(n)] = w {
            if elems.contains(v) && !out.contains(n) {
                out.push(n.clone());
            }
        }
    }
    out
}

/// `req` with its objects (self, args, inputs, players, ents) copied deeply, sharing kept, so
/// that a run (one of a Monte Carlo series) starts from the request's state, not the previous
/// run's.
fn fresh_copy(req: &SimRequest) -> SimRequest {
    let mut memo = HashMap::new();
    let mut r = req.clone();
    let mut cp = |v: &mut Value| *v = value::deep_copy(v, &mut memo);
    if let Some(s) = r.self_obj.as_mut() {
        cp(s);
    }
    r.args.iter_mut().for_each(&mut cp);
    if let Some(Players::List(l)) = r.inputs.players.as_mut() {
        l.iter_mut().for_each(&mut cp);
    }
    r.inputs.paths.values_mut().for_each(&mut cp);
    r.inputs.ents.values_mut().flatten().for_each(&mut cp);
    r.skip
        .iter_mut()
        .filter_map(|(_, v)| v.as_mut())
        .for_each(&mut cp);
    r
}

fn article(t: &str) -> String {
    match t {
        "undefined" => "undefined".to_owned(),
        t if t.starts_with(['a', 'e', 'i', 'o', 'u']) => format!("an {t}"),
        t => format!("a {t}"),
    }
}

fn label_of(v: &Value) -> Rc<str> {
    match v.fields() {
        Some(f) => f.borrow().label.clone(),
        None => v.type_name().into(),
    }
}

/// Why `v` is not a usable concrete value.
fn abstract_why(v: &Value, what: &str) -> String {
    match v {
        Value::Unknown(u) => u.why.clone(),
        Value::Range { .. } => format!(
            "{what} is the range {} (give a seed for concrete random values)",
            value::display(v)
        ),
        other => format!("{what} is {}", article(other.type_name())),
    }
}

/// `v is <name>`.
fn is_type(v: &Value, name: &str) -> Value {
    if v.is_unknown() {
        return v.clone();
    }
    let b = match name {
        "defined" => !matches!(v, Value::Undefined),
        "undefined" => matches!(v, Value::Undefined),
        "true" | "false" => match value::truth(v) {
            Truth::Unknown => return Value::unknown(format!("truth of {}", value::display(v))),
            t => (t == Truth::True) == (name == "true"),
        },
        "int" => matches!(v, Value::Int(_) | Value::Range { int: true, .. }),
        "float" => matches!(v, Value::Float(_) | Value::Range { int: false, .. }),
        "string" | "str" => matches!(v, Value::Str(_)),
        "istring" => matches!(v, Value::IStr(_)),
        "hash" => matches!(v, Value::Hash(_)),
        "vec" | "vector" => matches!(v, Value::Vector(_)),
        "array" => matches!(v, Value::Array(_)),
        "struct" => matches!(v, Value::Struct(_)),
        "entity" => matches!(v, Value::Entity(..)),
        "function" | "func" => matches!(v, Value::Func(_)),
        other => return Value::unknown(format!("`is {other}` not supported")),
    };
    Value::bool(b)
}

/// Final values of one run by name: entry locals, watched trace targets, `return`.
fn final_values(rep: &SimReport) -> IndexMap<String, Value> {
    let mut m: IndexMap<String, Value> = IndexMap::new();
    for (n, v) in &rep.final_locals {
        m.insert(n.to_string(), v.clone());
    }
    for t in &rep.trace {
        let v = t.repeat.as_ref().map_or(&t.value, |r| &r.last);
        m.insert(t.target.clone(), v.clone());
    }
    if let Outcome::Returned(v) = &rep.outcome {
        m.insert("return".to_owned(), v.clone());
    }
    m
}

fn outcome_label(o: &Outcome) -> String {
    match o {
        Outcome::Returned(_) => "returned".to_owned(),
        Outcome::Stopped { file, line, .. } => format!("stopped at {file}:{line}"),
        Outcome::Limit { which } => format!("limit {}", which.name()),
        Outcome::Waiting { .. } => "waiting".to_owned(),
    }
}

fn stats(v: &mut [f64]) -> Stats {
    if v.is_empty() {
        return Stats::default();
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    let median = if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    Stats {
        min: v[0],
        median,
        max: v[n - 1],
        n: n as u32,
    }
}

#[cfg(test)]
#[path = "vm_tests.rs"]
mod tests;
