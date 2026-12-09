//! Lowering: a script function's typed AST (gsc_syntax) to [`ir::Function`].
//!
//! Owner: task B. Covers every `Stmt`/`Expr` kind (DESIGN.md, "IR and lowering"); what cannot be
//! lowered becomes [`ir::Instr::Unsupported`] rather than an error, so the rest of the function
//! still runs. [`LowerError`] is for functions that cannot be lowered at all (no body, not a
//! function definition, a parse error inside).
//!
//! Macro uses are lowered from their expansion when the workspace defines the macro. Profiler
//! markers, `breakpoint`, labels and dev blocks lower to nothing; `goto` to `Unsupported`.

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::rc::Rc;

use gsc_sema::facts::LineStarts;
use gsc_sema::{DefId, DefKind, EventArgs, Role, Scheme, Workspace};
use gsc_syntax::ast::{self, AstNode, Expr, FunctionDef, Stmt};
use gsc_syntax::{
    Dialect, LineIndex, MacroExpansion, SyntaxKind, SyntaxNode, SyntaxToken, TextSize, WalkEvent,
};

use crate::ir::{self, CallMode, Callee, Global, Instr};
use crate::value::{BinOp, UnOp, Value};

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
    let d = ws.def(def);
    let err = |line: u32, message: String| LowerError {
        def,
        name: d.name.clone(),
        line,
        message,
    };
    let Some(node) = function_syntax(ws, def) else {
        return Err(err(0, "not a function definition".to_owned()));
    };
    let data = ws.file(def.file);
    let starts = LineStarts::new(data.text());
    if let Some(e) = data
        .errors
        .iter()
        .find(|e| e.is_syntax() && d.range.contains_range(e.range))
    {
        let line = starts.line(e.range.start());
        return Err(err(line, format!("syntax error: {}", e.message)));
    }
    if let Some(n) = node
        .syntax()
        .descendants()
        .find(|n| n.kind() == SyntaxKind::ERROR)
    {
        let line = starts.line(n.text_range().start());
        return Err(err(line, "syntax error".to_owned()));
    }
    let Some(body) = node.body() else {
        return Err(err(starts.line(d.focus), "no body".to_owned()));
    };
    let profile = ws.profile_of(def.file);
    let line = starts.line(d.focus);
    let mut l = Lowerer {
        ws,
        def,
        dialect: profile.dialect(data.decompiled),
        scheme: profile.scheme,
        waittill_args: profile.config.waittill_args,
        endon_args: profile.config.endon_args,
        waitframe_builtin: ws.callables_named("waitframe").is_empty(),
        starts,
        code: Vec::new(),
        lines: Vec::new(),
        line,
        line_override: None,
        slots: Vec::new(),
        by_name: HashMap::new(),
        labels: Vec::new(),
        jumps: Vec::new(),
        ctl: Vec::new(),
        temps: 0,
        broken: None,
        expansions: None,
        in_macro: 0,
        const_depth: 0,
    };
    let (params, vararg) = l.params(&node);
    l.prescan(body.syntax());
    l.block(&body);
    if let Some(t) = body.r_curly_token() {
        l.line = l.starts.line(t.text_range().start());
    }
    l.emit(Instr::Return);
    if let Some((line, message)) = l.broken.take() {
        return Err(err(line, message));
    }
    let (locals, code, lines) = l.finish();
    Ok(ir::Function {
        def,
        file: def.file,
        name: d.short_name().into(),
        ns: d.ns.as_str().into(),
        params,
        vararg,
        locals,
        code,
        lines,
        line,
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

/// A local slot while lowering; temporaries are moved after the named locals at the end.
struct Slot {
    name: Rc<str>,
    temp: bool,
}

/// The targets of `break` and `continue` inside a loop or switch.
struct Ctl {
    brk: u32,
    cont: Option<u32>,
}

/// An operand of a place: evaluated again (side-effect free) or saved in a temporary.
#[derive(Clone)]
enum Obj {
    Expr(Expr),
    Temp(u16),
}

/// An assignable place, its operands already evaluated where needed.
#[derive(Clone)]
enum Place {
    Local(u16),
    Field(Obj, Rc<str>),
    Index(Box<Place>, Obj),
    /// Not assignable (a call result, `self`): a store into it is dropped.
    Value(Obj),
}

struct Lowerer<'a> {
    ws: &'a Workspace,
    def: DefId,
    dialect: &'a Dialect,
    scheme: Option<Scheme>,
    waittill_args: EventArgs,
    endon_args: EventArgs,
    /// `waitframe( n )` is the engine's frame wait (no script function of that name).
    waitframe_builtin: bool,
    starts: LineStarts,
    code: Vec<Instr>,
    lines: Vec<u32>,
    line: u32,
    /// Inside a macro expansion: every instruction gets the line of the use.
    line_override: Option<u32>,
    slots: Vec<Slot>,
    /// Lower-case name -> slot of named locals.
    by_name: HashMap<String, u16>,
    /// Label -> instruction index; jumps hold label ids until [`Lowerer::finish`].
    labels: Vec<Option<u32>>,
    jumps: Vec<usize>,
    ctl: Vec<Ctl>,
    temps: u32,
    broken: Option<(u32, String)>,
    /// Macro uses of the file by start offset, computed on first need.
    expansions: Option<HashMap<TextSize, MacroExpansion>>,
    in_macro: u32,
    const_depth: u32,
}

fn global_named(lower: &str) -> Option<Global> {
    Some(match lower {
        "self" => Global::SelfObj,
        "level" => Global::Level,
        "game" => Global::Game,
        "anim" => Global::Anim,
        "world" => Global::World,
        _ => return None,
    })
}

fn significant_tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| !t.kind().is_trivia())
}

fn strip_parens(e: &Expr) -> Expr {
    match e {
        Expr::ParenExpr(p) => p.expr().map_or_else(|| e.clone(), |i| strip_parens(&i)),
        _ => e.clone(),
    }
}

/// `"a\"b"` -> `a"b`: the text between the quotes, escapes resolved.
fn unquote(s: &str) -> String {
    let s = s.strip_prefix('"').unwrap_or(s);
    let s = s.strip_suffix('"').unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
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

fn parse_int(t: &str) -> Option<i64> {
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return u64::from_str_radix(h, 16).ok().map(|v| v as i64);
    }
    t.parse::<i64>()
        .ok()
        .or_else(|| t.parse::<u64>().ok().map(|v| v as i64))
}

fn parse_float(t: &str) -> Option<f64> {
    t.trim_end_matches(['f', 'F']).parse::<f64>().ok()
}

fn bin_op(op: &str) -> Option<BinOp> {
    Some(match op {
        "+" => BinOp::Add,
        "-" => BinOp::Sub,
        "*" => BinOp::Mul,
        "/" => BinOp::Div,
        "%" => BinOp::Mod,
        "&" => BinOp::BitAnd,
        "|" => BinOp::BitOr,
        "^" => BinOp::BitXor,
        "<<" => BinOp::Shl,
        ">>" => BinOp::Shr,
        "==" => BinOp::Eq,
        "!=" => BinOp::Ne,
        "===" => BinOp::StrictEq,
        "!==" => BinOp::StrictNe,
        "<" => BinOp::Lt,
        "<=" => BinOp::Le,
        ">" => BinOp::Gt,
        ">=" => BinOp::Ge,
        _ => return None,
    })
}

fn call_mode(m: Option<SyntaxToken>) -> Option<CallMode> {
    Some(match m.map(|t| t.kind()) {
        None | Some(SyntaxKind::CALL_KW) | Some(SyntaxKind::BUILTIN_KW) => CallMode::Normal,
        Some(SyntaxKind::THREAD_KW) => CallMode::Thread,
        Some(SyntaxKind::CHILDTHREAD_KW) => CallMode::ChildThread,
        Some(_) => return None,
    })
}

