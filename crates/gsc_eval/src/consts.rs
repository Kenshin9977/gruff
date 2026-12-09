//! Level 1: constant propagation over one function, without running it.
//!
//! Owner: task A. Works on the AST directly (not the IR), so it does not depend on lowering. For
//! each assignment to a local and each `level.x` / `self.x` field write: the value when known
//! (literals, arithmetic of known values via [`crate::value::binary`], locals set before, a few
//! pure builtins); a value computed in a loop from what the loop changes "varies (in loop at line
//! N)". Branches that disagree give Unknown. Also reports loop timing (waits inside loops).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::Rc;

use gsc_hash::Role;
use gsc_sema::{DefId, FileId, Workspace};
use gsc_syntax::ast::{self, AstNode, Expr, Stmt};
use gsc_syntax::{LineIndex, SyntaxKind, SyntaxNode};

use crate::api::{ConstLine, ConstReport, ConstValue, LoopTiming};
use crate::value::{
    self, binary, display, range, truth, unary, BinOp, FuncRef, GscArray, Key, Truth, UnOp, Value,
};

/// Default server frame length used for `waitframe` and for rounding waits up (older titles:
/// 0.05 s); [`constants_with_frame`] takes another.
pub const FRAME_S: f64 = 0.05;

/// Pure builtins folded when their arguments are known (unless a script function shadows them).
const PURE: &[&str] = &["int", "float", "abs", "min", "max", "floor", "ceil", "sqrt"];

/// Constant propagation over the function `def`, with the default frame ([`FRAME_S`]).
pub fn constants(ws: &Workspace, def: DefId) -> ConstReport {
    constants_with_frame(ws, def, FRAME_S)
}

/// Constant propagation over the function `def`, waits rounded to frames of `frame_s` seconds
/// (non-positive or not finite: [`FRAME_S`]).
pub fn constants_with_frame(ws: &Workspace, def: DefId, frame_s: f64) -> ConstReport {
    let frame_s = if frame_s.is_finite() && frame_s > 0.0 {
        frame_s
    } else {
        FRAME_S
    };
    let d = ws.def(def);
    let mut report = ConstReport {
        function: d.qualified(),
        file: ws.file(def.file).meta.rel.clone(),
        ..ConstReport::default()
    };
    let Some(func) = crate::lower::function_syntax(ws, def) else {
        report.notes.push("not a function with a body".to_owned());
        return report;
    };
    let Some(body) = func.body() else {
        report.notes.push("the function has no body".to_owned());
        return report;
    };
    let text = ws.file(def.file).text();
    let mut cx = Cx {
        ws,
        file: def.file,
        text,
        index: LineIndex::new(text),
        env: Env::new(),
        reachable: true,
        frame_s,
        ctx: Vec::new(),
        cond_depth: 0,
        in_step: false,
        lines: Vec::new(),
        loops: Vec::new(),
        notes: Vec::new(),
    };
    if let Some(params) = func.param_list() {
        for p in params.any_params() {
            match p {
                ast::AnyParam::Param(p) => {
                    let Some(name) = p.name().map(|n| n.text()) else {
                        continue;
                    };
                    let why = match p.default_value().and_then(|d| d.expr()) {
                        Some(e) => match cx.eval(&e) {
                            Ev::V(v) if !v.is_abstract() => {
                                format!("parameter {name}, {} when not given", display(&v))
                            }
                            _ => format!("parameter {name}"),
                        },
                        None => format!("parameter {name}"),
                    };
                    cx.env.insert(name.to_lowercase(), Slot::unknown(why));
                }
                ast::AnyParam::VarargParam(_) => {
                    cx.env
                        .insert("vararg".to_owned(), Slot::unknown("the extra arguments"));
                }
            }
        }
    }
    cx.block(body.stmts());
    report.lines = cx.lines;
    cx.loops.sort_by_key(|l| l.line);
    report.loops = cx.loops;
    report.notes = cx.notes;
    report
}

/// A value, or "changes every pass of the loop at line N".
#[derive(Clone, Debug)]
enum Ev {
    V(Value),
    Varies(u32),
}

impl Ev {
    fn unknown(why: impl Into<String>) -> Ev {
        Ev::V(Value::unknown(why))
    }

    fn same(&self, other: &Ev) -> bool {
        match (self, other) {
            (Ev::Varies(a), Ev::Varies(b)) => a == b,
            (Ev::V(a), Ev::V(b)) => same_value(a, b),
            _ => false,
        }
    }
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Unknown(x), Value::Unknown(y)) => x.why == y.why,
        (Value::Range { .. }, Value::Range { .. }) => display(a) == display(b),
        (Value::Unknown(_) | Value::Range { .. }, _)
        | (_, Value::Unknown(_) | Value::Range { .. }) => false,
        _ => matches!(binary(BinOp::StrictEq, a, b), Value::Int(1)),
    }
}

/// What a name or field path holds, and the line that wrote it (0: not written here).
#[derive(Clone, Debug)]
struct Slot {
    ev: Ev,
    line: u32,
}

impl Slot {
    fn unknown(why: impl Into<String>) -> Slot {
        Slot {
            ev: Ev::unknown(why),
            line: 0,
        }
    }
}

/// Locals by lower-case name, and field paths (`level.x`, `self.a.b`).
type Env = HashMap<String, Slot>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CtxKind {
    Loop,
    Switch,
}

/// A wait seen inside a loop.
struct Wait {
    line: u32,
    /// `wait 0.1`, `waitframe()`.
    text: String,
    secs: Value,
    /// " (step = 0.1 at line 10)".
    via: String,
    conditional: bool,
}

/// An enclosing loop or switch.
struct Ctx {
    kind: CtxKind,
    line: u32,
    /// "while", "for", "foreach", "do-while", "switch".
    name: &'static str,
    breaks: Vec<Env>,
    continues: Vec<Env>,
    waits: Vec<Wait>,
    waittills: Vec<u32>,
    changes: Vec<u32>,
    /// Lines of inner loops that wait.
    inner: Vec<u32>,
    cond_depth: u32,
}

impl Ctx {
    fn new(kind: CtxKind, line: u32, name: &'static str, cond_depth: u32) -> Ctx {
        Ctx {
            kind,
            line,
            name,
            breaks: Vec::new(),
            continues: Vec::new(),
            waits: Vec::new(),
            waittills: Vec::new(),
            changes: Vec::new(),
            inner: Vec::new(),
            cond_depth,
        }
    }
}

struct Cx<'a> {
    ws: &'a Workspace,
    file: FileId,
    text: &'a str,
    index: LineIndex,
    env: Env,
    reachable: bool,
    /// Server frame length (s).
    frame_s: f64,
    ctx: Vec<Ctx>,
    /// Enclosing conditional constructs (if, switch, ternary, `&&`), for "conditional" waits.
    cond_depth: u32,
    /// Inside a `for` step: its writes are not "values changed in the loop".
    in_step: bool,
    lines: Vec<ConstLine>,
    loops: Vec<LoopTiming>,
    notes: Vec<String>,
}

