//! Linking: from a call as written to the script function it reaches, and the per-run cache of
//! lowered functions.
//!
//! Owner: task D. Resolution follows gruff's resolver (`gsc_sema::resolve`, the same rules as
//! go-to-definition), falling back to `Workspace::callables_matching` (first definition,
//! preferring the caller's namespace). Hashed names resolve like any other name.

use std::collections::HashMap;
use std::rc::Rc;

use gsc_sema::{DefId, Workspace};

use crate::ir;
use crate::lower::{lower, LowerError};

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

    /// Registers an already lowered function under its `def` (tests, embedders): later
    /// [`Linker::function`] calls return it instead of lowering.
    pub fn insert(&mut self, f: ir::Function) -> Rc<ir::Function> {
        let f = Rc::new(f);
        self.failed.remove(&f.def);
        self.cache.insert(f.def, f.clone());
        f
    }

    /// The script function a call `ns::name(...)` (or bare `name(...)` when `ns` is `None`)
    /// written inside function `from` reaches; `None`: not a script function (the VM then tries
    /// the builtin stubs, then gives Unknown("unresolved call <name>")).
    ///
    /// `from` is the calling function's definition rather than its file: the namespace in
    /// effect is per definition (`#namespace` can change mid-file).
    pub fn resolve_call(&self, from: DefId, ns: Option<&str>, name: &str) -> Option<DefId> {
        // Task D: implement with `Workspace::resolve_target(from.file, &def.ns, class, &Target)`,
        // then the callables fallback.
        let _ = (from, ns, name);
        None
    }
}

/// Find the entry function by name for MCP/CLI requests: `name` or `ns::name`, optionally in
/// the file whose path (relative, `/`-separated) ends with `file`. Ambiguity: the first
/// definition, and the error lists the others when `file` is needed.
pub fn find_function(ws: &Workspace, name: &str, file: Option<&str>) -> Result<DefId, String> {
    // Task D: implement (qualified names, file filter, hashed names).
    let _ = file;
    ws.callables_named(name)
        .first()
        .copied()
        .ok_or_else(|| format!("no function named {name}"))
}
