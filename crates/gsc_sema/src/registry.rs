//! Callback registries: `register( #"group", #"key", &f )` in one file, `call( #"group",
//! #"key", ... )` in another, declared by `[[registry]]` in `gruff.toml`
//! (`docs/configuration.md#callback-registries`). Calls whose keys are all literals get an extra
//! edge ([`crate::How::Registry`]) to every function registered under the same keys; a key that
//! is not a literal is never guessed. Registry functions are matched by the name written at the
//! call (and by hash), not by their definition, which a decompiled corpus often lacks.

use std::collections::HashMap;

use gsc_hash::{Role, Scheme};
use gsc_syntax::ast::{AstNode, CallExpr, Expr};
use gsc_syntax::{SyntaxKind, TextRange, TextSize};

use crate::facts::{strip_parens, Target};
use crate::ide::Hit;
use crate::par::par_map;
use crate::profile::Config;
use crate::workspace::{DefId, FileId, Workspace};

/// A function named in a registry declaration: `ns::name`, or `name` in any namespace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryFn {
    pub ns: Option<String>,
    pub name: String,
}

impl RegistryFn {
    /// Read `ns::name` or `name`.
    pub fn parse(s: &str) -> Result<RegistryFn, String> {
        let s = s.trim();
        let (ns, name) = match s.rsplit_once("::") {
            Some((ns, name)) => (Some(ns.trim().to_owned()), name.trim()),
            None => (None, s),
        };
        let ok = |x: &str| {
            !x.is_empty()
                && x.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '\\'))
        };
        if !ok(name) || ns.as_deref().is_some_and(|n| !ok(n)) {
            return Err(format!(
                "`{s}` is not a function name (`ns::name` or `name`)"
            ));
        }
        Ok(RegistryFn {
            ns,
            name: name.to_owned(),
        })
    }

    /// Is this the function `ns::name` (identifier case) of a call?
    fn matches(&self, cfg: &Config, scheme: Option<&Scheme>, ns: &str, name: &str) -> bool {
        let same = |role: Role, want: &str, written: &str| {
            cfg.ident(want) == written
                || scheme.is_some_and(|s| {
                    matches!((s.key(role, want), s.key(role, written)), (Some(a), Some(b)) if a == b)
                })
        };
        same(Role::Function, &self.name, name)
            && self
                .ns
                .as_deref()
                .is_none_or(|want| same(Role::Namespace, want, ns))
    }
}

/// One registry: the functions that register into it and call through it, and where the keys
/// and the function are among their arguments (0-based).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registry {
    pub register: Vec<RegistryFn>,
    pub call: Vec<RegistryFn>,
    /// The key arguments, the same positions in the registering and the calling functions.
    pub key_args: Vec<usize>,
    /// The function argument of the registering functions (`&f`).
    pub fn_arg: usize,
}

impl Registry {
    /// A registry from its declaration, checked.
    pub fn new(
        register: &[String],
        call: &[String],
        key_args: Vec<usize>,
        fn_arg: usize,
    ) -> Result<Registry, String> {
        let parse = |v: &[String], what: &str| -> Result<Vec<RegistryFn>, String> {
            if v.is_empty() {
                return Err(format!("a registry needs at least one `{what}` function"));
            }
            v.iter().map(|s| RegistryFn::parse(s)).collect()
        };
        if key_args.is_empty() {
            return Err("a registry needs `key_args`: the positions of its keys".to_owned());
        }
        if key_args.contains(&fn_arg) {
            return Err(format!("`fn_arg` {fn_arg} is also a key argument"));
        }
        Ok(Registry {
            register: parse(register, "register")?,
            call: parse(call, "call")?,
            key_args,
            fn_arg,
        })
    }
}

/// A call that also reaches `def` through registry `registry` of its file's profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegistryEdge {
    /// The call: an index into the file's `facts.refs`.
    pub ref_index: u32,
    pub def: DefId,
    pub registry: u32,
}

