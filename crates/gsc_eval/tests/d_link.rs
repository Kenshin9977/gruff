//! Task D: call resolution (`Linker::resolve_call`, pointers, `find_function`) on hand-written
//! fixtures across files and namespaces.

mod common;

use gsc_eval::link::function_candidates;
use gsc_eval::value::FuncRef;
use gsc_eval::{find_function, Linker};
use gsc_sema::{DefId, Workspace};

const A: &str = r"#using scripts\b;
#namespace alpha;

function main()
{
    helper();
    beta::shared();
    local_secret();
    only_in_c();
}

function helper()
{
    return 1;
}

function private local_secret()
{
}
";

const B: &str = "#namespace beta;

function shared()
{
    hidden();
}

function private hidden()
{
}

function helper()
{
    return 2;
}
";

const C: &str = "#namespace gamma;

function only_in_c()
{
}
";

const D: &str = "#namespace one;

function f1()
{
    g();
}

function g()
{
}

#namespace two;

function f2()
{
    g();
}

function g()
{
}
";

fn ws() -> Workspace {
    common::fixture(
        &[
            ("scripts/a.gsc", A),
            ("scripts/b.gsc", B),
            ("scripts/c.gsc", C),
            ("scripts/d.gsc", D),
        ],
        "t7",
    )
    .0
}

fn qualified(ws: &Workspace, d: Option<DefId>) -> Option<String> {
    d.map(|d| ws.def(d).qualified())
}

#[test]
fn bare_call_in_the_namespace() {
    let ws = ws();
    let l = Linker::new(&ws);
    let main = common::def(&ws, "alpha::main");
    assert_eq!(
        qualified(&ws, l.resolve_call(main, None, "helper")).as_deref(),
        Some("alpha::helper")
    );
    // Identifier case does not matter in T7.
    assert_eq!(
        qualified(&ws, l.resolve_call(main, None, "HELPER")).as_deref(),
        Some("alpha::helper")
    );
}

#[test]
fn qualified_call_and_using() {
    let ws = ws();
    let l = Linker::new(&ws);
    let main = common::def(&ws, "alpha::main");
    assert_eq!(
        qualified(&ws, l.resolve_call(main, Some("beta"), "shared")).as_deref(),
        Some("beta::shared")
    );
    assert_eq!(
        qualified(&ws, l.resolve_call(main, Some("BETA"), "helper")).as_deref(),
        Some("beta::helper")
    );
}

#[test]
fn private_functions_are_file_local() {
    let ws = ws();
    let l = Linker::new(&ws);
    let main = common::def(&ws, "alpha::main");
    let shared = common::def(&ws, "beta::shared");
    // Its own file reaches it.
    assert_eq!(
        qualified(&ws, l.resolve_call(main, None, "local_secret")).as_deref(),
        Some("alpha::local_secret")
    );
    assert_eq!(
        qualified(&ws, l.resolve_call(shared, None, "hidden")).as_deref(),
        Some("beta::hidden")
    );
    // Another file does not, even qualified, and the fallback does not either.
    assert_eq!(l.resolve_call(main, Some("beta"), "hidden"), None);
    assert_eq!(l.resolve_call(main, None, "hidden"), None);
}

#[test]
fn namespace_switch_mid_file() {
    // A bare call stays in its namespace only under T7's namespace resolution; the superset
    // dialect used without gruff-data resolves file-first and finds the first `g`.
    if common::profiles_dir().is_none() {
        eprintln!("gruff-data not found; skipping");
        return;
    }
    let ws = ws();
    let l = Linker::new(&ws);
    let f1 = common::def(&ws, "one::f1");
    let f2 = common::def(&ws, "two::f2");
    assert_eq!(
        qualified(&ws, l.resolve_call(f1, None, "g")).as_deref(),
        Some("one::g")
    );
    assert_eq!(
        qualified(&ws, l.resolve_call(f2, None, "g")).as_deref(),
        Some("two::g")
    );
}