/// A literal that is certainly an event name (`"x"`, `#"x"`), for [`EventArgs::Guess`].
fn is_event_literal(e: &Expr) -> bool {
    let Expr::Literal(l) = strip_parens(e) else {
        return false;
    };
    l.token().is_some_and(|t| {
        matches!(
            t.kind(),
            SyntaxKind::STRING | SyntaxKind::HASH_STRING | SyntaxKind::ISTRING
        )
    })
}

/// The truth of a literal condition (`1`, `true`, `0`, `undefined`), for folding.
fn literal_truth(e: &Expr) -> Option<bool> {
    let Expr::Literal(l) = strip_parens(e) else {
        return None;
    };
    let t = l.token()?;
    match t.kind() {
        SyntaxKind::INT_NUMBER => parse_int(t.text()).map(|v| v != 0),
        SyntaxKind::TRUE_KW => Some(true),
        SyntaxKind::FALSE_KW | SyntaxKind::UNDEFINED_KW => Some(false),
        _ => None,
    }
}

/// The macro name a use starts with: `NAME` or `NAME( ... )`.
fn macro_name(e: &Expr) -> Option<String> {
    match e {
        Expr::NameRef(n) => Some(n.text()),
        Expr::CallExpr(c) if c.receiver().is_none() && c.modifier().is_none() => match c.callee() {
            Some(Expr::NameRef(n)) => Some(n.text()),
            _ => None,
        },
        _ => None,
    }
}