/// The registrations and calls of every registry, linked.
#[derive(Debug, Default)]
pub struct RegistryGraph {
    /// Edges by calling file, sorted by reference then definition.
    edges: HashMap<FileId, Vec<RegistryEdge>>,
    /// Registrations with literal keys and a resolved function.
    pub registrations: usize,
    /// Calls with literal keys.
    pub calls: usize,
    /// Calls with literal keys that reach at least one registered function.
    pub linked: usize,
}

impl RegistryGraph {
    /// The edges of the calls in `f`, by reference index.
    pub fn edges(&self, f: FileId) -> &[RegistryEdge] {
        self.edges.get(&f).map_or(&[], Vec::as_slice)
    }

    /// Every edge, file by file (in no particular file order).
    pub fn all(&self) -> impl Iterator<Item = (FileId, &RegistryEdge)> {
        self.edges
            .iter()
            .flat_map(|(f, v)| v.iter().map(move |e| (*f, e)))
    }
}

/// A key as compared: a hash literal by value (`#"hash_1a2b"` and `#"name"` are one key when the
/// game hashes `#"..."`), other literals by their text.
pub fn literal_key(scheme: Option<&Scheme>, e: &Expr) -> Option<String> {
    let Expr::Literal(lit) = strip_parens(e.clone()) else {
        return None;
    };
    let t = lit.token()?;
    let text = t.text();
    match t.kind() {
        SyntaxKind::STRING => Some(text.to_owned()),
        SyntaxKind::INT_NUMBER => Some(text.to_ascii_lowercase()),
        SyntaxKind::HASH_STRING | SyntaxKind::ISTRING | SyntaxKind::PREFIXED_STRING => {
            let quote = text.find('"')?;
            let (prefix, body) = text.split_at(quote);
            let content = body.trim_start_matches('"').trim_end_matches('"');
            if prefix == "#" {
                if let Some(v) = scheme.and_then(|s| s.key(Role::String, content)) {
                    return Some(format!("#{v:x}"));
                }
            }
            Some(format!("{prefix}\"{}\"", content.to_ascii_lowercase()))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Register,
    Call,
}

/// A registration or a call found in a file.
struct Site {
    ref_index: u32,
    registry: u32,
    side: Side,
    keys: Vec<String>,
    /// The registered function (registrations only).
    def: Option<DefId>,
}

impl Workspace {
    /// Does any profile declare a registry?
    pub fn has_registries(&self) -> bool {
        self.profiles_iter().any(|p| !p.registries.is_empty())
    }

    /// The registry graph of the workspace, built on first use and dropped on every change.
    pub fn registry_graph(&self) -> std::sync::Arc<RegistryGraph> {
        self.registry_cache
            .get_or_init(|| std::sync::Arc::new(self.build_registry_graph()))
            .clone()
    }

    /// The edges of the calls of `f` through registries (empty without a `[[registry]]`).
    pub fn registry_edges(&self, f: FileId) -> Vec<RegistryEdge> {
        if !self.has_registries() {
            return Vec::new();
        }
        self.registry_graph().edges(f).to_vec()
    }

    /// The functions a registry call at `offset` reaches.
    pub fn registry_targets_at(&self, f: FileId, offset: TextSize) -> Vec<DefId> {
        if !self.has_registries() {
            return Vec::new();
        }
        let Some(Hit::Ref(i)) = self.hit(f, offset) else {
            return Vec::new();
        };
        self.registry_graph()
            .edges(f)
            .iter()
            .filter(|e| e.ref_index as usize == i)
            .map(|e| e.def)
            .collect()
    }

    fn build_registry_graph(&self) -> RegistryGraph {
        let files: Vec<FileId> = self
            .files()
            .filter(|&f| !self.profile_of(f).registries.is_empty())
            .collect();
        let sites: Vec<(FileId, Vec<Site>)> =
            par_map(&files, self.jobs(), |&f| (f, self.registry_sites(f)));
        let mut table: HashMap<(usize, u32, &[String]), Vec<DefId>> = HashMap::new();
        let mut g = RegistryGraph::default();
        for (f, v) in &sites {
            let p = self.profile_index_of(*f);
            for s in v.iter().filter(|s| s.side == Side::Register) {
                if let Some(d) = s.def {
                    g.registrations += 1;
                    table.entry((p, s.registry, &s.keys)).or_default().push(d);
                }
            }
        }
        for defs in table.values_mut() {
            defs.sort();
            defs.dedup();
        }
        for (f, v) in &sites {
            let p = self.profile_index_of(*f);
            let mut out = Vec::new();
            for s in v.iter().filter(|s| s.side == Side::Call) {
                g.calls += 1;
                let Some(defs) = table.get(&(p, s.registry, s.keys.as_slice())) else {
                    continue;
                };
                g.linked += 1;
                out.extend(defs.iter().map(|&def| RegistryEdge {
                    ref_index: s.ref_index,
                    def,
                    registry: s.registry,
                }));
            }
            if !out.is_empty() {
                out.sort();
                out.dedup();
                g.edges.insert(*f, out);
            }
        }
        g
    }

    /// The registrations and calls of file `f` whose keys are all literals.
    fn registry_sites(&self, f: FileId) -> Vec<Site> {
        let profile = self.profile_of(f);
        let cfg = &profile.config;
        let scheme = profile.scheme.as_ref();
        let facts = &self.file(f).facts;
        // Which references name a registry function, before touching the tree.
        let mut hits: Vec<(usize, u32, Side)> = Vec::new();
        for (i, x) in facts.refs.iter().enumerate() {
            if x.kind == "pointer" {
                continue;
            }
            let (ns, name) = match &x.target {
                Target::Qualified(Some(q), n) => (q.as_str(), n.as_str()),
                Target::Bare(n) | Target::Qualified(None, n) => (facts.ref_scope(x).0, n.as_str()),
                _ => continue,
            };
            for (ri, reg) in profile.registries.iter().enumerate() {
                let side = if reg
                    .register
                    .iter()
                    .any(|r| r.matches(cfg, scheme, ns, name))
                {
                    Side::Register
                } else if reg.call.iter().any(|r| r.matches(cfg, scheme, ns, name)) {
                    Side::Call
                } else {
                    continue;
                };
                hits.push((i, ri as u32, side));
            }
        }
        if hits.is_empty() {
            return Vec::new();
        }
        let root = self.file(f).syntax();
        let res = self.resolution(f);
        let mut out = Vec::new();
        for (i, ri, side) in hits {
            let x = &facts.refs[i];
            let Some(args) = call_args(&root, x.range) else {
                continue;
            };
            let reg = &profile.registries[ri as usize];
            let keys: Option<Vec<String>> = reg
                .key_args
                .iter()
                .map(|&k| args.get(k).and_then(|e| literal_key(scheme, e)))
                .collect();
            let Some(keys) = keys else { continue };
            let def = match side {
                Side::Call => None,
                Side::Register => {
                    let Some(arg) = args.get(reg.fn_arg) else {
                        continue;
                    };
                    let range = arg.syntax().text_range();
                    let d = facts
                        .refs
                        .iter()
                        .position(|r| r.kind == "pointer" && range.contains_range(r.range))
                        .and_then(|j| res.refs[j].def);
                    match d {
                        Some(d) => Some(d),
                        None => continue,
                    }
                }
            };
            out.push(Site {
                ref_index: i as u32,
                registry: ri,
                side,
                keys,
                def,
            });
        }
        out
    }
}

/// The arguments of the call whose callee name is at `name`.
fn call_args(root: &gsc_syntax::SyntaxNode, name: TextRange) -> Option<Vec<Expr>> {
    let start = match root.covering_element(name) {
        gsc_syntax::NodeOrToken::Node(n) => n,
        gsc_syntax::NodeOrToken::Token(t) => t.parent()?,
    };
    let call = start.ancestors().find_map(|n| {
        let c = CallExpr::cast(n)?;
        c.callee()
            .is_some_and(|e| e.syntax().text_range().contains_range(name))
            .then_some(c)
    })?;
    Some(call.arg_list()?.exprs().collect())
}
