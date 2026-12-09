//! Linking: from a call as written to the script function it reaches, and the per-run cache of
//! lowered functions.
//!
//! Owner: task D. Resolution follows gruff's resolver (`gsc_sema::resolve`, the same rules as
//! go-to-definition), falling back to `Workspace::callables_matching` (first definition,
//! preferring the caller's file, then its namespace, then its root). Hashed names resolve like
//! any other name. A `private` function is reached only from its own file.

use std::collections::HashMap;
use std::rc::Rc;

use gsc_sema::{DefId, DefKind, How, Target, Workspace};

use crate::ir;
use crate::lower::{lower, LowerError};
use crate::value::FuncRef;

/// Resolves calls and caches lowered functions, for one simulation run (or several runs of the
/// same request: Monte Carlo).
pub struct Linker<'ws> {
    pub ws: &'ws Workspace,
    cache: HashMap<DefId, Rc<ir::Function>>,
    /// Functions that failed to lower, so that a failure is reported once and not retried.
    failed: HashMap<DefId, LowerError>,
}

impl<'ws> Linker<'ws> {
    pub fn new(ws: &'ws Workspace) -> Linker<'ws> {
        Linker {
            ws,
            cache: HashMap::new(),
            failed: HashMap::new(),
        }
    }

    /// The lowered function `def`, lowered on first use and cached.
    pub fn function(&mut self, def: DefId) -> Result<Rc<ir::Function>, LowerError> {
        if let Some(f) = self.cache.get(&def) {
            return Ok(f.clone());
        }
        if let Some(e) = self.failed.get(&def) {
            return Err(e.clone());
        }
        match lower(self.ws, def) {
            Ok(f) => {
                let f = Rc::new(f);
                self.cache.insert(def, f.clone());
                Ok(f)
            }
            Err(e) => {
                self.failed.insert(def, e.clone());
                Err(e)
            }
        }
    }

    /// The lowered function `def` when it was already lowered.
    pub fn cached(&self, def: DefId) -> Option<Rc<ir::Function>> {
        self.cache.get(&def).cloned()
    }

    /// Registers an already lowered function under its `def` (tests, embedders): later
    /// [`Linker::function`] calls return it instead of lowering.
    pub fn insert(&mut self, f: ir::Function) -> Rc<ir::Function> {
        let f = Rc::new(f);
        self.failed.remove(&f.def);
        self.cache.insert(f.def, f.clone());
        f
    }

    /// The script function a call `ns::name(...)` (bare `name(...)` when `ns` is `None`,
    /// `::name` when `Some("")`) written inside function `from` reaches; `None`: not a script
    /// function (the VM then tries the builtin stubs, then Unknown("unresolved call <name>")).
    /// `from` is a definition, not a file: `#namespace` can change mid-file.
    ///
    /// Order: gruff's resolver (`Workspace::resolve_target`, as go-to-definition); a builtin
    /// there gives `None`; an unresolved name falls back to any function of that name.
    pub fn resolve_call(&self, from: DefId, ns: Option<&str>, name: &str) -> Option<DefId> {
        let ws = self.ws;
        let f = from.file;
        let caller = ws.def(from);
        let cfg = ws.profile_of(f).config;
        let name = cfg.ident(name.trim());
        let target = match ns {
            None => Target::Bare(name.clone()),
            Some("") => Target::Qualified(None, name.clone()),
            Some(q) => Target::Qualified(Some(cfg.ident(q)), name.clone()),
        };
        let r = ws.resolve_target(f, &caller.ns, caller.class(), &target);
        match r.how {
            How::Builtin | How::BuiltinOtherVm => None,
            how if how.is_script() => match r.def {
                Some(d) if self.callable_from(from, d) => Some(d),
                // A macro, or a private function of another file: not callable here.
                _ => None,
            },
            _ => self.fallback(from, ns, &name),
        }
    }

    /// Any function `name` of the workspace for a call the resolver left unresolved (a file
    /// missing from the workspace, a `#using` the engine would need): preferring the caller's
    /// file, then the named (or the caller's) namespace, then the caller's root, then primary
    /// files. Functions and methods only; private ones only from their own file.
    fn fallback(&self, from: DefId, ns: Option<&str>, name: &str) -> Option<DefId> {
        let ws = self.ws;
        let caller = ws.def(from);
        let want_ns = match ns {
            Some(q) if !q.is_empty() && !q.contains(['/', '\\']) => q,
            _ => caller.ns.as_str(),
        };
        let root = ws.file(from.file).meta.root;
        ws.callables_matching(from.file, name)
            .iter()
            .copied()
            .filter(|&d| self.callable_from(from, d))
            .filter(|&d| ns != Some("") || d.file == from.file)
            .min_by_key(|&d| {
                (
                    usize::from(d.file != from.file),
                    usize::from(!ws.def(d).ns.eq_ignore_ascii_case(want_ns)),
                    usize::from(ws.file(d.file).meta.root != root),
                    usize::from(ws.is_library(d.file)),
                    d,
                )
            })
    }

    /// Can a call in `from` run `d`? A function or method, and private ones only from their
    /// own file.
    fn callable_from(&self, from: DefId, d: DefId) -> bool {
        let def = self.ws.def(d);
        matches!(def.kind, DefKind::Function | DefKind::Method)
            && (d.file == from.file || !is_private(&def.flags))
    }

    /// The value of `&name` / `&ns::name` written in `from`: the script function it reaches,
    /// else a builtin (catalogue or stub), else [`FuncRef::Unresolved`].
    pub fn func_ref(&self, from: DefId, ns: Option<&str>, name: &str) -> FuncRef {
        if let Some(d) = self.resolve_call(from, ns, name) {
            return FuncRef::Script {
                def: d,
                name: self.ws.def(d).qualified().into(),
            };
        }
        let lower = name.trim().to_ascii_lowercase();
        let sys = ns.is_none_or(|q| q.is_empty() || q.eq_ignore_ascii_case("sys"));
        if sys && (self.ws.is_builtin(from.file, &lower) || crate::builtins::is_stubbed(&lower)) {
            return FuncRef::Builtin(lower.into());
        }
        FuncRef::Unresolved {
            ns: ns.map(Into::into),
            name: name.into(),
        }
    }

    /// The script function a pointer value calls, from `from`: `Script` as is, `Unresolved`
    /// retried (as a call written in `from`), `Builtin` none.
    pub fn resolve_func_ref(&self, from: DefId, f: &FuncRef) -> Option<DefId> {
        match f {
            FuncRef::Script { def, .. } => Some(*def),
            FuncRef::Builtin(_) => None,
            FuncRef::Unresolved { ns, name } => self.resolve_call(from, ns.as_deref(), name),
        }
    }
}

fn is_private(flags: &str) -> bool {
    flags.split(',').any(|f| f.trim() == "private")
}

/// Every function `name` (`name`, `ns::name`, `class::method`; any case) could designate, for
/// requests by name: functions and methods, primary files before library ones, then in
/// workspace order. Hashed spellings (`function_1a2b3c4d`) match too.
pub fn function_candidates(ws: &Workspace, name: &str) -> Vec<DefId> {
    let name = name.trim().trim_end_matches("()").trim();
    let (ns, short) = match name.rsplit_once("::") {
        Some((q, n)) => (Some(q), n),
        None => (None, name),
    };
    let mut out: Vec<DefId> = Vec::new();
    let mut push = |defs: &[DefId]| {
        for &d in defs {
            if !out.contains(&d) {
                out.push(d);
            }
        }
    };
    push(ws.callables_named(short));
    push(ws.callables_named(&short.to_ascii_lowercase()));
    // Hashed lookups depend on a file's profile: any file gives the scheme.
    if let Some(f) = ws.files().next() {
        push(ws.callables_matching(f, short));
        push(ws.callables_matching(f, &short.to_ascii_lowercase()));
    }
    out.retain(|&d| {
        let def = ws.def(d);
        matches!(def.kind, DefKind::Function | DefKind::Method)
            && ns.is_none_or(|q| {
                def.ns.eq_ignore_ascii_case(q)
                    || def.class().is_some_and(|c| c.eq_ignore_ascii_case(q))
                    || def.qualified().eq_ignore_ascii_case(name)
            })
    });
    out.sort_by_key(|&d| (ws.is_library(d.file), d));
    out
}

/// Does the file's relative path end with `file` (`/` or `\` separators, any case, whole path
/// components)?
fn file_matches(rel: &str, file: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").trim_matches('/').to_ascii_lowercase();
    let (rel, file) = (norm(rel), norm(file));
    !file.is_empty() && (rel == file || rel.ends_with(&format!("/{file}")))
}

/// Find the entry function by name for MCP/CLI requests: `name` or `ns::name`, optionally in
/// the file whose path (relative, `/`-separated) ends with `file`. Ambiguity: the first
/// definition (primary files first); when `file` matches none of them, the error lists the
/// files that define it.
pub fn find_function(ws: &Workspace, name: &str, file: Option<&str>) -> Result<DefId, String> {
    let all = function_candidates(ws, name);
    if all.is_empty() {
        return Err(format!("no function named {}", name.trim()));
    }
    let Some(file) = file.map(str::trim).filter(|f| !f.is_empty()) else {
        return Ok(all[0]);
    };
    all.iter()
        .copied()
        .find(|&d| file_matches(&ws.file(d.file).meta.rel, file))
        .ok_or_else(|| {
            let files: Vec<String> = all
                .iter()
                .map(|&d| ws.file(d.file).meta.rel.clone())
                .collect();
            format!(
                "no function named {} in a file matching `{file}`; defined in: {}",
                name.trim(),
                files.join(", ")
            )
        })
}
