//! Callback registries (`[[registry]]`): a call by literal keys reaches the functions registered
//! under the same keys, in the call hierarchy and go-to-definition, by name or by hash.
//! Hand-written fixtures with made-up names, no game code.

use gsc_hash::{Game, Role, Scheme};
use gsc_sema::{
    BareCall, Callee, Config, DefId, FileId, Profile, Registry, Resolution, Root, Workspace,
};
use gsc_syntax::{Dialect, TextSize};

fn registry(register: &str, call: &str) -> Registry {
    Registry::new(&[register.to_owned()], &[call.to_owned()], vec![0, 1], 2).unwrap()
}

fn ws(profile: Profile, files: &[(&str, &str)]) -> (Workspace, Vec<FileId>) {
    let mut ws = Workspace::new(profile).with_jobs(1);
    let root = ws.add_root(Root::new("."));
    let ids = files
        .iter()
        .map(|(path, text)| ws.add_file(root, path.into(), path, text))
        .collect();
    (ws, ids)
}

fn t7(registries: Vec<Registry>) -> Profile {
    Profile::new(Dialect::superset(), None, None)
        .with_config(Config::names(
            Resolution::Namespace,
            BareCall::NamespaceFirst,
            true,
        ))
        .with_registries(registries)
}

fn def(ws: &Workspace, qualified: &str) -> DefId {
    ws.all_defs()
        .find(|&d| ws.def(d).qualified() == qualified)
        .unwrap_or_else(|| panic!("no {qualified}"))
}

fn at(ws: &Workspace, f: FileId, needle: &str) -> TextSize {
    TextSize::from(ws.file(f).text().find(needle).unwrap() as u32)
}

