//! Requests and reports: what callers (MCP, CLI, tests) give and get.
//!
//! Types: shared by every task (change them only with a note, see README.md). JSON parsing and
//! `to_text` rendering: task D (`ConstReport::to_text`: task A).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::rc::Rc;

use gsc_sema::{DefId, FileId, Workspace};

use crate::value::{display, Semantics, Value};

mod json;
mod render;

pub use render::TEXT_BUDGET;

/// The players a request gives.
#[derive(Clone, Debug)]
pub enum Players {
    /// `"players": 4`: that many open player entities, nothing else known about them.
    Count(u32),
    /// `"players": [{...}, ...]`: one object per player (fields given; the rest unknown).
    List(Vec<Value>),
}

/// The game state given as input. Everything not given stays Unknown when read (open objects).
#[derive(Clone, Debug, Default)]
pub struct Inputs {
    /// `"level.x"`, `"level.a.b"`, `"self.x"`, `"game.x"`, `"anim.x"`, `"world.x"` -> value.
    /// Paths are lower-case; intermediate objects are created open.
    pub paths: BTreeMap<String, Value>,
    pub players: Option<Players>,
    /// Entity and struct lists for `getent`/`getentarray`/`getstruct`/`getstructarray`, keyed
    /// `"<key>=<value>"` (e.g. `"targetname=door"`).
    pub ents: BTreeMap<String, Vec<Value>>,
}

/// What the VM does when a branch condition is Unknown and no `assume` entry covers it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnknownBranch {
    /// Stop the thread, reporting the line and the reason.
    #[default]
    Stop,
    /// Take the false branch (leave a loop) and record an [`Assumption`]: the policy of
    /// defaults mode (`SimRequest::defaults`).
    TakeFalse,
}

/// `notify_at`: an event the request fires at a virtual time.
#[derive(Clone, Debug)]
pub struct ScheduledNotify {
    pub at_s: f64,
    /// The object: `"level"`, `"self"`, `"players[0]"`, `"level.foo"`.
    pub target: String,
    pub event: String,
    pub args: Vec<Value>,
}

/// A simulation request.
#[derive(Clone, Debug)]
pub struct SimRequest {
    /// The entry function. [`Default`] puts a placeholder here: always set it (or use
    /// [`SimRequest::new`]).
    pub entry: DefId,
    /// `self` of the entry function (an open object/entity built from JSON); `None`: an open
    /// struct labelled "self".
    pub self_obj: Option<Value>,
    pub args: Vec<Value>,
    pub inputs: Inputs,
    /// Dvars by lower-case name.
    pub dvars: BTreeMap<String, Value>,
    /// `"file:line"` (file as its root-relative path, `FileMeta::rel`) -> the truth to assume for an Unknown
    /// branch condition there.
    pub assume: BTreeMap<String, bool>,
    /// Server frame length in seconds (default 0.05).
    pub frame_s: f64,
    /// Max virtual time (default 3600 s).
    pub max_time_s: f64,
    /// Max instructions executed (default 2_000_000), all threads together.
    pub max_steps: u64,
    /// Max call depth (default 64).
    pub max_depth: u32,
    /// Max live threads (default 512).
    pub max_threads: u32,
    /// `Some`: concrete random values from this seed; `None`: random builtins give Ranges.
    pub seed: Option<u64>,
    /// Monte Carlo: run this many times (seeds `seed`, `seed+1`...; `seed` defaults to 0 when
    /// `runs > 1`) and report distributions. Default 1.
    pub runs: u32,
    /// Extra watched targets besides the defaults (entry locals, `level.*`, `self.*`): e.g.
    /// `"level.zombie_vars.x"`, `"self.score"`.
    pub watch: Vec<String>,
    pub notify_at: Vec<ScheduledNotify>,
    pub on_unknown_branch: UnknownBranch,
    pub semantics: Semantics,
    /// Trace deduplication: after this many writes from the same line to the same target, only
    /// the first, the last and the count are kept (default 3).
    pub trace_repeat: u32,
    /// Calls not to run (lower-case `name` or `ns::name`, script functions or builtins), with
    /// the value such a call gives: `None` is Unknown("skipped call <name>"). A thread call
    /// does nothing. For side calls (UI, sound, dialogue) that would stop the run on game state
    /// the question does not need, and predicates whose answer is known (`is_special_round`).
    pub skip: Vec<(String, Option<Value>)>,
    /// Defaults mode: an unset field of a game object reads Undefined, a field of Undefined
    /// reads Undefined, a field written on an undefined game path creates the struct, a call
    /// stopping inside returns Unknown and its caller goes on, and (with
    /// `on_unknown_branch: TakeFalse`) an unknown condition takes the false branch. Each such
    /// guess is an [`Assumption`] in the report. Set both with [`SimRequest::with_defaults`].
    pub defaults: bool,
}