#[test]
fn fallback_finds_a_function_of_another_namespace() {
    // T7 never reaches another namespace with a bare call; the simulator still runs the only
    // function of that name rather than giving up.
    let ws = ws();
    let l = Linker::new(&ws);
    let main = common::def(&ws, "alpha::main");
    assert_eq!(
        qualified(&ws, l.resolve_call(main, None, "only_in_c")).as_deref(),
        Some("gamma::only_in_c")
    );
    assert_eq!(l.resolve_call(main, None, "no_such_function"), None);
    // `::name` is the same file only.
    assert_eq!(l.resolve_call(main, Some(""), "only_in_c"), None);
    assert_eq!(
        qualified(&ws, l.resolve_call(main, Some(""), "helper")).as_deref(),
        Some("alpha::helper")
    );
}

#[test]
fn builtins_are_not_script_calls() {
    let ws = ws();
    if ws.profile_of(ws.files().next().unwrap()).builtins.is_none() {
        eprintln!("no catalogue (gruff-data missing): skipped");
        return;
    }
    let l = Linker::new(&ws);
    let main = common::def(&ws, "alpha::main");
    assert_eq!(l.resolve_call(main, None, "getdvarint"), None);
    assert_eq!(l.resolve_call(main, None, "randomint"), None);
}

#[test]
fn function_pointers() {
    let ws = ws();
    let l = Linker::new(&ws);
    let main = common::def(&ws, "alpha::main");
    match l.func_ref(main, None, "helper") {
        FuncRef::Script { def, name } => {
            assert_eq!(&*name, "alpha::helper");
            assert_eq!(def, common::def(&ws, "alpha::helper"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        l.func_ref(main, None, "randomint"),
        FuncRef::Builtin("randomint".into())
    );
    let u = l.func_ref(main, Some("nowhere"), "nothing");
    assert!(matches!(u, FuncRef::Unresolved { .. }), "{u:?}");
    assert_eq!(l.resolve_func_ref(main, &u), None);
    // An unresolved pointer is retried from the caller.
    let later = FuncRef::Unresolved {
        ns: Some("beta".into()),
        name: "shared".into(),
    };
    assert_eq!(
        qualified(&ws, l.resolve_func_ref(main, &later)).as_deref(),
        Some("beta::shared")
    );
}

#[test]
fn find_function_by_name_and_file() {
    let ws = ws();
    let main = common::def(&ws, "alpha::main");
    assert_eq!(find_function(&ws, "main", None), Ok(main));
    assert_eq!(find_function(&ws, "alpha::main()", None), Ok(main));
    assert_eq!(find_function(&ws, "Alpha::Main", None), Ok(main));
    assert_eq!(function_candidates(&ws, "helper").len(), 2);
    assert_eq!(
        find_function(&ws, "helper", Some("b.gsc")),
        Ok(common::def(&ws, "beta::helper"))
    );
    assert_eq!(
        find_function(&ws, "helper", Some(r"scripts\a.gsc")),
        Ok(common::def(&ws, "alpha::helper"))
    );
    assert_eq!(
        find_function(&ws, "beta::helper", None),
        Ok(common::def(&ws, "beta::helper"))
    );
    let e = find_function(&ws, "helper", Some("zzz.gsc")).unwrap_err();
    assert!(
        e.contains("scripts/a.gsc") && e.contains("scripts/b.gsc"),
        "{e}"
    );
    // A partial file name is not a path suffix.
    assert!(find_function(&ws, "helper", Some("a.gs")).is_err());
    assert!(find_function(&ws, "nothing_here", None).is_err());
}

const IW_UTIL: &str = "foo()
{
    return 1;
}
";

const IW_MAIN: &str = r"#include maps\mp\_utility;

main()
{
    foo();
    maps\mp\_utility::foo();
}
";

#[test]
fn include_games_resolve_through_includes_and_paths() {
    let (ws, _) = common::fixture(
        &[
            ("maps/mp/_utility.gsc", IW_UTIL),
            ("maps/mp/main.gsc", IW_MAIN),
        ],
        "iw5",
    );
    let l = Linker::new(&ws);
    let main = common::def(&ws, "main");
    let foo = common::def(&ws, "foo");
    assert_eq!(l.resolve_call(main, None, "foo"), Some(foo));
    assert_eq!(
        l.resolve_call(main, Some(r"maps\mp\_utility"), "foo"),
        Some(foo)
    );
}

#[test]
fn function_cache_keeps_errors_and_results() {
    let ws = ws();
    let mut l = Linker::new(&ws);
    let main = common::def(&ws, "alpha::main");
    let first = l.function(main).map(|f| f.code.len());
    let second = l.function(main).map(|f| f.code.len());
    assert_eq!(first, second);
}