/// How differing values merge: after an if/switch, or at a loop's exit (name, line, the
/// enclosing loop's line).
enum Merge {
    Branch(u32),
    Loop(&'static str, u32, Option<u32>),
}

/// A loop statement's parts.
struct LoopParts {
    name: &'static str,
    line: u32,
    bindings: Vec<String>,
    cond: Option<Expr>,
    body: Option<Stmt>,
    step: Option<Expr>,
}

impl<'a> Cx<'a> {
    fn line(&self, node: &SyntaxNode) -> u32 {
        self.index
            .line_col(self.text, node.text_range().start())
            .line
    }

    fn note(&mut self, s: String) {
        if !self.notes.contains(&s) {
            self.notes.push(s);
        }
    }

    fn innermost_loop(&mut self) -> Option<&mut Ctx> {
        self.ctx.iter_mut().rev().find(|c| c.kind == CtxKind::Loop)
    }

    fn loop_line(&self) -> Option<u32> {
        self.ctx
            .iter()
            .rev()
            .find(|c| c.kind == CtxKind::Loop)
            .map(|c| c.line)
    }

    // ---- statements ----

    fn block(&mut self, stmts: impl Iterator<Item = Stmt>) {
        for s in stmts {
            if !self.reachable {
                let line = self.line(s.syntax());
                self.note(format!("line {line}: never reached"));
                break;
            }
            self.stmt(&s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Block(b) => self.block(b.stmts()),
            Stmt::ExprStmt(e) => {
                if let Some(e) = e.expr() {
                    self.eval(&e);
                }
            }
            Stmt::MacroStmt(m) => {
                if let Some(e) = m.expr() {
                    self.eval(&e);
                }
            }
            Stmt::IfStmt(i) => self.if_stmt(i),
            Stmt::WhileStmt(w) => {
                let parts = LoopParts {
                    name: "while",
                    line: self.line(w.syntax()),
                    bindings: Vec::new(),
                    cond: w.condition(),
                    body: w.body(),
                    step: None,
                };
                self.loop_stmt(w.syntax(), parts)
            }
            Stmt::DoWhileStmt(w) => {
                let parts = LoopParts {
                    name: "do-while",
                    line: self.line(w.syntax()),
                    bindings: Vec::new(),
                    cond: w.condition(),
                    body: w.body(),
                    step: None,
                };
                self.loop_stmt(w.syntax(), parts)
            }
            Stmt::ForStmt(f) => {
                if let Some(e) = f.for_init().and_then(|i| i.expr()) {
                    self.eval(&e);
                }
                let parts = LoopParts {
                    name: "for",
                    line: self.line(f.syntax()),
                    bindings: Vec::new(),
                    cond: f.for_condition().and_then(|c| c.expr()),
                    body: f.body(),
                    step: f.for_step().and_then(|s| s.expr()),
                };
                self.loop_stmt(f.syntax(), parts)
            }
            Stmt::ForeachStmt(f) => {
                if let Some(e) = f.iterable() {
                    self.eval(&e);
                }
                let mut bindings: Vec<String> = Vec::new();
                if let Some(b) = f.foreach_bindings() {
                    bindings.extend(b.names().map(|n| n.text().to_lowercase()));
                    bindings.extend(b.exprs().filter_map(|e| path_key(&e)));
                }
                let parts = LoopParts {
                    name: "foreach",
                    line: self.line(f.syntax()),
                    bindings,
                    cond: None,
                    body: f.body(),
                    step: None,
                };
                self.loop_stmt(f.syntax(), parts)
            }
            Stmt::SwitchStmt(sw) => self.switch_stmt(sw),
            Stmt::BreakStmt(_) => {
                let env = self.env.clone();
                if let Some(c) = self.ctx.last_mut() {
                    c.breaks.push(env);
                }
                self.reachable = false;
            }
            Stmt::ContinueStmt(_) => {
                let env = self.env.clone();
                if let Some(c) = self.innermost_loop() {
                    c.continues.push(env);
                }
                self.reachable = false;
            }
            Stmt::ReturnStmt(r) => {
                if let Some(e) = r.expr() {
                    self.eval(&e);
                }
                self.reachable = false;
            }
            Stmt::WaitStmt(w) => self.wait(w.syntax(), w.expr(), "wait"),
            Stmt::WaitRealTimeStmt(w) => self.wait(w.syntax(), w.expr(), "waitrealtime"),
            Stmt::WaitFrameStmt(w) => self.wait_frames(w.syntax(), Value::Int(1)),
            Stmt::WaittillFrameEndStmt(w) => {
                let line = self.line(w.syntax());
                self.barrier(&format!("waittillframeend at line {line}"));
            }
            Stmt::ConstStmt(c) => {
                let line = self.line(c.syntax());
                if let Some(name) = c.name().map(|n| n.text()) {
                    let ev = match c.expr() {
                        Some(e) => self.eval(&e),
                        None => Ev::V(Value::Undefined),
                    };
                    self.write(name.to_lowercase(), name, ev, line, false);
                }
            }
            Stmt::DevBlockStmt(_) => self.note("dev blocks (/# #/) are skipped".to_owned()),
            Stmt::GotoStmt(g) => {
                let line = self.line(g.syntax());
                self.note(format!(
                    "goto at line {line}: values after it may be wrong (jumps are not followed)"
                ));
            }
            _ => {}
        }
    }

    fn if_stmt(&mut self, i: &ast::IfStmt) {
        let line = self.line(i.syntax());
        let t = match i.condition() {
            Some(c) => self.truth_of(&c),
            None => Truth::Unknown,
        };
        let else_stmt = i.else_branch().and_then(|e| e.stmt());
        let pre = self.env.clone();
        self.cond_depth += 1;
        let mut ends = Vec::new();
        if t != Truth::False {
            if let Some(then) = i.then_branch() {
                self.stmt(&then);
            }
            if self.reachable {
                ends.push(std::mem::take(&mut self.env));
            }
        } else {
            self.note(format!(
                "line {line}: the condition is always false (its branch never runs)"
            ));
        }
        self.env = pre.clone();
        self.reachable = true;
        if t != Truth::True {
            if let Some(e) = &else_stmt {
                self.stmt(e);
            }
            if self.reachable {
                ends.push(std::mem::take(&mut self.env));
            }
        } else if else_stmt.is_some() {
            self.note(format!(
                "line {line}: the condition is always true (else never runs)"
            ));
        }
        self.cond_depth -= 1;
        self.finish_merge(ends, pre, Merge::Branch(line));
    }

    /// Continue with the merge of `ends`; no end: the path stops here.
    fn finish_merge(&mut self, ends: Vec<Env>, pre: Env, how: Merge) {
        if ends.is_empty() {
            self.env = pre;
            self.reachable = false;
        } else {
            self.env = merge(ends, &how);
            self.reachable = true;
        }
    }

    fn switch_stmt(&mut self, sw: &ast::SwitchStmt) {
        let line = self.line(sw.syntax());
        if let Some(e) = sw.expr() {
            self.eval(&e);
        }
        let pre = self.env.clone();
        self.cond_depth += 1;
        self.ctx
            .push(Ctx::new(CtxKind::Switch, line, "switch", self.cond_depth));
        let mut has_default = false;
        let mut prev_end: Option<Env> = None;
        for clause in sw.switch_clauses() {
            has_default |= clause.default_kw_token().is_some();
            self.env = match prev_end.take() {
                Some(fall) => merge(vec![pre.clone(), fall], &Merge::Branch(line)),
                None => pre.clone(),
            };
            self.reachable = true;
            self.block(clause.stmts());
            if self.reachable {
                prev_end = Some(std::mem::take(&mut self.env));
            }
        }
        let c = self.ctx.pop().expect("switch ctx");
        self.cond_depth -= 1;
        let mut ends = c.breaks;
        ends.extend(prev_end);
        if !has_default {
            ends.push(pre.clone());
        }
        self.finish_merge(ends, pre, Merge::Branch(line));
    }

    fn loop_stmt(&mut self, node: &SyntaxNode, p: LoopParts) {
        let line = p.line;
        let pre = self.env.clone();
        let varies = Slot {
            ev: Ev::Varies(line),
            line: 0,
        };
        for key in assigned_keys(node).into_iter().chain(p.bindings) {
            forget_below(&mut self.env, &key);
            self.env.insert(key, varies.clone());
        }
        let do_while = p.name == "do-while";
        let t = match (&p.cond, do_while) {
            (Some(c), false) => self.truth_of(c),
            (None, false) if p.name != "foreach" => Truth::True,
            _ => Truth::Unknown,
        };
        if t == Truth::False {
            self.env = pre;
            self.note(format!("line {line}: the {} loop never runs", p.name));
            return;
        }
        self.ctx
            .push(Ctx::new(CtxKind::Loop, line, p.name, self.cond_depth));
        if let Some(b) = &p.body {
            self.stmt(b);
        }
        // `continue` jumps to the step and the condition too.
        let conts = std::mem::take(&mut self.ctx.last_mut().expect("loop ctx").continues);
        let mut tails: Vec<Env> = conts;
        if self.reachable {
            tails.push(std::mem::take(&mut self.env));
        }
        let mut exits = Vec::new();
        for env in tails {
            self.env = env;
            self.reachable = true;
            if let Some(s) = &p.step {
                self.in_step = true;
                self.eval(s);
                self.in_step = false;
            }
            let t = match &p.cond {
                Some(c) if do_while => self.truth_of(c),
                _ => t,
            };
            if t != Truth::True {
                exits.push(std::mem::take(&mut self.env));
            }
        }
        let c = self.ctx.pop().expect("loop ctx");
        let mut ends = c.breaks.clone();
        ends.extend(exits);
        if !do_while && t != Truth::True {
            ends.push(pre.clone());
        }
        self.loop_timing(&c);
        let outer = self.loop_line();
        self.finish_merge(ends, pre, Merge::Loop(p.name, line, outer));
    }

    fn loop_timing(&mut self, c: &Ctx) {
        if c.waits.is_empty() && c.waittills.is_empty() && c.inner.is_empty() {
            return;
        }
        if let Some(outer) = self.innermost_loop() {
            outer.inner.push(c.line);
        }
        if c.waits.is_empty() && c.waittills.is_empty() {
            return;
        }
        let head = format!("{} loop at line {}", c.name, c.line);
        let (mut lo, mut hi) = (0.0, 0.0);
        let mut parts = Vec::new();
        let mut unknown = Vec::new();
        let mut conditional = Vec::new();
        for w in &c.waits {
            let at = |secs: String| format!("`{}` = {secs} at line {}{}", w.text, w.line, w.via);
            let span = match &w.secs {
                Value::Int(_) | Value::Float(_) => {
                    let s = w.secs.as_f64().unwrap_or(0.0);
                    (s > 0.0).then_some((s, s))
                }
                Value::Range { lo, hi, .. } if *lo > 0.0 => Some((*lo, *hi)),
                _ => None,
            };
            match span {
                Some((a, b)) if !w.conditional => {
                    lo += a;
                    hi += b;
                    parts.push(at(secs_text(a, b)));
                }
                Some((a, b)) => conditional.push(at(secs_text(a, b))),
                None => {
                    let why = match &w.secs {
                        Value::Unknown(u) => u.why.clone(),
                        other => display(other),
                    };
                    unknown.push(format!("`{}` at line {} ({why})", w.text, w.line));
                }
            }
        }
        let mut per = None;
        let mut text = if !unknown.is_empty() && parts.is_empty() {
            format!(
                "{head}: waits {}, not known here: find that value before turning per-pass values into per-second ones.",
                unknown.join(", ")
            )
        } else if !unknown.is_empty() {
            format!(
                "{head}: one pass lasts more than {} ({}) plus {}.",
                secs_text(lo, hi),
                parts.join("; "),
                unknown.join(", ")
            )
        } else if parts.is_empty() {
            format!("{head}: no wait runs on every pass.")
        } else {
            let rate = if lo == hi {
                per = Some(lo);
                num(1.0 / lo)
            } else {
                format!("{} .. {}", num(1.0 / hi), num(1.0 / lo))
            };
            let mut t = format!(
                "{head}: one pass lasts {} ({}), so {rate} passes per second.",
                secs_text(lo, hi),
                parts.join("; ")
            );
            let changes: Vec<String> = c
                .changes
                .iter()
                .filter(|l| !c.waits.iter().any(|w| w.line == **l))
                .take(6)
                .map(|l| l.to_string())
                .collect();
            if !changes.is_empty() {
                let _ = write!(
                    t,
                    " Values changed in this loop ({} {}) change per pass: per second = per-pass change x {rate}.",
                    if changes.len() == 1 { "line" } else { "lines" },
                    changes.join(", ")
                );
            }
            t
        };
        if !conditional.is_empty() {
            let _ = write!(
                text,
                " Also {} only when its branch runs.",
                conditional.join(", ")
            );
            per = None;
        }
        if !c.waittills.is_empty() {
            let _ = write!(
                text,
                " Also waits for an event (waittill at line {}): passes follow that event.",
                join_lines(&c.waittills)
            );
            per = None;
        }
        if !c.inner.is_empty() {
            let _ = write!(
                text,
                " Plus the time of the inner loop(s) at line {}.",
                join_lines(&c.inner)
            );
            per = None;
        }
        self.loops.push(LoopTiming {
            line: c.line,
            per_iteration_s: per,
            text,
        });
    }

    fn wait(&mut self, node: &SyntaxNode, e: Option<Expr>, kw: &str) {
        let line = self.line(node);
        let Some(e) = e else {
            self.record_wait(
                line,
                kw.to_owned(),
                Value::unknown("no duration"),
                String::new(),
            );
            return;
        };
        let ev = self.eval(&e);
        let shown = compact(&e.syntax().text().to_string());
        let mut via = String::new();
        if let Expr::NameRef(n) = strip_parens(&e) {
            if let Some(slot) = self.env.get(&n.text().to_lowercase()) {
                if let (Ev::V(v), true) = (&slot.ev, slot.line > 0) {
                    if !v.is_unknown() {
                        via = format!(" ({} = {} at line {})", n.text(), display(v), slot.line);
                    }
                }
            }
        }
        let secs = round_to_frames(&ev_value(ev), self.frame_s);
        self.record_wait(line, format!("{kw} {shown}"), secs, via);
    }

    fn wait_frames(&mut self, node: &SyntaxNode, frames: Value) {
        let line = self.line(node);
        let secs = binary(BinOp::Mul, &frames, &Value::Float(self.frame_s));
        let text = match &frames {
            Value::Int(1) => "waitframe()".to_owned(),
            other => format!("waitframe({})", display(other)),
        };
        self.record_wait(line, text, secs, String::new());
    }

    fn record_wait(&mut self, line: u32, text: String, secs: Value, via: String) {
        let depth = self.cond_depth;
        if let Some(c) = self.innermost_loop() {
            let conditional = depth > c.cond_depth;
            c.waits.push(Wait {
                line,
                text,
                secs,
                via,
                conditional,
            });
        }
        self.barrier(&format!("the wait at line {line}"));
    }

    /// Time passes or other code runs: field values seen so far may have changed.
    fn barrier(&mut self, what: &str) {
        for (k, slot) in self.env.iter_mut() {
            if k.contains('.') && matches!(&slot.ev, Ev::V(v) if !v.is_unknown()) {
                slot.ev = Ev::unknown(format!("{k} may change during {what}"));
            }
        }
    }

    fn truth_of(&mut self, e: &Expr) -> Truth {
        match self.eval(e) {
            Ev::V(v) => truth(&v),
            Ev::Varies(_) => Truth::Unknown,
        }
    }

    // ---- writes ----

    /// Record a write of `ev` to `target`; `key` (when not empty) is what later reads find.
    fn write(&mut self, key: String, target: String, ev: Ev, line: u32, change: bool) {
        let value = match &ev {
            Ev::Varies(l) => ConstValue::Varies { loop_line: *l },
            Ev::V(Value::Unknown(u)) => ConstValue::Unknown(u.why.clone()),
            Ev::V(v) => ConstValue::Known(v.clone()),
        };
        self.lines.push(ConstLine {
            line,
            target,
            value,
        });
        if change && !self.in_step {
            if let Some(c) = self.innermost_loop() {
                if !c.changes.contains(&line) {
                    c.changes.push(line);
                }
            }
        }
        if !key.is_empty() {
            forget_below(&mut self.env, &key);
            self.env.insert(key, Slot { ev, line });
        }
    }

    /// An assignment: `target op= rhs` (`op` None for `=`), or `++`/`--` (`rhs` None).
    fn assign(
        &mut self,
        node: &SyntaxNode,
        target: &Expr,
        op: Option<BinOp>,
        rhs: Option<&Expr>,
    ) -> Ev {
        let line = self.line(node);
        let new = match (op, rhs) {
            (None, Some(r)) => self.eval(r),
            (Some(op), r) => {
                let cur = self.eval(target);
                let r = match r {
                    Some(r) => self.eval(r),
                    None => Ev::V(Value::Int(1)),
                };
                combine(op, cur, r)
            }
            (None, None) => Ev::V(Value::Undefined),
        };
        let key = path_key(target);
        let change = op.is_some()
            || rhs.is_some_and(|r| key.as_ref().is_some_and(|k| mentions(r.syntax(), k)));
        match key {
            Some(key) => {
                let shown = match strip_parens(target) {
                    Expr::NameRef(n) => n.text(),
                    _ => key.clone(),
                };
                self.write(key, shown, new.clone(), line, change);
            }
            None => {
                let shown = compact(&target.syntax().text().to_string());
                self.write(String::new(), shown, new.clone(), line, change);
                if let Some(root) = root_key(target) {
                    let ev = match self.env.get(&root).map(|s| &s.ev) {
                        Some(Ev::Varies(l)) => Ev::Varies(*l),
                        _ => Ev::unknown(format!("{root} was changed at line {line}")),
                    };
                    forget_below(&mut self.env, &root);
                    self.env.insert(root, Slot { ev, line });
                }
            }
        }
        new
    }

    // ---- expressions ----

    fn eval(&mut self, e: &Expr) -> Ev {
        match e {
            Expr::Literal(l) => Ev::V(self.literal(l)),
            Expr::NameRef(n) => {
                let key = n.text().to_lowercase();
                if is_object(&key) {
                    return Ev::unknown(format!("the {key} object"));
                }
                match self.env.get(&key) {
                    Some(s) => s.ev.clone(),
                    None => Ev::V(Value::Undefined),
                }
            }
            Expr::ParenExpr(p) => match p.expr() {
                Some(e) => self.eval(&e),
                None => Ev::V(Value::Undefined),
            },
            Expr::FieldExpr(f) => self.field(f),
            Expr::IndexExpr(i) => {
                let base = i.base().map(|b| self.eval(&b));
                let idx = i.index().map(|x| self.eval(&x));
                match (base, idx) {
                    (Some(Ev::Varies(l)), _) | (_, Some(Ev::Varies(l))) => Ev::Varies(l),
                    (Some(Ev::V(b)), Some(Ev::V(k))) => Ev::V(index(&b, &k)),
                    _ => Ev::unknown("incomplete index"),
                }
            }
            Expr::PrefixExpr(p) => {
                let Some(inner) = p.expr() else {
                    return Ev::unknown("incomplete prefix");
                };
                if p.plus2_token().is_some() || p.minus2_token().is_some() {
                    let op = if p.plus2_token().is_some() {
                        BinOp::Add
                    } else {
                        BinOp::Sub
                    };
                    return self.assign(p.syntax(), &inner, Some(op), None);
                }
                let op = if p.bang_token().is_some() {
                    UnOp::Not
                } else if p.tilde_token().is_some() {
                    UnOp::BitNot
                } else if p.minus_token().is_some() {
                    UnOp::Neg
                } else {
                    UnOp::Plus
                };
                match self.eval(&inner) {
                    Ev::V(v) => Ev::V(unary(op, &v)),
                    varies => varies,
                }
            }
            Expr::PostfixExpr(p) => {
                let Some(inner) = p.expr() else {
                    return Ev::unknown("incomplete postfix");
                };
                let old = self.eval(&inner);
                let op = if p.plus2_token().is_some() {
                    BinOp::Add
                } else {
                    BinOp::Sub
                };
                self.assign(p.syntax(), &inner, Some(op), None);
                old
            }
            Expr::BinExpr(b) => self.bin(b),
            Expr::AssignExpr(a) => {
                let (Some(lhs), Some(rhs)) = (a.lhs(), a.rhs()) else {
                    return Ev::unknown("incomplete assignment");
                };
                match a.op().and_then(|t| assign_op(t.kind())) {
                    Some(op) => self.assign(a.syntax(), &lhs, op, Some(&rhs)),
                    None => Ev::unknown("assignment operator"),
                }
            }
            Expr::TernaryExpr(t) => self.ternary(t),
            Expr::IsExpr(i) => self.is_expr(i),
            Expr::VectorExpr(v) => {
                let mut c = [0.0; 3];
                for (k, p) in [v.x(), v.y(), v.z()].iter().enumerate() {
                    match p.as_ref().map(|p| self.eval(p)) {
                        Some(Ev::Varies(l)) => return Ev::Varies(l),
                        Some(Ev::V(x)) => match x.as_f64() {
                            Some(f) => c[k] = f,
                            None if x.is_unknown() => return Ev::V(x),
                            None => return Ev::unknown(format!("vector of {}", display(&x))),
                        },
                        None => return Ev::unknown("incomplete vector"),
                    }
                }
                Ev::V(Value::Vector(c))
            }
            Expr::ArrayExpr(a) => self.array(a),
            Expr::StructExpr(s) => {
                let line = self.line(s.syntax());
                let v = Value::new_struct(&format!("struct@line {line}"));
                for f in s.struct_fields() {
                    let name = f.key().map(|k| match &k {
                        Expr::NameRef(n) => n.text().to_lowercase(),
                        Expr::Literal(_) => match self.eval(&k) {
                            Ev::V(Value::Str(s)) => s.to_lowercase(),
                            _ => compact(&k.syntax().text().to_string()),
                        },
                        other => compact(&other.syntax().text().to_string()),
                    });
                    let val = f.value().map(|x| self.eval(&x));
                    if let (Some(name), Some(val), Some(fields)) = (name, val, v.fields()) {
                        fields.borrow_mut().set(name.into(), ev_value(val));
                    }
                }
                Ev::V(v)
            }
            Expr::CastExpr(c) => {
                let ty = c.ty().map(|t| t.text().to_lowercase()).unwrap_or_default();
                match c.expr().map(|x| self.eval(&x)) {
                    Some(Ev::V(v)) => Ev::V(
                        fold_pure(&ty, &[v])
                            .unwrap_or_else(|| Value::unknown(format!("({ty}) cast"))),
                    ),
                    Some(varies) => varies,
                    None => Ev::unknown("incomplete cast"),
                }
            }
            Expr::FunctionRef(f) => {
                let (ns, name) = match (f.qualified_ref(), f.name_ref()) {
                    (Some(q), _) => (
                        q.qualifier()
                            .map(|q| compact(&q.syntax().text().to_string())),
                        q.name_ref().map(|n| n.text()).unwrap_or_default(),
                    ),
                    (None, Some(n)) => (None, n.text()),
                    _ => (None, String::new()),
                };
                Ev::V(Value::Func(FuncRef::Unresolved {
                    ns: ns.map(Into::into),
                    name: name.into(),
                }))
            }
            Expr::CallExpr(c) => self.call(c),
            Expr::PointerCallExpr(p) => {
                let line = self.line(p.syntax());
                self.eval_args(p.arg_list());
                self.barrier(&format!("the call at line {line}"));
                Ev::unknown(format!(
                    "result of the pointer call at line {line} (calls are not followed here)"
                ))
            }
            Expr::MethodCallExpr(m) => {
                let line = self.line(m.syntax());
                self.eval_args(m.arg_list());
                self.barrier(&format!("the call at line {line}"));
                Ev::unknown(format!(
                    "result of the method call at line {line} (calls are not followed here)"
                ))
            }
            other => Ev::unknown(format!(
                "{} is not evaluated here",
                compact(&other.syntax().text().to_string())
            )),
        }
    }

    fn literal(&self, l: &ast::Literal) -> Value {
        let Some(tok) = l.token() else {
            return Value::unknown("empty literal");
        };
        let t = tok.text();
        match tok.kind() {
            SyntaxKind::INT_NUMBER => parse_int(t)
                .map(Value::Int)
                .unwrap_or_else(|| Value::unknown(format!("int literal {t}"))),
            SyntaxKind::FLOAT_NUMBER => t
                .trim_end_matches(['f', 'F'])
                .parse::<f64>()
                .map(Value::Float)
                .unwrap_or_else(|_| Value::unknown(format!("float literal {t}"))),
            SyntaxKind::STRING => Value::Str(unquote(t).into()),
            SyntaxKind::ISTRING => Value::IStr(unquote(t.trim_start_matches('&')).into()),
            SyntaxKind::HASH_STRING => {
                let inner = unquote(t.trim_start_matches('#'));
                match self
                    .ws
                    .scheme_of(self.file)
                    .and_then(|s| s.key(Role::String, &inner))
                {
                    Some(h) => Value::Hash(h),
                    None => Value::unknown(format!("hash {t} (this game does not hash strings)")),
                }
            }
            SyntaxKind::TRUE_KW => Value::Int(1),
            SyntaxKind::FALSE_KW => Value::Int(0),
            SyntaxKind::UNDEFINED_KW => Value::Undefined,
            _ => Value::unknown(format!("literal {t}")),
        }
    }

    fn field(&mut self, f: &ast::FieldExpr) -> Ev {
        let name = f.field().map(|n| n.text().to_lowercase());
        if let Some(key) = path_key(&Expr::FieldExpr(f.clone())) {
            if let Some(s) = self.env.get(&key) {
                return s.ev.clone();
            }
            if name.as_deref() != Some("size") {
                return Ev::unknown(format!("{key} is not set earlier in this function"));
            }
        }
        let base = match f.base() {
            Some(b) => self.eval(&b),
            None => return Ev::unknown("field of nothing"),
        };
        match (base, name.as_deref()) {
            (Ev::Varies(l), _) => Ev::Varies(l),
            (Ev::V(b), Some("size")) => Ev::V(size(&b)),
            (Ev::V(b), Some(n)) => match b.fields() {
                Some(fields) => Ev::V(fields.borrow().get(n)),
                None if b.is_unknown() => Ev::V(b),
                None => Ev::unknown(format!("field {n} of {}", display(&b))),
            },
            _ => Ev::unknown("field"),
        }
    }

    fn array(&mut self, a: &ast::ArrayExpr) -> Ev {
        let mut arr = GscArray::new();
        let elements: Vec<_> = a.array_elements().collect();
        if elements.is_empty() {
            for x in a.exprs() {
                match self.eval(&x) {
                    Ev::Varies(l) => return Ev::Varies(l),
                    Ev::V(v) => arr.set(Key::Int(arr.len() as i64), v),
                }
            }
        } else {
            for el in elements {
                let k = el.key().map(|k| self.eval(&k));
                let v = el.value().map(|v| self.eval(&v));
                match (k, v) {
                    (Some(Ev::Varies(l)), _) | (_, Some(Ev::Varies(l))) => return Ev::Varies(l),
                    (Some(Ev::V(k)), Some(Ev::V(v))) => match Key::from_value(&k) {
                        Some(k) => arr.set(k, v),
                        None => return Ev::unknown("array literal with an unknown key"),
                    },
                    (None, Some(Ev::V(v))) => arr.set(Key::Int(arr.len() as i64), v),
                    _ => return Ev::unknown("incomplete array literal"),
                }
            }
        }
        Ev::V(Value::Array(Rc::new(RefCell::new(arr))))
    }

    fn ternary(&mut self, t: &ast::TernaryExpr) -> Ev {
        let line = self.line(t.syntax());
        let c = match t.condition() {
            Some(c) => self.truth_of(&c),
            None => Truth::Unknown,
        };
        self.cond_depth += 1;
        let a = t.then_value().map(|x| self.eval(&x));
        let b = t.else_value().map(|x| self.eval(&x));
        self.cond_depth -= 1;
        let (Some(a), Some(b)) = (a, b) else {
            return Ev::unknown("incomplete ternary");
        };
        match c {
            Truth::True => a,
            Truth::False => b,
            Truth::Unknown if a.same(&b) => a,
            Truth::Unknown => match (a, b) {
                (Ev::Varies(l), _) | (_, Ev::Varies(l)) => Ev::Varies(l),
                _ => Ev::unknown(format!("depends on the condition at line {line}")),
            },
        }
    }

    fn bin(&mut self, b: &ast::BinExpr) -> Ev {
        let Some(kind) = b.op().map(|t| t.kind()) else {
            return Ev::unknown("binary operator");
        };
        let (Some(l), Some(r)) = (b.lhs(), b.rhs()) else {
            return Ev::unknown("incomplete expression");
        };
        let a = self.eval(&l);
        match kind {
            SyntaxKind::AMP2 | SyntaxKind::PIPE2 => {
                let and = kind == SyntaxKind::AMP2;
                if let Ev::V(v) = &a {
                    match (truth(v), and) {
                        (Truth::False, true) => return Ev::V(Value::Int(0)),
                        (Truth::True, false) => return Ev::V(Value::Int(1)),
                        _ => {}
                    }
                }
                self.cond_depth += 1;
                let c = self.eval(&r);
                self.cond_depth -= 1;
                combine(if and { BinOp::And } else { BinOp::Or }, a, c)
            }
            SyntaxKind::QUESTION2 => match a {
                Ev::V(Value::Undefined) => self.eval(&r),
                Ev::V(v) if !v.is_abstract() => Ev::V(v),
                other => {
                    self.eval(&r);
                    other
                }
            },
            k => {
                let c = self.eval(&r);
                match bin_op(k) {
                    Some(op) => combine(op, a, c),
                    None => Ev::unknown(format!("operator {k:?}")),
                }
            }
        }
    }

    fn is_expr(&mut self, i: &ast::IsExpr) -> Ev {
        let Some(e) = i.expr() else {
            return Ev::unknown("incomplete is");
        };
        let v = match self.eval(&e) {
            Ev::V(v) => v,
            varies => return varies,
        };
        let r = if i.undefined_kw_token().is_some() {
            match &v {
                Value::Unknown(_) => return Ev::V(v),
                Value::Undefined => true,
                _ => false,
            }
        } else if let Some(t) = i.ident_token() {
            let want = match t.text().to_lowercase().as_str() {
                "int" => "int",
                "float" => "float",
                "string" => "string",
                "array" => "array",
                "struct" => "struct",
                "vec" | "vector" => "vector",
                "function" => "function",
                "hash" => "hash",
                _ => return Ev::unknown(format!("is {}", t.text())),
            };
            match &v {
                Value::Unknown(_) | Value::Range { .. } => {
                    return Ev::unknown(format!("type of {}", display(&v)))
                }
                _ => v.type_name() == want,
            }
        } else if i.function_kw_token().is_some() {
            matches!(v, Value::Func(_))
        } else {
            return Ev::unknown("is test");
        };
        Ev::V(Value::bool(r != i.not_kw_token().is_some()))
    }

    fn eval_args(&mut self, args: Option<ast::ArgList>) -> Vec<Ev> {
        let exprs: Vec<Expr> = args.map(|a| a.exprs().collect()).unwrap_or_default();
        exprs.iter().map(|x| self.eval(x)).collect()
    }

    fn call(&mut self, c: &ast::CallExpr) -> Ev {
        let line = self.line(c.syntax());
        let (qualified, name) = match c.callee() {
            Some(Expr::NameRef(n)) => (false, n.text()),
            Some(Expr::QualifiedRef(q)) => (true, compact(&q.syntax().text().to_string())),
            _ => (false, String::new()),
        };
        let lname = name.to_lowercase();
        if let Some(r) = c.receiver() {
            self.eval(&r);
        }
        if !qualified && matches!(lname.as_str(), "waittill" | "waittillmatch") {
            let skip = if lname == "waittill" { 1 } else { 2 };
            let args: Vec<Expr> = c
                .arg_list()
                .map(|a| a.exprs().collect())
                .unwrap_or_default();
            for a in args.iter().take(skip) {
                self.eval(a);
            }
            let in_loop = self.loop_line();
            for a in args.iter().skip(skip) {
                if let Expr::NameRef(n) = a {
                    let ev = match in_loop {
                        Some(l) => Ev::Varies(l),
                        None => Ev::unknown(format!("set by the waittill at line {line}")),
                    };
                    self.env.insert(n.text().to_lowercase(), Slot { ev, line });
                }
            }
            if let Some(l) = self.innermost_loop() {
                l.waittills.push(line);
            }
            self.barrier(&format!("the waittill at line {line}"));
            return Ev::unknown(format!("result of {name} at line {line}"));
        }
        let args = self.eval_args(c.arg_list());
        if !qualified && lname == "waitframe" {
            let frames = match args.into_iter().next() {
                None => Value::Int(1),
                Some(ev) => ev_value(ev),
            };
            self.wait_frames(c.syntax(), frames);
            return Ev::V(Value::Undefined);
        }
        let plain = !qualified && c.receiver().is_none() && c.modifier().is_none();
        let script = !self.ws.callables_named(&name).is_empty()
            || !self.ws.callables_named(&lname).is_empty();
        if plain && !script && PURE.contains(&lname.as_str()) {
            if let Some(l) = args.iter().find_map(|a| match a {
                Ev::Varies(l) => Some(*l),
                Ev::V(_) => None,
            }) {
                return Ev::Varies(l);
            }
            let vals: Vec<Value> = args.into_iter().map(ev_value).collect();
            return Ev::V(
                fold_pure(&lname, &vals)
                    .unwrap_or_else(|| Value::unknown(format!("{lname}() of these arguments"))),
            );
        }
        if plain && !script {
            if let Some(v) = random_range(&lname, &args) {
                return Ev::V(v);
            }
        }
        if !qualified && lname == "endon" {
            return Ev::V(Value::Undefined);
        }
        self.barrier(&format!("the call to {name} at line {line}"));
        if script {
            Ev::unknown(format!(
                "result of {name}() at line {line} (calls are not followed here)"
            ))
        } else {
            Ev::unknown(format!("builtin {name}() at line {line}"))
        }
    }
}

fn ev_value(ev: Ev) -> Value {
    match ev {
        Ev::V(v) => v,
        Ev::Varies(l) => Value::unknown(format!("varies in the loop at line {l}")),
    }
}

fn combine(op: BinOp, a: Ev, b: Ev) -> Ev {
    match (a, b) {
        (Ev::Varies(l), _) | (_, Ev::Varies(l)) => Ev::Varies(l),
        (Ev::V(a), Ev::V(b)) => Ev::V(binary(op, &a, &b)),
    }
}

fn join_lines(ls: &[u32]) -> String {
    ls.iter()
        .map(|l| l.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Merge the environments at the ends of branches or at a loop's exits.
fn merge(mut ends: Vec<Env>, how: &Merge) -> Env {
    if ends.len() == 1 && matches!(how, Merge::Branch(_)) {
        return ends.pop().unwrap_or_default();
    }
    let keys: HashSet<String> = ends.iter().flat_map(|e| e.keys().cloned()).collect();
    let mut out = Env::new();
    for k in keys {
        let slots: Vec<Option<&Slot>> = ends.iter().map(|e| e.get(&k)).collect();
        let first = slots[0];
        let all_same = slots.iter().all(|s| match (*s, first) {
            (Some(a), Some(b)) => a.ev.same(&b.ev),
            (None, None) => true,
            (Some(a), None) | (None, Some(a)) => matches!(a.ev, Ev::V(Value::Undefined)),
        });
        let line = slots.iter().flatten().map(|s| s.line).max().unwrap_or(0);
        let varies = slots.iter().flatten().find_map(|s| match s.ev {
            Ev::Varies(l) => Some(l),
            Ev::V(_) => None,
        });
        let ev = match (how, all_same, varies) {
            (Merge::Branch(_), true, _) => match first {
                Some(s) => s.ev.clone(),
                None => continue,
            },
            (Merge::Branch(_), false, Some(l)) => Ev::Varies(l),
            (Merge::Branch(at), false, None) => {
                Ev::unknown(format!("depends on the branch at line {at}"))
            }
            (Merge::Loop(..), true, None) => match first {
                Some(s) => s.ev.clone(),
                None => continue,
            },
            (Merge::Loop(name, at, outer), _, _) => match outer {
                Some(o) => Ev::Varies(*o),
                None => Ev::unknown(format!("changed by the {name} loop at line {at}")),
            },
        };
        out.insert(k, Slot { ev, line });
    }
    out
}

/// Remove the paths under `key` (`level.a` -> `level.a.b`).
fn forget_below(env: &mut Env, key: &str) {
    let dot = format!("{key}.");
    env.retain(|k, _| !k.starts_with(&dot));
}

fn is_object(key: &str) -> bool {
    matches!(key, "level" | "self" | "game" | "anim" | "world")
}

fn strip_parens(e: &Expr) -> Expr {
    match e {
        Expr::ParenExpr(p) => p
            .expr()
            .map(|x| strip_parens(&x))
            .unwrap_or_else(|| e.clone()),
        other => other.clone(),
    }
}

/// The env key of a local, or of a field path rooted at level/self/game/anim/world.
fn path_key(e: &Expr) -> Option<String> {
    match strip_parens(e) {
        Expr::NameRef(n) => {
            let k = n.text().to_lowercase();
            (!is_object(&k)).then_some(k)
        }
        Expr::FieldExpr(f) => {
            let name = f.field()?.text().to_lowercase();
            let base_key = match strip_parens(&f.base()?) {
                Expr::NameRef(n) => {
                    let k = n.text().to_lowercase();
                    if !is_object(&k) {
                        return None;
                    }
                    k
                }
                b @ Expr::FieldExpr(_) => path_key(&b)?,
                _ => return None,
            };
            Some(format!("{base_key}.{name}"))
        }
        _ => None,
    }
}

/// The tracked root of an element or field write (`a` in `a[0] = 1`, `level.a` in
/// `level.a[0] = 1`, `s` in `s.x = 1`).
fn root_key(e: &Expr) -> Option<String> {
    let b = match strip_parens(e) {
        Expr::IndexExpr(i) => i.base()?,
        Expr::FieldExpr(f) => f.base()?,
        _ => return None,
    };
    path_key(&b).or_else(|| root_key(&b))
}

/// Keys written anywhere under `node` (assignments, `++`/`--`, roots of element writes,
/// waittill bindings, `const`).
fn assigned_keys(node: &SyntaxNode) -> HashSet<String> {
    let mut out = HashSet::new();
    for d in node.descendants() {
        let target = if let Some(a) = ast::AssignExpr::cast(d.clone()) {
            a.lhs()
        } else if let Some(p) = ast::PrefixExpr::cast(d.clone()) {
            (p.plus2_token().is_some() || p.minus2_token().is_some())
                .then(|| p.expr())
                .flatten()
        } else if let Some(p) = ast::PostfixExpr::cast(d.clone()) {
            p.expr()
        } else if let Some(c) = ast::ConstStmt::cast(d.clone()) {
            out.extend(c.name().map(|n| n.text().to_lowercase()));
            None
        } else if let Some(c) = ast::CallExpr::cast(d.clone()) {
            let name = match c.callee() {
                Some(Expr::NameRef(n)) => n.text().to_lowercase(),
                _ => String::new(),
            };
            let skip = match name.as_str() {
                "waittill" => 1,
                "waittillmatch" => 2,
                _ => usize::MAX,
            };
            if let Some(args) = c.arg_list() {
                out.extend(args.exprs().skip(skip).filter_map(|a| match a {
                    Expr::NameRef(n) => Some(n.text().to_lowercase()),
                    _ => None,
                }));
            }
            None
        } else {
            None
        };
        if let Some(k) = target.and_then(|t| path_key(&t).or_else(|| root_key(&t))) {
            out.insert(k);
        }
    }
    out
}

/// Does `node` read `key` (a local name or a field path)?
fn mentions(node: &SyntaxNode, key: &str) -> bool {
    std::iter::once(node.clone())
        .chain(node.descendants())
        .filter_map(Expr::cast)
        .any(|e| {
            matches!(e, Expr::NameRef(_) | Expr::FieldExpr(_))
                && path_key(&e).as_deref() == Some(key)
        })
}

/// Source text with whitespace runs collapsed, capped.
fn compact(s: &str) -> String {
    let c = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if c.chars().count() > 48 {
        let t: String = c.chars().take(45).collect();
        format!("{t}...")
    } else {
        c
    }
}

fn parse_int(t: &str) -> Option<i64> {
    let t = t.trim();
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return i64::from_str_radix(h, 16).ok();
    }
    if let Some(b) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        return i64::from_str_radix(b, 2).ok();
    }
    t.parse().ok()
}

/// The text of a string literal token: quotes removed, `\n \t \r \" \\` unescaped.
fn unquote(t: &str) -> String {
    let inner = t.strip_prefix('"').unwrap_or(t);
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

fn assign_op(k: SyntaxKind) -> Option<Option<BinOp>> {
    use SyntaxKind as K;
    Some(match k {
        K::EQ => None,
        K::PLUSEQ => Some(BinOp::Add),
        K::MINUSEQ => Some(BinOp::Sub),
        K::STAREQ => Some(BinOp::Mul),
        K::SLASHEQ => Some(BinOp::Div),
        K::PERCENTEQ => Some(BinOp::Mod),
        K::AMPEQ => Some(BinOp::BitAnd),
        K::PIPEEQ => Some(BinOp::BitOr),
        K::CARETEQ => Some(BinOp::BitXor),
        K::SHLEQ => Some(BinOp::Shl),
        K::SHREQ => Some(BinOp::Shr),
        _ => return None,
    })
}

fn bin_op(k: SyntaxKind) -> Option<BinOp> {
    use SyntaxKind as K;
    Some(match k {
        K::PLUS => BinOp::Add,
        K::MINUS => BinOp::Sub,
        K::STAR => BinOp::Mul,
        K::SLASH => BinOp::Div,
        K::PERCENT => BinOp::Mod,
        K::AMP => BinOp::BitAnd,
        K::PIPE => BinOp::BitOr,
        K::CARET => BinOp::BitXor,
        K::SHL => BinOp::Shl,
        K::SHR => BinOp::Shr,
        K::EQ2 => BinOp::Eq,
        K::NEQ => BinOp::Ne,
        K::EQ3 => BinOp::StrictEq,
        K::NEQ2 => BinOp::StrictNe,
        K::LT => BinOp::Lt,
        K::LTEQ => BinOp::Le,
        K::GT => BinOp::Gt,
        K::GTEQ => BinOp::Ge,
        _ => return None,
    })
}

/// `x.size` on a value.
fn size(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Int(a.borrow().len() as i64),
        Value::Str(s) | Value::IStr(s) => Value::Int(s.chars().count() as i64),
        Value::Unknown(_) => v.clone(),
        other => Value::unknown(format!("size of {}", display(other))),
    }
}

/// `b[k]` on known values.
fn index(b: &Value, k: &Value) -> Value {
    match (b, k) {
        (Value::Unknown(_), _) => b.clone(),
        (_, Value::Unknown(_)) => k.clone(),
        (Value::Vector(c), Value::Int(i)) if (0..3).contains(i) => Value::Float(c[*i as usize]),
        (Value::Array(a), k) => match Key::from_value(k) {
            Some(k) => a.borrow().get(&k),
            None => Value::unknown(format!("element {} of an array", display(k))),
        },
        (Value::Str(s), Value::Int(i)) if *i >= 0 => s
            .chars()
            .nth(*i as usize)
            .map(|c| Value::Str(c.to_string().into()))
            .unwrap_or(Value::Undefined),
        _ => Value::unknown(format!("{}[{}]", display(b), display(k))),
    }
}

/// `int`, `float`, `abs`, `min`, `max`, `floor`, `ceil`, `sqrt` on values (`(int) x` too);
/// `None`: not foldable. Ranges give ranges, Unknown stays Unknown.
pub fn fold_pure(name: &str, args: &[Value]) -> Option<Value> {
    if let Some(u) = args.iter().find(|a| a.is_unknown()) {
        return Some(u.clone());
    }
    let one = args.first().filter(|_| args.len() == 1);
    Some(match name {
        "int" => match one? {
            Value::Int(i) => Value::Int(*i),
            Value::Float(f) => Value::Int(f.trunc() as i64),
            Value::Str(s) => Value::Int(atoi(s)),
            Value::Range { lo, hi, .. } => range(lo.trunc(), hi.trunc(), true),
            _ => return None,
        },
        "float" => match one? {
            Value::Int(i) => Value::Float(*i as f64),
            Value::Float(f) => Value::Float(*f),
            Value::Str(s) => Value::Float(s.trim().parse().unwrap_or(0.0)),
            Value::Range { lo, hi, .. } => Value::Range {
                lo: *lo,
                hi: *hi,
                int: false,
            },
            _ => return None,
        },
        "abs" => match one? {
            Value::Int(i) => Value::Int(i.wrapping_abs()),
            Value::Float(f) => Value::Float(f.abs()),
            Value::Range { lo, hi, int } => {
                if *lo >= 0.0 {
                    range(*lo, *hi, *int)
                } else if *hi <= 0.0 {
                    range(-hi, -lo, *int)
                } else {
                    range(0.0, hi.max(-lo), *int)
                }
            }
            _ => return None,
        },
        "floor" | "ceil" => {
            let f: fn(f64) -> f64 = if name == "floor" {
                f64::floor
            } else {
                f64::ceil
            };
            match one? {
                Value::Range { lo, hi, .. } => range(f(*lo), f(*hi), false),
                v => Value::Float(f(v.as_f64()?)),
            }
        }
        "sqrt" => match one? {
            Value::Range { lo, hi, .. } if *lo >= 0.0 => range(lo.sqrt(), hi.sqrt(), false),
            v => {
                let x = v.as_f64()?;
                if x < 0.0 {
                    return Some(value::script_error("sqrt of a negative number"));
                }
                Value::Float(x.sqrt())
            }
        },
        "min" | "max" => {
            if args.len() < 2
                || !args
                    .iter()
                    .all(|a| matches!(a, Value::Int(_) | Value::Float(_) | Value::Range { .. }))
            {
                return None;
            }
            let pick = if name == "min" { BinOp::Lt } else { BinOp::Gt };
            let mut best = args[0].clone();
            for a in &args[1..] {
                best = match binary(pick, a, &best) {
                    Value::Int(1) => a.clone(),
                    Value::Int(_) => best,
                    _ => return Some(Value::unknown(format!("{name} of overlapping ranges"))),
                };
            }
            best
        }
        _ => return None,
    })
}

/// `randomint(n)`, `randomintrange(a, b)`, `randomfloat(n)`, `randomfloatrange(a, b)` with
/// known bounds, as the range of their results.
fn random_range(name: &str, args: &[Ev]) -> Option<Value> {
    let n: Vec<f64> = args
        .iter()
        .map(|a| match a {
            Ev::V(v) => v.as_f64(),
            Ev::Varies(_) => None,
        })
        .collect::<Option<_>>()?;
    Some(match (name, n.as_slice()) {
        ("randomint", [n]) if *n >= 1.0 => range(0.0, n - 1.0, true),
        ("randomintrange", [a, b]) if b > a => range(*a, b - 1.0, true),
        ("randomfloat", [n]) => range(0.0, *n, false),
        ("randomfloatrange", [a, b]) => range(*a, *b, false),
        _ => return None,
    })
}

/// C `atoi`: leading whitespace, optional sign, digits; 0 when none.
fn atoi(s: &str) -> i64 {
    let s = s.trim_start();
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: i64 = digits.parse().unwrap_or(0);
    if neg {
        -n
    } else {
        n
    }
}

/// A wait duration rounded up to whole frames, as the engine does (`wait 0.07` = 0.1 s).
fn round_to_frames(v: &Value, frame_s: f64) -> Value {
    let up = |s: f64| (s / frame_s - 1e-6).ceil().max(1.0) * frame_s;
    match v {
        Value::Int(_) | Value::Float(_) => {
            let s = v.as_f64().unwrap_or(0.0);
            if s <= 0.0 {
                return v.clone();
            }
            let r = up(s);
            if (r - s).abs() < 1e-6 {
                v.clone()
            } else {
                Value::Float(r)
            }
        }
        Value::Range { lo, hi, .. } if *lo > 0.0 => range(up(*lo), up(*hi), false),
        other => other.clone(),
    }
}

/// A number for timing text: 6 decimals at most.
fn num(x: f64) -> String {
    display(&Value::Float((x * 1e6).round() / 1e6))
}

fn secs_text(lo: f64, hi: f64) -> String {
    if lo == hi {
        format!("{} s", num(lo))
    } else {
        format!("{} .. {} s", num(lo), num(hi))
    }
}