impl SimRequest {
    /// This request in defaults mode (`defaults` and `on_unknown_branch: TakeFalse`), or back
    /// to strict stops.
    pub fn with_defaults(mut self, on: bool) -> SimRequest {
        self.defaults = on;
        self.on_unknown_branch = if on {
            UnknownBranch::TakeFalse
        } else {
            UnknownBranch::Stop
        };
        self
    }

    /// A request for `entry` with every default.
    pub fn new(entry: DefId) -> SimRequest {
        SimRequest {
            entry,
            self_obj: None,
            args: Vec::new(),
            inputs: Inputs::default(),
            dvars: BTreeMap::new(),
            assume: BTreeMap::new(),
            frame_s: 0.05,
            max_time_s: 3600.0,
            max_steps: 2_000_000,
            max_depth: 64,
            max_threads: 512,
            seed: None,
            runs: 1,
            watch: Vec::new(),
            notify_at: Vec::new(),
            on_unknown_branch: UnknownBranch::Stop,
            semantics: Semantics::default(),
            trace_repeat: 3,
            skip: Vec::new(),
            defaults: false,
        }
    }

    /// Parse the JSON arguments of `gsc_simulate` / `gruff eval simulate --inputs`: `args`,
    /// `self`, `inputs` (`{"level.x": 1, ...}`), `players` (N or list), `ents`, `dvars`,
    /// `assume`, `frame_s`, `max_time_s`, `max_steps`, `seed`, `runs`, `watch`, `notify_at`.
    /// Unknown keys are an error (so a typo is not silently ignored).
    pub fn from_json(
        ws: &Workspace,
        entry: DefId,
        j: &serde_json::Value,
    ) -> Result<SimRequest, String> {
        json::parse(ws, entry, j)
    }
}

impl Default for SimRequest {
    fn default() -> SimRequest {
        SimRequest::new(DefId {
            file: FileId(0),
            index: 0,
        })
    }
}

/// Which limit ended a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Steps,
    Time,
    Depth,
    Threads,
}

impl Limit {
    pub fn name(self) -> &'static str {
        match self {
            Limit::Steps => "max_steps",
            Limit::Time => "max_time_s",
            Limit::Depth => "max call depth",
            Limit::Threads => "max threads",
        }
    }
}

/// A thread still alive at the end, and what it waits for.
#[derive(Clone, Debug)]
pub struct WaitingThread {
    pub thread: u32,
    /// The function it is in (innermost frame).
    pub function: String,
    pub line: u32,
    /// "waittill level \"start\"", "wait until 12.5 s"...
    pub on: String,
}

/// How the run ended (for the entry thread; other threads appear in `Waiting` and notes).
#[derive(Clone, Debug)]
pub enum Outcome {
    /// The entry function returned (Undefined for a bare `return`).
    Returned(Value),
    /// The entry thread stopped: unknown branch, unsupported instruction, script error.
    Stopped {
        reason: String,
        /// File as its root-relative path (`FileMeta::rel`).
        file: String,
        line: u32,
    },
    Limit {
        which: Limit,
    },
    /// No thread can run any more; some wait for events or forever.
    Waiting {
        threads: Vec<WaitingThread>,
    },
}

