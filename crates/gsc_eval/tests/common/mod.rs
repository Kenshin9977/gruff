//! Test helpers: a workspace built in memory from hand-written fixture text (never game
//! scripts, see CONTRIBUTING.md), read with a game's profile from gruff-data when available.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use gsc_sema::{Catalogue, DefId, FileId, Profile, Root, Workspace};
use gsc_syntax::Dialect;

/// `$GRUFF_DATA` or `$GSC_DATA`, else a `gruff-data` (or `gsc-data`) folder next to the
/// repository.
pub fn data_root() -> PathBuf {
    if let Some(d) = ["GRUFF_DATA", "GSC_DATA"]
        .iter()
        .find_map(|v| std::env::var_os(v).filter(|d| !d.is_empty()))
    {
        return PathBuf::from(d);
    }
    let up = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    ["gruff-data", "gsc-data"]
        .iter()
        .map(|n| up.join(n))
        .find(|d| d.is_dir())
        .unwrap_or_else(|| up.join("gruff-data"))
}

pub fn profiles_dir() -> Option<PathBuf> {
    Some(data_root().join("profiles")).filter(|d| d.is_dir())
}

/// The profile of `game` (`"t7"`, `"iw5"`...) with its builtin catalogue, from gruff-data; the
/// superset dialect without catalogue when gruff-data is not found (tests still run).
pub fn profile(game: &str) -> Profile {
    let Some(dir) = profiles_dir() else {
        eprintln!("gruff-data not found; using the superset dialect for {game}");
        return Profile::new(Dialect::superset(), None, None);
    };
    let dialect = Dialect::find(&dir, game).unwrap_or_else(|e| panic!("profile {game}: {e:?}"));
    let builtins = gsc_sema::data::catalogue_file(&dir, &dialect.id, Some(game))
        .map(|p| Catalogue::load(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())));
    Profile::new(dialect, builtins, None)
}

/// A workspace of `files` (relative path, text) read as `game`. Returns the file ids in order.
pub fn fixture(files: &[(&str, &str)], game: &str) -> (Workspace, Vec<FileId>) {
    let mut ws = Workspace::new(profile(game)).with_jobs(1);
    let root = ws.add_root(Root::new("fixture"));
    let ids = files
        .iter()
        .map(|(rel, text)| {
            let path = Path::new("fixture").join(rel);
            ws.add_file(root, path, rel, text)
        })
        .collect();
    (ws, ids)
}

/// The definition of function `name` (`name` or `ns::name`, identifier case); panics when
/// missing, the first one when several.
pub fn def(ws: &Workspace, name: &str) -> DefId {
    let (ns, short) = match name.split_once("::") {
        Some((ns, n)) => (Some(ns), n),
        None => (None, name),
    };
    ws.callables_named(short)
        .iter()
        .copied()
        .find(|&d| ns.is_none_or(|ns| ws.def(d).ns.eq_ignore_ascii_case(ns)))
        .unwrap_or_else(|| panic!("no function {name} in the fixture"))
}