/// `WAIT_SERVER_FRAME`, `MAX_2`: upper case, digits and underscores, with a letter.
fn is_macro_like(name: &str) -> bool {
    name.bytes().any(|b| b.is_ascii_uppercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// The qualifier of `ns::f` / `path\file::f` as written; `Some("")` for `::f` (the linker's
/// spelling of "this file", see `Linker::resolve_call`).
fn qualifier(q: &ast::QualifiedRef) -> Option<String> {
    Some(
        q.qualifier()
            .map(|q| q.syntax().text().to_string().trim().to_owned())
            .unwrap_or_default(),
    )
}

/// The name a string-like literal spells: `"name"`, `#"name"`, `#name` (lower-case).
fn literal_name(l: &ast::Literal) -> Option<Rc<str>> {
    let t = l.token()?;
    let text = t.text();
    let name = match t.kind() {
        SyntaxKind::STRING => unquote(text),
        SyntaxKind::HASH_STRING => unquote(&text[1..]),
        SyntaxKind::HASH_IDENT => text.trim_start_matches('#').to_owned(),
        _ => return None,
    };
    Some(name.to_ascii_lowercase().into())
}

fn field_name(f: &ast::FieldExpr) -> Option<Rc<str>> {
    if let Some(n) = f.field() {
        return Some(n.text().to_ascii_lowercase().into());
    }
    // acts' `obj.( "name" )` / `obj.( #"name" )`.
    match f.field_expr()?.expr()? {
        Expr::Literal(l) => literal_name(&l),
        _ => None,
    }
}

fn bin_text(b: &ast::BinExpr) -> Option<String> {
    b.op().map(|t| t.text().to_owned())
}

fn prefix_text(p: &ast::PrefixExpr) -> Option<String> {
    significant_tokens(p.syntax())
        .next()
        .map(|t| t.text().to_owned())
}

fn is_increment(p: &ast::PostfixExpr) -> bool {
    significant_tokens(p.syntax()).any(|t| t.text() == "++")
}

/// The node's text on one line, cut at 40 characters, for messages.
fn short_text(n: &SyntaxNode) -> String {
    let t = n
        .text()
        .to_string()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if t.chars().count() > 40 {
        let cut: String = t.chars().take(39).collect();
        format!("{cut}\u{2026}")
    } else {
        t
    }
}

impl Lowerer<'_> {
    // ----- emission -----------------------------------------------------------------------

    fn emit(&mut self, i: Instr) {
        if matches!(
            i,
            Instr::Jump(_) | Instr::JumpIfFalse(_) | Instr::JumpIfTrue(_) | Instr::JumpIfDefined(_)
        ) {
            self.jumps.push(self.code.len());
        }
        self.code.push(i);
        self.lines.push(self.line_override.unwrap_or(self.line));
    }

    fn label(&mut self) -> u32 {
        self.labels.push(None);
        (self.labels.len() - 1) as u32
    }

    fn bind(&mut self, l: u32) {
        self.labels[l as usize] = Some(self.code.len() as u32);
    }

    fn unsupported(&mut self, why: impl Into<String>) {
        self.emit(Instr::Unsupported(why.into().into()));
    }

    /// An expression that cannot be lowered: stops the thread, and keeps the stack shape.
    fn unsupported_value(&mut self, why: impl Into<String>) {
        self.unsupported(why);
        self.emit(Instr::Const(Value::Undefined));
    }

    /// The tree lacks a part the parser should have reported: the function fails to lower.
    fn broken(&mut self, what: &str) {
        if self.broken.is_none() {
            self.broken = Some((self.line, format!("incomplete syntax: {what}")));
        }
    }

    fn broken_value(&mut self, what: &str) {
        self.broken(what);
        self.emit(Instr::Const(Value::Undefined));
    }

    fn drop_if(&mut self, drop: bool) {
        if drop {
            self.emit(Instr::Pop);
        }
    }

    fn push_if(&mut self, push: bool) {
        if push {
            self.emit(Instr::Const(Value::Undefined));
        }
    }

    /// Point the following instructions at `node`'s line; returns the previous line.
    fn at(&mut self, node: &SyntaxNode) -> u32 {
        let old = self.line;
        if self.line_override.is_none() {
            if let Some(t) = ast::first_significant_token(node) {
                self.line = self.starts.line(t.text_range().start());
            }
        }
        old
    }

    fn expr_or(&mut self, e: Option<Expr>, what: &str) {
        match e {
            Some(e) => self.expr(&e),
            None => self.broken_value(what),
        }
    }

    // ----- locals --------------------------------------------------------------------------

    fn new_slot(&mut self, name: Rc<str>, temp: bool) -> u16 {
        self.slots.push(Slot { name, temp });
        (self.slots.len() - 1) as u16
    }

    /// The slot of local `name`, created on first use.
    fn local(&mut self, name: &str) -> u16 {
        let key = name.to_ascii_lowercase();
        if let Some(&s) = self.by_name.get(&key) {
            return s;
        }
        let s = self.new_slot(name.into(), false);
        self.by_name.insert(key, s);
        s
    }

    fn temp(&mut self, prefix: &str) -> u16 {
        let n = self.temps;
        self.temps += 1;
        self.new_slot(format!("${prefix}{n}").into(), true)
    }

    /// Named locals in slot order, then temporaries; rewrites the slots and resolves labels.
    fn finish(mut self) -> (Vec<Rc<str>>, Vec<Instr>, Vec<u32>) {
        let mut order: Vec<usize> = (0..self.slots.len())
            .filter(|&i| !self.slots[i].temp)
            .collect();
        order.extend((0..self.slots.len()).filter(|&i| self.slots[i].temp));
        let mut map = vec![0u16; self.slots.len()];
        for (new, &old) in order.iter().enumerate() {
            map[old] = new as u16;
        }
        let locals = order.iter().map(|&i| self.slots[i].name.clone()).collect();
        for i in &mut self.code {
            if let Instr::LoadLocal(s) | Instr::StoreLocal(s) = i {
                *s = map[*s as usize];
            }
        }
        let end = self.code.len() as u32;
        for &pc in &self.jumps {
            if let Instr::Jump(t)
            | Instr::JumpIfFalse(t)
            | Instr::JumpIfTrue(t)
            | Instr::JumpIfDefined(t) = &mut self.code[pc]
            {
                *t = self.labels[*t as usize].unwrap_or(end);
            }
        }
        (locals, self.code, self.lines)
    }

    /// Parameters (slots 0..), `vararg`, and the prologue computing defaults.
    fn params(&mut self, f: &FunctionDef) -> (Vec<ir::Param>, bool) {
        let mut params = Vec::new();
        let mut defaults = Vec::new();
        let mut vararg = false;
        for p in f.param_list().into_iter().flat_map(|l| l.any_params()) {
            match p {
                ast::AnyParam::Param(p) => {
                    let Some(name) = p.name() else {
                        self.broken("parameter without a name");
                        continue;
                    };
                    let name = name.text();
                    let slot = self.new_slot(name.as_str().into(), false);
                    self.by_name.insert(name.to_ascii_lowercase(), slot);
                    let default = p.default_value();
                    params.push(ir::Param {
                        name: name.into(),
                        by_ref: p.amp_token().is_some(),
                        has_default: default.is_some(),
                    });
                    if let Some(d) = default {
                        defaults.push((slot, d));
                    }
                }
                ast::AnyParam::VarargParam(_) => vararg = true,
            }
        }
        if vararg {
            let slot = self.new_slot("vararg".into(), false);
            self.by_name.insert("vararg".to_owned(), slot);
        }
        for (slot, d) in defaults {
            let old = self.at(d.syntax());
            let skip = self.label();
            self.emit(Instr::LoadLocal(slot));
            self.emit(Instr::JumpIfDefined(skip));
            self.expr_or(d.expr(), "parameter default");
            self.emit(Instr::StoreLocal(slot));
            self.bind(skip);
            self.line = old;
        }
        (params, vararg)
    }

    /// Declare, in source order, every name the body writes (assignments, `++`, foreach and
    /// waittill bindings, `const`), so that locals are listed in first-write order.
    fn prescan(&mut self, body: &SyntaxNode) {
        let name_of = |e: &Expr| match strip_parens(e) {
            Expr::NameRef(n) => Some(n.text()),
            _ => None,
        };
        let mut walk = body.preorder();
        while let Some(ev) = walk.next() {
            let WalkEvent::Enter(n) = ev else {
                continue;
            };
            let mut names: Vec<String> = Vec::new();
            match n.kind() {
                SyntaxKind::DEV_BLOCK_STMT => walk.skip_subtree(),
                SyntaxKind::ASSIGN_EXPR => {
                    if let Some(lhs) = ast::AssignExpr::cast(n.clone()).and_then(|a| a.lhs()) {
                        match strip_parens(&lhs) {
                            Expr::ArrayExpr(a) => {
                                names.extend(a.exprs().filter_map(|e| name_of(&e)))
                            }
                            other => names.extend(name_of(&other)),
                        }
                    }
                }
                SyntaxKind::PREFIX_EXPR | SyntaxKind::POSTFIX_EXPR => {
                    if significant_tokens(&n).any(|t| matches!(t.text(), "++" | "--")) {
                        names.extend(n.children().find_map(Expr::cast).and_then(|e| name_of(&e)));
                    }
                }
                SyntaxKind::FOREACH_BINDINGS => {
                    for c in n.children() {
                        if let Some(nm) = ast::Name::cast(c.clone()) {
                            names.push(nm.text());
                        } else if let Some(e) = Expr::cast(c) {
                            names.extend(name_of(&e));
                        }
                    }
                }
                SyntaxKind::CONST_STMT => {
                    let c = ast::ConstStmt::cast(n.clone()).and_then(|c| c.name());
                    names.extend(c.map(|n| n.text()));
                }
                SyntaxKind::CALL_EXPR => {
                    let c = ast::CallExpr::cast(n.clone()).expect("CALL_EXPR");
                    if let (Some(Expr::NameRef(callee)), Some(args)) = (c.callee(), c.arg_list()) {
                        let kind = callee.text().to_ascii_lowercase();
                        if matches!(kind.as_str(), "waittill" | "waittillmatch") {
                            let (_, binds) = self.split_waittill(&kind, args.exprs().collect());
                            names.extend(binds.iter().filter_map(name_of));
                        }
                    }
                }
                _ => {}
            }
            for name in names {
                if global_named(&name.to_ascii_lowercase()).is_none() {
                    self.local(&name);
                }
            }
        }
    }

    // ----- statements ----------------------------------------------------------------------

    fn block(&mut self, b: &ast::Block) {
        for s in b.stmts() {
            self.stmt(&s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        let old = self.at(s.syntax());
        match s {
            Stmt::Block(b) => self.block(b),
            Stmt::ExprStmt(e) => match e.expr() {
                Some(e) => self.effect(&e),
                None => self.broken("expression statement"),
            },
            Stmt::MacroStmt(m) => match m.expr() {
                Some(e) => {
                    if !self.try_macro(&e, false) {
                        let name = macro_name(&e).unwrap_or_else(|| short_text(e.syntax()));
                        self.unsupported(format!("macro {name} not expanded"));
                    }
                }
                None => self.broken("macro statement"),
            },
            Stmt::IfStmt(i) => self.if_stmt(i),
            Stmt::WhileStmt(w) => {
                let (top, end) = (self.label(), self.label());
                self.bind(top);
                match w.condition() {
                    Some(c) => self.branch(&c, false, end),
                    None => self.broken("while condition"),
                }
                self.loop_body(w.body(), end, top);
                self.emit(Instr::Jump(top));
                self.bind(end);
            }
            Stmt::DoWhileStmt(d) => {
                let (top, cont, end) = (self.label(), self.label(), self.label());
                self.bind(top);
                self.loop_body(d.body(), end, cont);
                self.bind(cont);
                match d.condition() {
                    Some(c) => self.branch(&c, true, top),
                    None => self.broken("do-while condition"),
                }
                self.bind(end);
            }
            Stmt::ForStmt(f) => self.for_stmt(f),
            Stmt::ForeachStmt(f) => self.foreach_stmt(f),
            Stmt::SwitchStmt(sw) => self.switch_stmt(sw),
            Stmt::BreakStmt(_) => match self.ctl.last().map(|c| c.brk) {
                Some(t) => self.emit(Instr::Jump(t)),
                None => self.unsupported("break outside a loop or switch"),
            },
            Stmt::ContinueStmt(_) => match self.ctl.iter().rev().find_map(|c| c.cont) {
                Some(t) => self.emit(Instr::Jump(t)),
                None => self.unsupported("continue outside a loop"),
            },
            Stmt::ReturnStmt(r) => match r.expr() {
                Some(e) => {
                    self.expr(&e);
                    self.emit(Instr::ReturnValue);
                }
                None => self.emit(Instr::Return),
            },
            Stmt::WaitStmt(w) => {
                self.expr_or(w.expr(), "wait duration");
                self.emit(Instr::Wait);
            }
            Stmt::WaitRealTimeStmt(w) => {
                self.expr_or(w.expr(), "waitrealtime duration");
                self.emit(Instr::WaitRealTime);
            }
            Stmt::WaitFrameStmt(_) => {
                self.emit(Instr::Const(Value::Int(1)));
                self.emit(Instr::WaitFrame);
            }
            Stmt::WaittillFrameEndStmt(_) => self.emit(Instr::WaittillFrameEnd),
            Stmt::ConstStmt(c) => match c.name() {
                Some(name) => {
                    self.expr_or(c.expr(), "const value");
                    let slot = self.local(&name.text());
                    self.emit(Instr::StoreLocal(slot));
                }
                None => self.broken("const name"),
            },
            Stmt::GotoStmt(_) => self.unsupported("goto"),
            // No effect on script values: profiler markers, debugger breaks, labels (only a
            // `goto` jumps to one, and it stops the thread), dev-only code, directives.
            Stmt::ProfilerStmt(_)
            | Stmt::BreakpointStmt(_)
            | Stmt::LabelStmt(_)
            | Stmt::DevBlockStmt(_)
            | Stmt::PreprocDefine(_)
            | Stmt::PreprocUndef(_)
            | Stmt::EmptyStmt(_) => {}
        }
        self.line = old;
    }

    fn loop_body(&mut self, body: Option<Stmt>, brk: u32, cont: u32) {
        self.ctl.push(Ctl {
            brk,
            cont: Some(cont),
        });
        match body {
            Some(b) => self.stmt(&b),
            None => self.broken("loop body"),
        }
        self.ctl.pop();
    }

    fn if_stmt(&mut self, i: &ast::IfStmt) {
        let else_l = self.label();
        match i.condition() {
            Some(c) => self.branch(&c, false, else_l),
            None => self.broken("if condition"),
        }
        match i.then_branch() {
            Some(t) => self.stmt(&t),
            None => self.broken("if body"),
        }
        match i.else_branch() {
            Some(e) => {
                let end = self.label();
                self.emit(Instr::Jump(end));
                self.bind(else_l);
                match e.stmt() {
                    Some(s) => self.stmt(&s),
                    None => self.broken("else body"),
                }
                self.bind(end);
            }
            None => self.bind(else_l),
        }
    }

    fn for_stmt(&mut self, f: &ast::ForStmt) {
        if let Some(e) = f.for_init().and_then(|i| i.expr()) {
            self.effect(&e);
        }
        let (top, cont, end) = (self.label(), self.label(), self.label());
        self.bind(top);
        if let Some(c) = f.for_condition().and_then(|c| c.expr()) {
            self.branch(&c, false, end);
        }
        self.loop_body(f.body(), end, cont);
        self.bind(cont);
        if let Some(e) = f.for_step().and_then(|s| s.expr()) {
            self.effect(&e);
        }
        self.emit(Instr::Jump(top));
        self.bind(end);
    }

    /// `foreach ( [k,] v in a )`: `$arr = a; $keys = keys of a; $i = 0; while ( $i <
    /// $keys.size ) { k = $keys[$i]; v = $arr[k]; body; $i++; }`
    fn foreach_stmt(&mut self, f: &ast::ForeachStmt) {
        let n = self.temps;
        self.temps += 1;
        let arr = self.new_slot(format!("$arr{n}").into(), true);
        let keys = self.new_slot(format!("$keys{n}").into(), true);
        let idx = self.new_slot(format!("$i{n}").into(), true);
        self.expr_or(f.iterable(), "foreach array");
        self.emit(Instr::Dup);
        self.emit(Instr::StoreLocal(arr));
        self.emit(Instr::IterKeys);
        self.emit(Instr::StoreLocal(keys));
        self.emit(Instr::Const(Value::Int(0)));
        self.emit(Instr::StoreLocal(idx));
        let (top, cont, end) = (self.label(), self.label(), self.label());
        self.bind(top);
        self.emit(Instr::LoadLocal(idx));
        self.emit(Instr::LoadLocal(keys));
        self.emit(Instr::Size);
        self.emit(Instr::Bin(BinOp::Lt));
        self.emit(Instr::JumpIfFalse(end));
        // One binding is the value; two are the key and the value.
        let mut targets: Vec<Result<String, Expr>> = Vec::new();
        if let Some(b) = f.foreach_bindings() {
            for c in b.syntax().children() {
                if let Some(nm) = ast::Name::cast(c.clone()) {
                    targets.push(Ok(nm.text()));
                } else if let Some(e) = Expr::cast(c) {
                    targets.push(Err(e));
                }
            }
        }
        if targets.is_empty() || targets.len() > 2 {
            self.broken("foreach bindings");
            targets.clear();
        }
        let value_target = targets.pop();
        let key_target = targets.pop();
        let load_key = |s: &mut Self| {
            s.emit(Instr::LoadLocal(keys));
            s.emit(Instr::LoadLocal(idx));
            s.emit(Instr::LoadIndex);
        };
        if let Some(k) = key_target {
            load_key(self);
            self.store_binding(&k);
        }
        if let Some(v) = value_target {
            self.emit(Instr::LoadLocal(arr));
            load_key(self);
            self.emit(Instr::LoadIndex);
            self.store_binding(&v);
        }
        self.loop_body(f.body(), end, cont);
        self.bind(cont);
        self.emit(Instr::LoadLocal(idx));
        self.emit(Instr::Const(Value::Int(1)));
        self.emit(Instr::Bin(BinOp::Add));
        self.emit(Instr::StoreLocal(idx));
        self.emit(Instr::Jump(top));
        self.bind(end);
    }

    /// Store the value on top of the stack into a binding (a name, or an expression place).
    fn store_binding(&mut self, target: &Result<String, Expr>) {
        match target {
            Ok(name) => {
                let s = self.local(name);
                self.emit(Instr::StoreLocal(s));
            }
            Err(e) => self.store_top(e),
        }
    }

    /// Store the value on top of the stack into the place `e`.
    fn store_top(&mut self, e: &Expr) {
        if let Expr::NameRef(n) = strip_parens(e) {
            let name = n.text();
            if global_named(&name.to_ascii_lowercase()).is_none() {
                let s = self.local(&name);
                self.emit(Instr::StoreLocal(s));
                return;
            }
        }
        let t = self.temp("t");
        self.emit(Instr::StoreLocal(t));
        let place = self.place(e);
        if let Place::Value(_) = place {
            self.unsupported(format!("cannot assign to {}", short_text(e.syntax())));
            return;
        }
        self.store(&place, &mut |s| s.emit(Instr::LoadLocal(t)));
    }

    /// `switch`: the value in a temporary, compared with each `case` in order (`==`), then
    /// the bodies in order so that a case without `break` falls through.
    fn switch_stmt(&mut self, sw: &ast::SwitchStmt) {
        let subject = self.temp("sw");
        self.expr_or(sw.expr(), "switch value");
        self.emit(Instr::StoreLocal(subject));
        let clauses: Vec<ast::SwitchClause> = sw.switch_clauses().collect();
        let end = self.label();
        let mut targets = Vec::with_capacity(clauses.len());
        let mut default = None;
        for c in &clauses {
            let l = self.label();
            targets.push(l);
            if c.default_kw_token().is_some() {
                default = Some(l);
                continue;
            }
            let old = self.at(c.syntax());
            self.emit(Instr::LoadLocal(subject));
            self.expr_or(c.value(), "case value");
            self.emit(Instr::Bin(BinOp::Eq));
            self.emit(Instr::JumpIfTrue(l));
            self.line = old;
        }
        self.emit(Instr::Jump(default.unwrap_or(end)));
        self.ctl.push(Ctl {
            brk: end,
            cont: None,
        });
        for (c, l) in clauses.iter().zip(targets) {
            self.bind(l);
            for s in c.stmts() {
                self.stmt(&s);
            }
        }
        self.ctl.pop();
        self.bind(end);
    }

    // ----- conditions ----------------------------------------------------------------------

    /// Jump to `target` when the truth of `e` is `when`, else fall through. `&&`, `||` and
    /// `!` become jumps; literal conditions are folded.
    fn branch(&mut self, e: &Expr, when: bool, target: u32) {
        let old = self.at(e.syntax());
        if let Some(t) = literal_truth(e) {
            if t == when {
                self.emit(Instr::Jump(target));
            }
            self.line = old;
            return;
        }
        match strip_parens(e) {
            Expr::BinExpr(b) if matches!(bin_text(&b).as_deref(), Some("&&" | "||")) => {
                let and = bin_text(&b).as_deref() == Some("&&");
                match (b.lhs(), b.rhs()) {
                    // `a && b` is false as soon as one is false, `a || b` true as soon as one
                    // is true.
                    (Some(lhs), Some(rhs)) if and != when => {
                        self.branch(&lhs, when, target);
                        self.branch(&rhs, when, target);
                    }
                    (Some(lhs), Some(rhs)) => {
                        let skip = self.label();
                        self.branch(&lhs, !when, skip);
                        self.branch(&rhs, when, target);
                        self.bind(skip);
                    }
                    _ => self.broken("operand"),
                }
            }
            Expr::PrefixExpr(p) if prefix_text(&p).as_deref() == Some("!") => match p.expr() {
                Some(inner) => self.branch(&inner, !when, target),
                None => self.broken("operand of !"),
            },
            _ => {
                self.expr(e);
                self.emit(if when {
                    Instr::JumpIfTrue(target)
                } else {
                    Instr::JumpIfFalse(target)
                });
            }
        }
        self.line = old;
    }

    // ----- expressions ---------------------------------------------------------------------

    /// Evaluate `e` for its effects only (net stack effect 0).
    fn effect(&mut self, e: &Expr) {
        let old = self.at(e.syntax());
        if self.try_macro(e, false) {
            self.line = old;
            return;
        }
        match e {
            Expr::CallExpr(c) => self.call(c, false),
            Expr::PointerCallExpr(c) => self.pointer_call(c, false),
            Expr::AssignExpr(a) => self.assign(a, false),
            Expr::PrefixExpr(p) if matches!(prefix_text(p).as_deref(), Some("++" | "--")) => self
                .incdec(
                    p.expr(),
                    prefix_text(p).as_deref() == Some("++"),
                    false,
                    false,
                ),
            Expr::PostfixExpr(p) => self.incdec(p.expr(), is_increment(p), false, true),
            Expr::ParenExpr(p) => match p.expr() {
                Some(i) => self.effect(&i),
                None => self.broken("parenthesized expression"),
            },
            _ => {
                self.expr(e);
                self.emit(Instr::Pop);
            }
        }
        self.line = old;
    }

    /// Evaluate `e` and push its value (net stack effect +1).
    fn expr(&mut self, e: &Expr) {
        let old = self.at(e.syntax());
        if self.try_macro(e, true) {
            self.line = old;
            return;
        }
        match e {
            Expr::Literal(l) => {
                let v = self.literal(l);
                self.emit(Instr::Const(v));
            }
            Expr::NameRef(n) => self.name_ref(n),
            Expr::QualifiedRef(q) => self.func_ref(q),
            Expr::FunctionRef(f) => {
                if let Some(q) = f.qualified_ref() {
                    self.func_ref(&q);
                } else if let Some(n) = f.name_ref() {
                    self.emit(Instr::FuncRef {
                        ns: None,
                        name: n.text().into(),
                    });
                } else {
                    self.broken_value("function reference");
                }
            }
            Expr::CallExpr(c) => self.call(c, true),
            Expr::PointerCallExpr(c) => self.pointer_call(c, true),
            Expr::MethodCallExpr(_) => self.unsupported_value("class method call"),
            Expr::FieldExpr(f) => self.field(f),
            Expr::IndexExpr(i) => {
                self.expr_or(i.base(), "indexed value");
                self.expr_or(i.index(), "index");
                self.emit(Instr::LoadIndex);
            }
            Expr::PrefixExpr(p) => self.prefix(p),
            Expr::PostfixExpr(p) => self.incdec(p.expr(), is_increment(p), true, true),
            Expr::BinExpr(b) => self.bin(b),
            Expr::AssignExpr(a) => self.assign(a, true),
            Expr::TernaryExpr(t) => {
                let (else_l, end) = (self.label(), self.label());
                match t.condition() {
                    Some(c) => self.branch(&c, false, else_l),
                    None => self.broken("ternary condition"),
                }
                self.expr_or(t.then_value(), "ternary value");
                self.emit(Instr::Jump(end));
                self.bind(else_l);
                self.expr_or(t.else_value(), "ternary value");
                self.bind(end);
            }
            Expr::IsExpr(i) => {
                self.expr_or(i.expr(), "is operand");
                let ty = significant_tokens(i.syntax())
                    .last()
                    .map(|t| t.text().to_ascii_lowercase())
                    .unwrap_or_default();
                self.emit(Instr::IsType(ty.into()));
                if i.not_kw_token().is_some() {
                    self.emit(Instr::Un(UnOp::Not));
                }
            }
            Expr::ParenExpr(p) => self.expr_or(p.expr(), "parenthesized expression"),
            Expr::VectorExpr(v) => {
                self.expr_or(v.x(), "vector component");
                self.expr_or(v.y(), "vector component");
                self.expr_or(v.z(), "vector component");
                self.emit(Instr::MakeVector);
            }
            Expr::ArrayExpr(a) => self.array(a),
            Expr::StructExpr(s) => self.struct_lit(s),
            Expr::NewExpr(_) => self.unsupported_value("class instance (new)"),
            Expr::AnimRef(a) => {
                let why = format!("animation {}", short_text(a.syntax()));
                self.emit(Instr::Const(Value::unknown(why)));
            }
            Expr::AnimtreeExpr(_) => self.emit(Instr::Const(Value::unknown("#animtree"))),
            Expr::DollarName(d) => {
                let why = format!("entity {}", short_text(d.syntax()));
                self.emit(Instr::Const(Value::unknown(why)));
            }
            Expr::ThisThreadExpr(_) => self.emit(Instr::Const(Value::unknown("thisthread"))),
            Expr::CastExpr(c) => {
                let ty = c.ty().map(|t| t.text().to_ascii_lowercase());
                self.expr_or(c.expr(), "cast operand");
                self.emit(Instr::Call {
                    target: Callee::Named {
                        ns: None,
                        name: ty.unwrap_or_else(|| "int".to_owned()).into(),
                    },
                    argc: 1,
                    mode: CallMode::Normal,
                    has_self: false,
                });
            }
        }
        self.line = old;
    }

    fn prefix(&mut self, p: &ast::PrefixExpr) {
        let un = match prefix_text(p).as_deref() {
            Some("++") => return self.incdec(p.expr(), true, true, false),
            Some("--") => return self.incdec(p.expr(), false, true, false),
            Some("!") => UnOp::Not,
            Some("~") => UnOp::BitNot,
            Some("-") => UnOp::Neg,
            Some("+") => UnOp::Plus,
            _ => return self.broken_value("prefix operator"),
        };
        // `-5` is a constant.
        if let (UnOp::Neg, Some(Expr::Literal(l))) = (un, p.expr()) {
            match self.literal(&l) {
                Value::Int(i) => return self.emit(Instr::Const(Value::Int(i.wrapping_neg()))),
                Value::Float(f) => return self.emit(Instr::Const(Value::Float(-f))),
                _ => {}
            }
        }
        self.expr_or(p.expr(), "operand");
        self.emit(Instr::Un(un));
    }

    fn literal(&mut self, l: &ast::Literal) -> Value {
        let Some(t) = l.token() else {
            self.broken("literal");
            return Value::Undefined;
        };
        let text = t.text();
        match t.kind() {
            SyntaxKind::INT_NUMBER => parse_int(text)
                .map(Value::Int)
                .or_else(|| parse_float(text).map(Value::Float))
                .unwrap_or_else(|| Value::unknown(format!("number {text}"))),
            SyntaxKind::FLOAT_NUMBER => parse_float(text)
                .map(Value::Float)
                .unwrap_or_else(|| Value::unknown(format!("number {text}"))),
            SyntaxKind::STRING => Value::str(&unquote(text)),
            SyntaxKind::ISTRING => Value::IStr(unquote(text.trim_start_matches('&')).into()),
            SyntaxKind::HASH_STRING => self.hash(Role::String, &unquote(&text[1..]), text),
            SyntaxKind::HASH_IDENT => match text.trim_start_matches('#') {
                "" => Value::Hash(0),
                name => self.hash(Role::Var, name, text),
            },
            // `@"x"`, `%"x"`, `t"x"`...: the string as written.
            SyntaxKind::PREFIXED_STRING => Value::str(&unquote(&text[1..])),
            SyntaxKind::TRUE_KW => Value::Int(1),
            SyntaxKind::FALSE_KW => Value::Int(0),
            SyntaxKind::UNDEFINED_KW => Value::Undefined,
            _ => match text.to_ascii_lowercase().as_str() {
                "true" => Value::Int(1),
                "false" => Value::Int(0),
                "undefined" => Value::Undefined,
                _ => Value::unknown(format!("literal {text}")),
            },
        }
    }

    fn hash(&self, role: Role, name: &str, written: &str) -> Value {
        match self.scheme.as_ref().and_then(|s| s.key(role, name)) {
            Some(h) => Value::Hash(h),
            None => Value::unknown(format!("hash {written} (the game has no hash scheme)")),
        }
    }

    fn name_ref(&mut self, n: &ast::NameRef) {
        let name = n.text();
        let lower = name.to_ascii_lowercase();
        if let Some(&s) = self.by_name.get(&lower) {
            self.emit(Instr::LoadLocal(s));
        } else if let Some(g) = global_named(&lower) {
            self.emit(Instr::LoadGlobal(g));
        } else if let Some(c) = self.file_constant(&name) {
            // At the line of the use, not of the constant.
            let saved = self.line_override;
            self.line_override = Some(saved.unwrap_or(self.line));
            self.const_depth += 1;
            if self.const_depth > 16 {
                self.unsupported_value(format!("constant {name} refers to itself"));
            } else {
                self.expr(&c);
            }
            self.const_depth -= 1;
            self.line_override = saved;
        } else if is_macro_like(&name) {
            // Never written here, spelled like a macro: one from a header the workspace lacks.
            self.unsupported_value(format!("macro {name} not expanded"));
        } else {
            let s = self.local(&name);
            self.emit(Instr::LoadLocal(s));
        }
    }

    /// The value of the file constant `name` (IW `NAME = expr;` at file scope).
    fn file_constant(&self, name: &str) -> Option<Expr> {
        let data = self.ws.file(self.def.file);
        let d = data
            .facts
            .defs
            .iter()
            .find(|d| d.kind == DefKind::Const && d.name.eq_ignore_ascii_case(name))?;
        data.syntax()
            .descendants()
            .filter_map(ast::FileConstant::cast)
            .find(|c| c.syntax().text_range() == d.range)?
            .expr()
    }

    fn func_ref(&mut self, q: &ast::QualifiedRef) {
        let Some(name) = q.name_ref() else {
            return self.broken_value("function name");
        };
        self.emit(Instr::FuncRef {
            ns: qualifier(q).map(Into::into),
            name: name.text().into(),
        });
    }

    fn field(&mut self, f: &ast::FieldExpr) {
        self.expr_or(f.base(), "object");
        let Some(name) = field_name(f) else {
            self.emit(Instr::Pop);
            let why = format!("field named by an expression: {}", short_text(f.syntax()));
            return self.unsupported_value(why);
        };
        let end = self.label();
        if f.is_optional() {
            // `a?.b`: undefined when `a` is.
            let load = self.label();
            self.emit(Instr::Dup);
            self.emit(Instr::JumpIfDefined(load));
            self.emit(Instr::Jump(end));
            self.bind(load);
        }
        self.emit(if &*name == "size" {
            Instr::Size
        } else {
            Instr::LoadField(name)
        });
        self.bind(end);
    }

    fn bin(&mut self, b: &ast::BinExpr) {
        let op = bin_text(b).unwrap_or_default();
        let (Some(lhs), Some(rhs)) = (b.lhs(), b.rhs()) else {
            return self.broken_value("operand");
        };
        match op.as_str() {
            "&&" | "||" => {
                let (f, end) = (self.label(), self.label());
                self.branch(&Expr::BinExpr(b.clone()), false, f);
                self.emit(Instr::Const(Value::Int(1)));
                self.emit(Instr::Jump(end));
                self.bind(f);
                self.emit(Instr::Const(Value::Int(0)));
                self.bind(end);
            }
            "??" => {
                let end = self.label();
                self.expr(&lhs);
                self.emit(Instr::Dup);
                self.emit(Instr::JumpIfDefined(end));
                self.emit(Instr::Pop);
                self.expr(&rhs);
                self.bind(end);
            }
            _ => match bin_op(&op) {
                Some(o) => {
                    self.expr(&lhs);
                    self.expr(&rhs);
                    self.emit(Instr::Bin(o));
                }
                None => self.broken_value("binary operator"),
            },
        }
    }

    /// `[a, b]` (keys 0..), or with `key: value` elements a keyed array (plain elements then
    /// take their position as key).
    fn array(&mut self, a: &ast::ArrayExpr) {
        let keyed = a.array_elements().next().is_some();
        let mut n = 0usize;
        for c in a.syntax().children() {
            if let Some(el) = ast::ArrayElement::cast(c.clone()) {
                self.expr_or(el.key(), "array key");
                self.expr_or(el.value(), "array value");
                n += 1;
            } else if let Some(e) = Expr::cast(c) {
                if keyed {
                    self.emit(Instr::Const(Value::Int(n as i64)));
                }
                self.expr(&e);
                n += 1;
            }
        }
        match (u16::try_from(n), keyed) {
            (Ok(n), false) => self.emit(Instr::MakeArray(n)),
            (Ok(n), true) => self.emit(Instr::MakeArrayKeyed(n)),
            (Err(_), _) => self.unsupported_value("array literal over 65535 elements"),
        }
    }

    fn struct_lit(&mut self, s: &ast::StructExpr) {
        let fields: Vec<ast::StructField> = s.struct_fields().collect();
        let mut names = Vec::with_capacity(fields.len());
        for f in &fields {
            let name = f.key().and_then(|k| match strip_parens(&k) {
                Expr::NameRef(n) => Some(n.text().to_ascii_lowercase().into()),
                Expr::Literal(l) => literal_name(&l),
                _ => None,
            });
            match name {
                Some(n) => names.push(n),
                None => {
                    let why = format!("struct key not a name: {}", short_text(f.syntax()));
                    return self.unsupported_value(why);
                }
            }
        }
        for f in &fields {
            self.expr_or(f.value(), "struct field value");
        }
        self.emit(Instr::MakeStruct(names));
    }

    // ----- places and assignments ----------------------------------------------------------

    /// Can `e` be evaluated again instead of being saved (no side effects)?
    fn pure(e: &Expr) -> bool {
        match e {
            Expr::Literal(_) | Expr::NameRef(_) | Expr::FunctionRef(_) | Expr::QualifiedRef(_) => {
                true
            }
            Expr::ParenExpr(p) => p.expr().is_some_and(|i| Self::pure(&i)),
            Expr::FieldExpr(f) => f.base().is_some_and(|b| Self::pure(&b)) && f.field().is_some(),
            Expr::IndexExpr(i) => {
                i.base().is_some_and(|b| Self::pure(&b))
                    && i.index().is_some_and(|k| Self::pure(&k))
            }
            _ => false,
        }
    }

    fn obj(&mut self, e: Option<Expr>) -> Obj {
        match e {
            Some(e) if Self::pure(&e) => Obj::Expr(e),
            Some(e) => {
                self.expr(&e);
                let t = self.temp("t");
                self.emit(Instr::StoreLocal(t));
                Obj::Temp(t)
            }
            None => {
                self.broken("operand");
                Obj::Temp(self.temp("t"))
            }
        }
    }

    fn push_obj(&mut self, o: &Obj) {
        match o {
            Obj::Expr(e) => self.expr(e),
            Obj::Temp(t) => self.emit(Instr::LoadLocal(*t)),
        }
    }

    /// Evaluate the operands of the place `e` that cannot be evaluated twice.
    fn place(&mut self, e: &Expr) -> Place {
        match strip_parens(e) {
            Expr::NameRef(n) => {
                let name = n.text();
                let lower = name.to_ascii_lowercase();
                if global_named(&lower).is_some() && !self.by_name.contains_key(&lower) {
                    return Place::Value(Obj::Expr(e.clone()));
                }
                Place::Local(self.local(&name))
            }
            Expr::FieldExpr(f) => match field_name(&f) {
                Some(name) => Place::Field(self.obj(f.base()), name),
                None => Place::Value(self.obj(Some(e.clone()))),
            },
            Expr::IndexExpr(i) => {
                let container = match i.base() {
                    Some(b) => self.place(&b),
                    None => Place::Value(self.obj(None)),
                };
                let key = self.obj(i.index());
                Place::Index(Box::new(container), key)
            }
            other => Place::Value(self.obj(Some(other))),
        }
    }

    fn load(&mut self, p: &Place) {
        match p {
            Place::Local(s) => self.emit(Instr::LoadLocal(*s)),
            Place::Field(o, name) => {
                self.push_obj(o);
                self.emit(if &**name == "size" {
                    Instr::Size
                } else {
                    Instr::LoadField(name.clone())
                });
            }
            Place::Index(c, k) => {
                self.load(c);
                self.push_obj(k);
                self.emit(Instr::LoadIndex);
            }
            Place::Value(o) => self.push_obj(o),
        }
    }

    /// Store the value `val` pushes into `p`. An index store writes its container back.
    fn store(&mut self, p: &Place, val: &mut dyn FnMut(&mut Self)) {
        match p {
            Place::Local(s) => {
                val(self);
                self.emit(Instr::StoreLocal(*s));
            }
            Place::Field(o, name) => {
                self.push_obj(o);
                val(self);
                self.emit(Instr::StoreField(name.clone()));
            }
            Place::Index(c, k) => {
                self.store(c, &mut |s: &mut Self| {
                    s.load(c);
                    s.push_obj(k);
                    val(s);
                    s.emit(Instr::StoreIndex);
                });
            }
            Place::Value(_) => {
                val(self);
                self.emit(Instr::Pop);
            }
        }
    }

    fn assign(&mut self, a: &ast::AssignExpr, want: bool) {
        let op = a.op().map(|t| t.text().to_owned()).unwrap_or_default();
        let (Some(lhs), Some(rhs)) = (a.lhs(), a.rhs()) else {
            self.broken("assignment");
            return self.push_if(want);
        };
        if let (Expr::ArrayExpr(targets), "=") = (strip_parens(&lhs), op.as_str()) {
            return self.tuple_assign(&targets, &rhs, want);
        }
        let place = self.place(&lhs);
        if let Place::Value(_) = place {
            self.unsupported(format!("cannot assign to {}", short_text(lhs.syntax())));
            self.effect(&rhs);
            return self.push_if(want);
        }
        if op == "=" {
            self.store(&place, &mut |s| s.expr(&rhs));
        } else {
            let Some(bop) = bin_op(op.trim_end_matches('=')) else {
                self.broken("assignment operator");
                return self.push_if(want);
            };
            let p2 = place.clone();
            self.store(&place, &mut |s| {
                s.load(&p2);
                s.expr(&rhs);
                s.emit(Instr::Bin(bop));
            });
        }
        if want {
            self.load(&place);
        }
    }

    /// `[ a, b ] = v;`: `a = v[0]; b = v[1];`.
    fn tuple_assign(&mut self, targets: &ast::ArrayExpr, rhs: &Expr, want: bool) {
        self.expr(rhs);
        let t = self.temp("t");
        self.emit(Instr::StoreLocal(t));
        for (i, target) in targets.exprs().enumerate() {
            self.emit(Instr::LoadLocal(t));
            self.emit(Instr::Const(Value::Int(i as i64)));
            self.emit(Instr::LoadIndex);
            self.store_top(&target);
        }
        if want {
            self.emit(Instr::LoadLocal(t));
        }
    }

    /// `++x`, `x--`...; with `want`, pushes the new value (prefix) or the old one (postfix).
    fn incdec(&mut self, target: Option<Expr>, inc: bool, want: bool, postfix: bool) {
        let Some(target) = target else {
            self.broken("operand of ++/--");
            return self.push_if(want);
        };
        let place = self.place(&target);
        if let Place::Value(_) = place {
            self.unsupported(format!("cannot increment {}", short_text(target.syntax())));
            return self.push_if(want);
        }
        if want && postfix {
            self.load(&place);
        }
        let p2 = place.clone();
        self.store(&place, &mut |s| {
            s.load(&p2);
            s.emit(Instr::Const(Value::Int(1)));
            s.emit(Instr::Bin(if inc { BinOp::Add } else { BinOp::Sub }));
        });
        if want && !postfix {
            self.load(&place);
        }
    }

    // ----- calls ---------------------------------------------------------------------------

    /// Push the arguments; `None` (and nothing pushed) when there are more than 255.
    fn args(&mut self, list: Option<ast::ArgList>) -> Option<u8> {
        let args: Vec<Expr> = list.map(|l| l.exprs().collect()).unwrap_or_default();
        let argc = u8::try_from(args.len()).ok()?;
        for a in &args {
            self.expr(a);
        }
        Some(argc)
    }

    fn call(&mut self, c: &ast::CallExpr, want: bool) {
        let Some(callee) = c.callee() else {
            self.broken_value("called function");
            return self.drop_if(!want);
        };
        let receiver = c.receiver();
        let (ns, name) = match &callee {
            Expr::NameRef(n) => (None, n.text()),
            Expr::QualifiedRef(q) => match q.name_ref() {
                Some(n) => (qualifier(q), n.text()),
                None => {
                    self.broken_value("called function");
                    return self.drop_if(!want);
                }
            },
            _ => {
                self.unsupported_value(format!("call of {}", short_text(callee.syntax())));
                return self.drop_if(!want);
            }
        };
        if ns.is_none() {
            let lower = name.to_ascii_lowercase();
            let args: Vec<Expr> = c
                .arg_list()
                .map(|l| l.exprs().collect())
                .unwrap_or_default();
            match lower.as_str() {
                "notify" | "endon" | "waittill" | "waittillmatch" => {
                    return self.event_call(&lower, receiver, args, want);
                }
                "waitframe" if self.waitframe_builtin && receiver.is_none() => {
                    match args.first() {
                        Some(n) => self.expr(n),
                        None => self.emit(Instr::Const(Value::Int(1))),
                    }
                    self.emit(Instr::WaitFrame);
                    return self.push_if(want);
                }
                "waittillframeend" if receiver.is_none() && args.is_empty() => {
                    self.emit(Instr::WaittillFrameEnd);
                    return self.push_if(want);
                }
                _ => {}
            }
        }
        let Some(mode) = call_mode(c.modifier()) else {
            self.unsupported_value("threadendon call");
            return self.drop_if(!want);
        };
        if let Some(r) = &receiver {
            self.expr(r);
        }
        let Some(argc) = self.args(c.arg_list()) else {
            self.drop_if(receiver.is_some());
            self.unsupported_value("call with more than 255 arguments");
            return self.drop_if(!want);
        };
        self.emit(Instr::Call {
            target: Callee::Named {
                ns: ns.map(Into::into),
                name: name.into(),
            },
            argc,
            mode,
            has_self: receiver.is_some(),
        });
        self.drop_if(!want);
    }

    fn pointer_call(&mut self, c: &ast::PointerCallExpr, want: bool) {
        let Some(mode) = call_mode(c.modifier()) else {
            self.unsupported_value("threadendon call");
            return self.drop_if(!want);
        };
        let receiver = c.receiver();
        if let Some(r) = &receiver {
            self.expr(r);
        }
        self.expr_or(c.target(), "function pointer");
        let Some(argc) = self.args(c.arg_list()) else {
            self.emit(Instr::Pop);
            self.drop_if(receiver.is_some());
            self.unsupported_value("call with more than 255 arguments");
            return self.drop_if(!want);
        };
        self.emit(Instr::Call {
            target: Callee::Pointer,
            argc,
            mode,
            has_self: receiver.is_some(),
        });
        self.drop_if(!want);
    }

    /// The events and the bindings of `waittill` (per the game's `waittill_multiple_events`)
    /// or `waittillmatch` (event and match value, then bindings).
    fn split_waittill(&self, kind: &str, args: Vec<Expr>) -> (Vec<Expr>, Vec<Expr>) {
        if kind == "waittillmatch" {
            let mut events = args;
            let binds = events.split_off(events.len().min(2));
            return (events, binds);
        }
        let mut events = Vec::new();
        let mut binds = Vec::new();
        for (i, a) in args.into_iter().enumerate() {
            let event = i == 0
                || match self.waittill_args {
                    EventArgs::Events => true,
                    EventArgs::Bindings => false,
                    EventArgs::Guess => binds.is_empty() && is_event_literal(&a),
                };
            if event {
                events.push(a);
            } else {
                binds.push(a);
            }
        }
        (events, binds)
    }

    /// `notify`, `endon`, `waittill`, `waittillmatch` on the receiver (else `self`).
    fn event_call(&mut self, kind: &str, receiver: Option<Expr>, args: Vec<Expr>, want: bool) {
        if args.is_empty() || args.len() > 255 {
            self.unsupported_value(format!("{kind} with {} arguments", args.len()));
            return self.drop_if(!want);
        }
        match &receiver {
            Some(r) => self.expr(r),
            None => self.emit(Instr::LoadGlobal(Global::SelfObj)),
        }
        match kind {
            "notify" => {
                for a in &args {
                    self.expr(a);
                }
                self.emit(Instr::Notify(args.len() as u8));
                self.push_if(want);
            }
            "endon" => {
                let n = match self.endon_args {
                    EventArgs::Bindings => 1,
                    _ => args.len(),
                };
                for a in &args[..n] {
                    self.expr(a);
                }
                self.emit(Instr::Endon(n as u8));
                self.push_if(want);
            }
            _ => {
                let (events, binds) = self.split_waittill(kind, args);
                for e in &events {
                    self.expr(e);
                }
                let nbinds = binds.len() as u8;
                if kind == "waittill" {
                    self.emit(Instr::Waittill {
                        events: events.len() as u8,
                        binds: nbinds,
                    });
                } else {
                    if events.len() < 2 {
                        self.emit(Instr::Const(Value::Undefined));
                    }
                    self.emit(Instr::WaittillMatch { binds: nbinds });
                }
                for b in binds.iter().rev() {
                    self.store_top(b);
                }
                self.drop_if(!want);
            }
        }
    }

    // ----- macros --------------------------------------------------------------------------

    /// Lower the macro use `e` from its expansion: as statements (`value` false) or as one
    /// expression. False when `e` is not a use of a macro the workspace defines.
    fn try_macro(&mut self, e: &Expr, value: bool) -> bool {
        if self.in_macro > 0 {
            return false;
        }
        let Some(name) = macro_name(e) else {
            return false;
        };
        if self.ws.macros_spelled(&name).next().is_none() {
            return false;
        }
        let ws = self.ws;
        let file = self.def.file;
        let expansions = self.expansions.get_or_insert_with(|| {
            ws.macro_expansions(file)
                .into_iter()
                .map(|x| (x.use_range.start(), x))
                .collect()
        });
        let range = e.syntax().text_range();
        let Some(x) = expansions
            .get(&range.start())
            .filter(|x| x.use_range == range)
        else {
            return false;
        };
        let x = x.clone();
        let fail = |s: &mut Self, why: String| {
            if value {
                s.unsupported_value(why);
            } else {
                s.unsupported(why);
            }
        };
        if !x.complete {
            fail(self, format!("macro {name}: incomplete expansion"));
            return true;
        }
        let parse = x.parse(self.dialect);
        if parse.errors().iter().any(|e| e.is_syntax()) {
            fail(self, format!("macro {name}: its expansion does not parse"));
            return true;
        }
        let stmts: Vec<Stmt> = parse
            .syntax()
            .descendants()
            .find_map(FunctionDef::cast)
            .and_then(|f| f.body())
            .map(|b| {
                b.stmts()
                    .filter(|s| !matches!(s, Stmt::EmptyStmt(_)))
                    .collect()
            })
            .unwrap_or_default();
        let saved = self.line_override;
        self.line_override = Some(self.line);
        self.in_macro += 1;
        if value {
            match stmts.as_slice() {
                [Stmt::ExprStmt(s)] if s.expr().is_some() => self.expr(&s.expr().expect("some")),
                _ => fail(self, format!("macro {name} is not an expression")),
            }
        } else {
            for s in &stmts {
                self.stmt(s);
            }
        }
        self.in_macro -= 1;
        self.line_override = saved;
        true
    }
}

// ----- listing ---------------------------------------------------------------------------------

impl ir::Function {
    /// A readable listing: signature, locals, then `pc line instruction`, one per line.
    pub fn listing(&self) -> String {
        let mut s = String::new();
        let params: Vec<String> = self
            .params
            .iter()
            .map(|p| {
                let amp = if p.by_ref { "&" } else { "" };
                let def = if p.has_default { " = .." } else { "" };
                format!("{amp}{}{def}", p.name)
            })
            .chain(self.vararg.then(|| "...".to_owned()))
            .collect();
        let _ = writeln!(
            s,
            "function {}({}) line {}",
            self.name,
            params.join(", "),
            self.line
        );
        let _ = writeln!(s, "locals: {}", self.locals.join(" "));
        for (pc, i) in self.code.iter().enumerate() {
            let _ = writeln!(s, "{pc:4} {:4}  {}", self.line_at(pc), self.instr_text(i));
        }
        s
    }

    /// One instruction as text, locals by name.
    pub fn instr_text(&self, i: &Instr) -> String {
        let local = |n: &u16| {
            self.locals
                .get(*n as usize)
                .map_or_else(|| format!("#{n}"), |l| l.to_string())
        };
        match i {
            Instr::Const(v) => format!("Const {}", value_text(v)),
            Instr::LoadLocal(n) => format!("LoadLocal {}", local(n)),
            Instr::StoreLocal(n) => format!("StoreLocal {}", local(n)),
            Instr::LoadGlobal(g) => format!("LoadGlobal {}", g.name()),
            Instr::LoadField(f) => format!("LoadField {f}"),
            Instr::StoreField(f) => format!("StoreField {f}"),
            Instr::Bin(op) => format!("Bin {}", op.symbol()),
            Instr::Un(op) => format!("Un {op:?}"),
            Instr::IsType(t) => format!("IsType {t}"),
            Instr::Jump(t) => format!("Jump {t}"),
            Instr::JumpIfFalse(t) => format!("JumpIfFalse {t}"),
            Instr::JumpIfTrue(t) => format!("JumpIfTrue {t}"),
            Instr::JumpIfDefined(t) => format!("JumpIfDefined {t}"),
            Instr::MakeArray(n) => format!("MakeArray {n}"),
            Instr::MakeArrayKeyed(n) => format!("MakeArrayKeyed {n}"),
            Instr::MakeStruct(f) => format!("MakeStruct [{}]", f.join(", ")),
            Instr::FuncRef { ns: Some(ns), name } => format!("FuncRef &{ns}::{name}"),
            Instr::FuncRef { ns: None, name } => format!("FuncRef &{name}"),
            Instr::Call {
                target,
                argc,
                mode,
                has_self,
            } => {
                let t = match target {
                    Callee::Named { ns: Some(ns), name } => format!("{ns}::{name}"),
                    Callee::Named { ns: None, name } => name.to_string(),
                    Callee::Pointer => "[[ ]]".to_owned(),
                };
                let m = match mode {
                    CallMode::Normal => "",
                    CallMode::Thread => " thread",
                    CallMode::ChildThread => " childthread",
                };
                let s = if *has_self { " self" } else { "" };
                format!("Call {t}/{argc}{m}{s}")
            }
            Instr::Notify(n) => format!("Notify {n}"),
            Instr::Waittill { events, binds } => format!("Waittill events={events} binds={binds}"),
            Instr::WaittillMatch { binds } => format!("WaittillMatch binds={binds}"),
            Instr::Endon(n) => format!("Endon {n}"),
            Instr::Unsupported(why) => format!("Unsupported {why:?}"),
            other => format!("{other:?}"),
        }
    }
}

/// A constant as the listing shows it (independent of `value::display`).
fn value_text(v: &Value) -> String {
    match v {
        Value::Undefined => "undefined".to_owned(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => format!("{f:?}"),
        Value::Str(s) => format!("{:?}", &**s),
        Value::IStr(s) => format!("&{:?}", &**s),
        Value::Hash(h) => format!("#{h:x}"),
        Value::Vector([x, y, z]) => format!("({x:?}, {y:?}, {z:?})"),
        Value::Unknown(u) => format!("unknown({})", u.why),
        other => other.type_name().to_owned(),
    }
}