/// Repeated writes from one line, folded (see `SimRequest::trace_repeat`).
#[derive(Clone, Debug)]
pub struct Repeat {
    pub count: u32,
    pub last: Value,
    pub last_time_s: f64,
}

/// One write to a watched target.
#[derive(Clone, Debug)]
pub struct TraceLine {
    pub time_s: f64,
    pub thread: u32,
    pub file: FileId,
    pub line: u32,
    /// `total`, `level.x`, `self.score`, `level.a["k"]`...
    pub target: String,
    pub value: Value,
    /// `Some` when later writes of the same line and target were folded into this one.
    pub repeat: Option<Repeat>,
}

/// min / median / max of a Monte Carlo series.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub min: f64,
    pub median: f64,
    pub max: f64,
    /// How many runs gave a value (a target written in some runs only has fewer than `runs`);
    /// 0: not counted (every run).
    pub n: u32,
}

/// Monte Carlo results.
#[derive(Clone, Debug, Default)]
pub struct MonteCarlo {
    pub runs: u32,
    pub time_s: Stats,
    /// Per watched target with numeric final values.
    pub watched: Vec<(String, Stats)>,
    /// How each run ended, counted ("returned: 97, limit max_time_s: 3").
    pub outcomes: Vec<(String, u32)>,
}

/// What defaults mode guessed instead of stopping (see `SimRequest::defaults`), deduplicated
/// by `key` and counted.
#[derive(Clone, Debug)]
pub struct Assumption {
    /// The dedup key: a path (`level.directed_mode`), `"file:line"` of a branch, or the call.
    pub key: String,
    /// Where it was first made: `"line N"` in the entry's file, else `"<rel>:N"`.
    pub at: String,
    /// What was assumed (`level.directed_mode assumed undefined (...)`).
    pub text: String,
    /// The request fragment that replaces the guess: `"inputs": {"level.x": ...}`.
    pub fix: String,
    /// Made while running the entry function itself (not a callee): ranks first.
    pub in_entry: bool,
    pub kind: AssumptionKind,
    pub uses: u32,
}

/// What an [`Assumption`] guessed; also its rank (inputs first) after `in_entry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AssumptionKind {
    /// A game value read as undefined: give it as input.
    Value,
    /// An unknown condition took the false branch: `assume` (or the input behind it).
    Branch,
    /// An undefined game value whose fields the code writes, created as a struct.
    Struct,
    /// A call stopped inside and was abandoned: `skip`.
    Call,
}

/// The result of [`crate::simulate`].
#[derive(Clone, Debug)]
pub struct SimReport {
    /// `ns::name` of the entry.
    pub entry: String,
    pub outcome: Outcome,
    /// Virtual time at the end; when the entry function returned and only the threads it
    /// started ran on into a limit, the time it returned (a note gives the limit).
    pub time_s: f64,
    pub steps: u64,
    pub trace: Vec<TraceLine>,
    /// The entry function's locals at the end (or when it stopped), in slot order.
    pub final_locals: Vec<(Rc<str>, Value)>,
    /// Final value of every `level.*` field the run wrote (path, value), in first-write order.
    pub writes_to_level: Vec<(String, Value)>,
    /// Every distinct reason something was unknown, in first-seen order.
    pub unknowns: Vec<String>,
    /// Anything else worth saying: int division mattered, by-ref params treated by value...
    pub notes: Vec<String>,
    /// `Some` when `runs > 1`.
    pub monte_carlo: Option<MonteCarlo>,
    /// Defaults mode: the guesses made, most influential first.
    pub assumptions: Vec<Assumption>,
}

impl SimReport {
    /// A report that ran nothing (e.g. the entry could not be lowered).
    pub fn stopped(entry: &str, reason: impl Into<String>) -> SimReport {
        SimReport {
            entry: entry.to_owned(),
            outcome: Outcome::Stopped {
                reason: reason.into(),
                file: String::new(),
                line: 0,
            },
            time_s: 0.0,
            steps: 0,
            trace: Vec::new(),
            final_locals: Vec::new(),
            writes_to_level: Vec::new(),
            unknowns: Vec::new(),
            notes: Vec::new(),
            monte_carlo: None,
            assumptions: Vec::new(),
        }
    }