const REGISTER: &str = "#namespace doors;
function autoexec init()
{
    cb::register( \"doors\", \"open\", &on_open );
    cb::register( \"doors\", \"open\", &on_open_too );
    cb::register( \"doors\", \"close\", &on_close );
    cb::register( level.group, \"open\", &on_dynamic );
    cb::register( \"doors\", \"lock\", level.func );
}
function on_open() {}
function on_open_too() {}
function on_close() {}
function on_dynamic() {}
";

const CALL: &str = "#namespace player;
function use_door()
{
    level cb::invoke( \"doors\", \"open\" );
    cb::invoke( \"doors\", self.key );
    cb::invoke( \"doors\", \"lock\" );
    cb::other( \"doors\", \"close\" );
}
";

#[test]
fn literal_keys_link_calls_to_registered_functions() {
    let (ws, ids) = ws(
        t7(vec![registry("cb::register", "cb::invoke")]),
        &[("doors.gsc", REGISTER), ("player.gsc", CALL)],
    );
    let g = ws.registry_graph();
    // `level.group` and `level.func` are not registrations; `self.key` is not a call.
    assert_eq!((g.registrations, g.calls, g.linked), (3, 2, 1));
    let use_door = def(&ws, "player::use_door");
    let open = def(&ws, "doors::on_open");
    let too = def(&ws, "doors::on_open_too");
    let edges = ws.registry_edges(ids[1]);
    assert_eq!(
        edges.iter().map(|e| e.def).collect::<Vec<_>>(),
        vec![open, too]
    );

    // Go-to-definition at the call: the registered functions (the registry itself is not in
    // the workspace, as in a decompiled corpus).
    let off = at(&ws, ids[1], "invoke( \"doors\", \"open\"");
    assert_eq!(ws.registry_targets_at(ids[1], off), vec![open, too]);
    let nav: Vec<String> = ws
        .definition(ids[1], off)
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(nav, ["on_open", "on_open_too"]);
    assert!(ws
        .registry_targets_at(ids[1], at(&ws, ids[1], "invoke( \"doors\", self"))
        .is_empty());

    // The call hierarchy, marked as going through the registry.
    // `init` takes a pointer to it; `use_door` calls it through the registry.
    let incoming = ws.incoming_calls(open);
    let from: Vec<(Option<DefId>, bool)> = incoming.iter().map(|c| (c.from, c.registry)).collect();
    assert_eq!(
        from,
        [
            (Some(def(&ws, "doors::init")), false),
            (Some(use_door), true)
        ]
    );
    let outgoing = ws.outgoing_calls(use_door);
    let reg: Vec<&Callee> = outgoing
        .iter()
        .filter(|c| c.registry)
        .map(|c| &c.to)
        .collect();
    assert_eq!(reg, [&Callee::Def(open), &Callee::Def(too)]);
    assert!(ws
        .incoming_calls(def(&ws, "doors::on_close"))
        .iter()
        .all(|c| !c.registry));
    // The `&f` of the registration stays an ordinary reference.
    assert!(ws
        .incoming_calls(def(&ws, "doors::on_dynamic"))
        .iter()
        .all(|c| !c.registry));
}

#[test]
fn edits_and_the_absence_of_a_declaration() {
    let (mut ws, ids) = ws(
        t7(vec![registry("cb::register", "cb::invoke")]),
        &[("doors.gsc", REGISTER), ("player.gsc", CALL)],
    );
    assert_eq!(ws.registry_edges(ids[1]).len(), 2);
    ws.set_text(ids[1], &CALL.replace("\"open\" )", "\"close\" )"));
    let edges = ws.registry_edges(ids[1]);
    assert_eq!(
        edges.iter().map(|e| e.def).collect::<Vec<_>>(),
        vec![def(&ws, "doors::on_close")]
    );

    let (ws, ids) = ws_plain();
    assert!(!ws.has_registries());
    assert!(ws.registry_edges(ids[1]).is_empty());
    assert!(ws
        .incoming_calls(def(&ws, "doors::on_open"))
        .iter()
        .all(|c| !c.registry));
}

fn ws_plain() -> (Workspace, Vec<FileId>) {
    ws(
        t7(Vec::new()),
        &[("doors.gsc", REGISTER), ("player.gsc", CALL)],
    )
}

/// A bare call in the registry's namespace, a call through a hashed name, and a key written in
/// clear in one file and by hash in another are the same.
#[test]
fn names_and_keys_meet_through_hashes() {
    let s = Scheme::for_game(Game::T8).unwrap();
    let hex = |role, name: &str| format!("{:x}", s.key(role, name).unwrap());
    let profile = t7(vec![registry("cb::register", "cb::invoke")]).with_scheme(Some(s));
    let lib = "#namespace cb;
function init()
{
    register( #\"doors\", #\"open\", &on_open_local );
}
function on_open_local() {}
";
    let call = format!(
        "#namespace player;
function use_door()
{{
    namespace_{}::function_{}( #\"hash_{}\", #\"open\" );
}}
",
        hex(Role::Namespace, "cb"),
        hex(Role::Function, "invoke"),
        hex(Role::String, "doors"),
    );
    let (ws, ids) = ws(profile, &[("cb.gsc", lib), ("player.gsc", &call)]);
    let edges = ws.registry_edges(ids[1]);
    assert_eq!(
        edges.iter().map(|e| e.def).collect::<Vec<_>>(),
        vec![def(&ws, "cb::on_open_local")]
    );
}

#[test]
fn literal_keys() {
    use gsc_sema::registry::literal_key;
    use gsc_syntax::ast::{AstNode, Expr};
    let s = Scheme::for_game(Game::T8).unwrap();
    let key = |text: &str, scheme: Option<&Scheme>| {
        let src = format!("function f() {{ x = {text}; }}");
        let root = gsc_syntax::parse(&src, &Dialect::superset()).syntax();
        let e = root
            .descendants()
            .filter_map(Expr::cast)
            .find(|e| e.syntax().text() == text)
            .unwrap();
        literal_key(scheme, &e)
    };
    let hashed = format!("#\"hash_{:x}\"", s.key(Role::String, "doors").unwrap());
    assert_eq!(key("#\"doors\"", Some(&s)), key(&hashed, Some(&s)));
    assert_ne!(key("#\"doors\"", None), key(&hashed, None));
    assert_ne!(key("\"doors\"", Some(&s)), key("#\"doors\"", Some(&s)));
    assert_eq!(key("( 3 )", None), Some("3".to_owned()));
    assert_eq!(key("level.key", None), None);
    assert_eq!(key("\"a\" + b", None), None);
}