    /// A compact, line-numbered summary for an LLM (under ~4 KB): outcome, time, steps, the
    /// folded trace, final locals, level writes, unknowns, notes.
    pub fn to_text(&self) -> String {
        render::sim_text(self, None)
    }

    /// [`SimReport::to_text`], naming the file of each trace line when the trace spans several
    /// files of `ws`.
    pub fn to_text_in(&self, ws: &Workspace) -> String {
        render::sim_text(self, Some(ws))
    }
}

/// A constant-propagation result for one assignment target.
#[derive(Clone, Debug)]
pub enum ConstValue {
    Known(Value),
    /// Written inside a loop: the value changes per iteration.
    Varies {
        loop_line: u32,
    },
    /// Not computable without running: the reason.
    Unknown(String),
}

/// One assignment of [`ConstReport`].
#[derive(Clone, Debug)]
pub struct ConstLine {
    pub line: u32,
    /// `x`, `level.x`, `self.x`, `a[2]`...
    pub target: String,
    pub value: ConstValue,
}

/// A loop and its timing.
#[derive(Clone, Debug)]
pub struct LoopTiming {
    /// The loop header's line.
    pub line: u32,
    /// Waits per iteration when every wait duration is known (seconds), e.g. `0.05`.
    pub per_iteration_s: Option<f64>,
    /// "while loop at line 12: wait 0.05 per iteration (20 iterations/s)".
    pub text: String,
}

/// The result of [`crate::constants`].
#[derive(Clone, Debug, Default)]
pub struct ConstReport {
    /// `ns::name`.
    pub function: String,
    /// File as its root-relative path (`FileMeta::rel`).
    pub file: String,
    pub lines: Vec<ConstLine>,
    pub loops: Vec<LoopTiming>,
    pub notes: Vec<String>,
}

/// Size budget of [`ConstReport::to_text`] (bytes).
pub const CONST_TEXT_BUDGET: usize = 3000;

fn clip(t: String, n: usize) -> String {
    if t.chars().count() <= n {
        t
    } else {
        format!("{}...", t.chars().take(n - 3).collect::<String>())
    }
}

impl ConstReport {
    /// A compact, line-numbered rendering for an LLM, under [`CONST_TEXT_BUDGET`] bytes: the
    /// assignments (cut first when too long), then loop timing and notes.
    pub fn to_text(&self) -> String {
        let mut tail = String::new();
        if !self.loops.is_empty() {
            tail.push_str("loop timing:\n");
            for l in &self.loops {
                let _ = writeln!(tail, "- {}", clip(l.text.clone(), 600));
            }
        }
        for n in self.notes.iter().take(8) {
            let _ = writeln!(tail, "note: {}", clip(n.clone(), 200));
        }
        let mut s = format!("constants of {} ({})\n", self.function, self.file);
        if self.lines.is_empty() {
            s.push_str("no assignments\n");
        } else {
            s.push_str("line: target = value\n");
        }
        let budget = CONST_TEXT_BUDGET.saturating_sub(s.len() + tail.len() + 60);
        for (i, l) in self.lines.iter().enumerate() {
            let v = match &l.value {
                ConstValue::Known(v) => display(v),
                ConstValue::Varies { loop_line } => format!("varies (in loop at line {loop_line})"),
                ConstValue::Unknown(why) => format!("unknown ({why})"),
            };
            let row = format!("{}: {} = {}\n", l.line, l.target, clip(v, 160));
            if s.len() + row.len() > budget {
                let rest = &self.lines[i..];
                let _ = writeln!(
                    s,
                    "... {} more assignments (lines {}..{})",
                    rest.len(),
                    rest[0].line,
                    rest[rest.len() - 1].line
                );
                break;
            }
            s.push_str(&row);
        }
        s.push_str(&tail);
        s
    }
}
