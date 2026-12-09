//! End to end on hand-written fixtures (never game scripts, CONTRIBUTING.md): JSON request ->
//! lowering, linking, builtins, VM -> `to_text`, for the kinds of questions the tools answer
//! (fill times, costs, events, random picks, unknown branches, calls across files).

mod common;

use gsc_eval::{find_function, Outcome, SimReport, SimRequest, Value};
use serde_json::json;

fn sim(files: &[(&str, &str)], game: &str, name: &str, req: serde_json::Value) -> SimReport {
    let (ws, _) = common::fixture(files, game);
    let def = find_function(&ws, name, None).unwrap();
    let req = SimRequest::from_json(&ws, def, &req).unwrap();
    gsc_eval::simulate(&ws, &req)
}

fn text(files: &[(&str, &str)], game: &str, name: &str, req: serde_json::Value) -> String {
    let (ws, _) = common::fixture(files, game);
    let def = find_function(&ws, name, None).unwrap();
    let req = SimRequest::from_json(&ws, def, &req).unwrap();
    gsc_eval::simulate(&ws, &req).to_text_in(&ws)
}

fn returned(r: &SimReport) -> f64 {
    match &r.outcome {
        Outcome::Returned(v) => v.as_f64().unwrap_or_else(|| panic!("{:?}", r.outcome)),
        o => panic!("not returned: {o:?}\n{}", r.to_text()),
    }
}

const FILL: &str = "#namespace fill;

function fill_pouch()
{
    step = 0.1;
    total = 0;
    while ( total < 50 )
    {
        if ( self.in_zone )
        {
            n = 0;
            foreach ( p in level.players )
            {
                if ( p.in_zone )
                {
                    n++;
                }
            }
            total += 0.075 + 0.025 * n;
        }
        wait step;
    }
    return gettime() / 1000;
}
";

#[test]
fn fill_loop_time_depends_on_players_in_zone() {
    let files = [("scripts/fill.gsc", FILL)];
    let one = json!({
        "players": [{ "in_zone": 1 }, { "in_zone": 0 }],
        "self": "players[0]",
    });
    let r = sim(&files, "t7", "fill_pouch", one);
    let t = returned(&r);
    assert!((t - 50.0).abs() <= 0.1 + 1e-9, "{t}\n{}", r.to_text());
    let two = json!({
        "players": [{ "in_zone": 1 }, { "in_zone": 1 }],
        "self": "players[0]",
    });
    let r = sim(&files, "t7", "fill_pouch", two);
    let t = returned(&r);
    assert!((t - 40.0).abs() <= 0.1 + 1e-9, "{t}\n{}", r.to_text());
    let txt = r.to_text();
    assert!(txt.contains("total written "), "{txt}");
}

#[test]
fn fill_loop_without_inputs_says_what_is_missing() {
    let t = text(&[("scripts/fill.gsc", FILL)], "t7", "fill_pouch", json!({}));
    assert!(t.contains("outcome: stopped at scripts/fill.gsc:9"), "{t}");
    assert!(
        t.contains("hint: give self.in_zone (\"inputs\": {\"self.in_zone\": ...})"),
        "{t}"
    );
}

#[test]
fn fill_loop_constants_and_timing() {
    let (ws, _) = common::fixture(&[("scripts/fill.gsc", FILL)], "t7");
    let def = find_function(&ws, "fill_pouch", None).unwrap();
    let t = gsc_eval::constants(&ws, def).to_text();
    assert!(t.contains("5: step = 0.1"), "{t}");
    assert!(t.contains("10 passes per second"), "{t}");
    // A 0.15 s frame: `wait 0.1` rounds up to one frame.
    let t = gsc_eval::constants_with_frame(&ws, def, 0.15).to_text();
    assert!(t.contains("one pass lasts 0.15 s"), "{t}");
}

const COST: &str = "#namespace shop;

function perk_cost( perks )
{
    cost = 2500 + perks.size * 500;
    return cost;
}
";

#[test]
fn cost_formula_over_an_array_size() {
    let files = [("scripts/shop.gsc", COST)];
    for (n, want) in [(0, 2500.0), (1, 3000.0), (2, 3500.0), (3, 4000.0)] {
        let perks: Vec<String> = (0..n).map(|i| format!("perk{i}")).collect();
        let r = sim(&files, "t7", "perk_cost", json!({ "args": [perks] }));
        assert_eq!(returned(&r), want, "{}", r.to_text());
    }
}

const EVENTS: &str = "#namespace ev;

function waiter()
{
    level waittill( \"go\", amount );
    level.got = amount;
}

function main()
{
    level thread waiter();
    wait 1;
    level notify( \"go\", 42 );
    return level.got;
}

function guarded()
{
    level endon( \"stop\" );
    for ( ;; )
    {
        level.ticks = gettime();
        wait 0.5;
    }
}

function stopper()
{
    level thread guarded();
    wait 2;
    level notify( \"stop\" );
    wait 1;
    return level.ticks;
}
";

#[test]
fn thread_notify_waittill() {
    let files = [("scripts/ev.gsc", EVENTS)];
    let r = sim(&files, "t7", "main", json!({}));
    assert_eq!(returned(&r), 42.0, "{}", r.to_text());
    assert_eq!(r.time_s, 1.0);
    let r = sim(&files, "t7", "stopper", json!({}));
    assert_eq!(returned(&r), 1500.0, "{}", r.to_text());
    assert_eq!(r.time_s, 3.0);
}

const RANDOM: &str = "#namespace rnd;

function pick()
{
    level.chosen = randomint( 3 );
    return level.chosen;
}
";

#[test]
fn randomint_range_then_monte_carlo() {
    let files = [("scripts/rnd.gsc", RANDOM)];
    let t = text(&files, "t7", "pick", json!({}));
    assert!(t.contains("0 .. 2"), "{t}");
    let r = sim(&files, "t7", "pick", json!({ "runs": 300 }));
    let mc = r.monte_carlo.as_ref().expect("monte carlo");
    let (_, s) = mc
        .watched
        .iter()
        .find(|(k, _)| k == "level.chosen")
        .expect("level.chosen watched");
    assert_eq!((s.min, s.max), (0.0, 2.0), "{}", r.to_text());
}

const BRANCH: &str = "#namespace br;

function gated()
{
    if ( level.power_on )
    {
        return 1;
    }
    return 2;
}

function crash()
{
    x = 1;
    y = x / 0;
    return y;
}
";

#[test]
fn unknown_branch_stops_and_assume_continues() {
    let files = [("scripts/br.gsc", BRANCH)];
    let t = text(&files, "t7", "gated", json!({}));
    assert!(t.contains("outcome: stopped at scripts/br.gsc:5"), "{t}");
    assert!(t.contains("level.power_on"), "{t}");
    let r = sim(&files, "t7", "gated", json!({ "assume": { "5": false } }));
    assert_eq!(returned(&r), 2.0);
    let r = sim(
        &files,
        "t7",
        "gated",
        json!({ "inputs": { "level.power_on": 1 } }),
    );
    assert_eq!(returned(&r), 1.0);
}

#[test]
fn script_error_stops_the_thread() {
    let r = sim(&[("scripts/br.gsc", BRANCH)], "t7", "crash", json!({}));
    match &r.outcome {
        Outcome::Stopped { reason, line, .. } => {
            assert!(reason.starts_with("script error: "), "{reason}");
            assert_eq!(*line, 15);
        }
        o => panic!("{o:?}"),
    }
}

const T7_MAIN: &str = "#using scripts\\shared\\util_shared;

#namespace main_ns;

function main()
{
    a = util::double( 3 );
    b = helper();
    f = &util::double;
    c = [[ f ]]( 5 );
    self mark();
    return a + b + c;
}

function helper()
{
    return ::other() + 1;
}

function other()
{
    return 100;
}

function mark()
{
    set_mark();
}

function set_mark()
{
    self.mark = 7;
}
";

const T7_UTIL: &str = "#namespace util;

function double( x )
{
    return x * 2;
}
";

#[test]
fn calls_across_files_and_namespaces() {
    let files = [
        ("scripts/main.gsc", T7_MAIN),
        ("scripts/shared/util_shared.gsc", T7_UTIL),
    ];
    let r = sim(&files, "t7", "main_ns::main", json!({ "self": {} }));
    assert_eq!(returned(&r), 6.0 + 101.0 + 10.0, "{}", r.to_text());
    // `set_mark()` without a receiver runs on the caller's self.
    assert!(
        r.trace
            .iter()
            .any(|t| t.target == "self.mark" && t.value.as_f64() == Some(7.0)),
        "{}",
        r.to_text()
    );
    assert!(r.unknowns.is_empty(), "{:?}", r.unknowns);
}

const IW_MAIN: &str = "#include maps\\mp\\_utility;

main()
{
    a = maps\\mp\\_utility::triple( 2 );
    b = triple( 3 );
    c = ::local_one();
    return a + b + c;
}

local_one()
{
    return 1;
}
";

const IW_UTIL: &str = "triple( x )
{
    return x * 3;
}
";

#[test]
fn iw_path_qualified_and_included_calls() {
    let files = [
        ("maps/mp/main.gsc", IW_MAIN),
        ("maps/mp/_utility.gsc", IW_UTIL),
    ];
    let r = sim(&files, "iw5", "main", json!({}));
    assert_eq!(returned(&r), 6.0 + 9.0 + 1.0, "{}", r.to_text());
}

#[test]
fn monte_carlo_runs_do_not_share_input_objects() {
    const SRC: &str = "#namespace mc;

function bump()
{
    self.count += 1;
    return self.count;
}
";
    let r = sim(
        &[("scripts/mc.gsc", SRC)],
        "t7",
        "bump",
        json!({ "self": { "count": 0 }, "runs": 5 }),
    );
    let mc = r.monte_carlo.as_ref().unwrap();
    let (_, s) = mc.watched.iter().find(|(k, _)| k == "return").unwrap();
    assert_eq!((s.min, s.max), (1.0, 1.0), "{}", r.to_text());
    assert!(matches!(r.outcome, Outcome::Returned(Value::Int(1))));
}

const PICKER: &str = "#namespace pick;

function on_round( params )
{
    if ( is_special( params.round ) )
    {
        return;
    }
    show_progress( params.round );
    order = arrayrandomize( level.boxes );
    foreach ( box in order )
    {
        if ( box.active )
        {
            continue;
        }
        if ( arraycontains( level.blocked, box.id ) )
        {
            continue;
        }
        box activate();
        break;
    }
}

function is_special( n )
{
    if ( level.special_rounds[ n ] )
    {
        return 1;
    }
    return 0;
}

function show_progress( n )
{
    if ( level.ui.ready )
    {
        level.ui.value = n;
    }
}

function activate()
{
    self.active = 1;
    self thread hum();
}

function hum()
{
    for ( ;; )
    {
        wait 1;
        if ( level.hum_volume > 0 )
        {
            level.hums++;
        }
    }
}
";

fn boxes() -> serde_json::Value {
    json!([
        { "id": 0, "active": 0 },
        { "id": 1, "active": 0 },
        { "id": 2, "active": 1 },
        { "id": 3, "active": 0 },
    ])
}

#[test]
fn stop_inside_a_callee_names_the_call_to_skip() {
    let files = [("scripts/pick.gsc", PICKER)];
    let t = text(
        &files,
        "t7",
        "on_round",
        json!({ "args": [{ "round": 5 }] }),
    );
    assert!(t.contains("outcome: stopped at scripts/pick.gsc:28"), "{t}");
    assert!(
        t.contains("stopped inside pick::is_special, called at line 5"),
        "{t}"
    );
    assert!(t.contains("\"skip\": {\"pick::is_special\": "), "{t}");
}

#[test]
fn skip_with_and_without_a_value() {
    let files = [("scripts/pick.gsc", PICKER)];
    // A list: the call gives unknown, so the `if` on it stops.
    let t = text(
        &files,
        "t7",
        "on_round",
        json!({ "args": [{ "round": 5 }], "skip": ["is_special"] }),
    );
    assert!(t.contains("skipped call pick::is_special"), "{t}");
    assert!(t.contains("outcome: stopped at scripts/pick.gsc:5"), "{t}");
    // An object: the call gives that value; the side call is skipped as a statement.
    let r = sim(
        &files,
        "t7",
        "on_round",
        json!({
            "args": [{ "round": 5 }],
            "skip": { "pick::is_special": 0, "show_progress": null },
            "inputs": { "level.boxes": boxes(), "level.blocked": [3], "level.hum_volume": 1 },
            "seed": 4,
            "max_time_s": 5,
        }),
    );
    assert!(matches!(r.outcome, Outcome::Returned(_)), "{}", r.to_text());
    let t = r.to_text();
    assert!(
        t.contains("skipped 1 call(s) to pick::show_progress"),
        "{t}"
    );
    // The entry returned at once; the thread it started hums on into the time limit.
    assert_eq!(r.time_s, 0.0, "{t}");
    assert!(
        t.contains("the entry function returned at 0 s; threads it started ran on"),
        "{t}"
    );
    // Writes into input objects are traced under their input path.
    assert!(
        t.contains("level.boxes[0].active = 1") || t.contains("level.boxes[1].active = 1"),
        "{t}"
    );
}

#[test]
fn threads_stopping_alike_make_one_note() {
    const SRC: &str = "#namespace many;

function main()
{
    for ( i = 0; i < 5; i++ )
    {
        level thread worker();
    }
    return 1;
}

function worker()
{
    if ( level.go )
    {
        level.done = 1;
    }
}
";
    let t = text(&[("scripts/many.gsc", SRC)], "t7", "main", json!({}));
    assert!(t.contains("outcome: returned 1"), "{t}");
    assert!(
        t.contains("5 threads (thread 1 ...) stopped at scripts/many.gsc:14: condition unknown"),
        "{t}"
    );
}

#[test]
fn monte_carlo_over_a_random_order() {
    let files = [("scripts/pick.gsc", PICKER)];
    let req = json!({
        "args": [{ "round": 5 }],
        "skip": { "pick::is_special": 0, "show_progress": null },
        "inputs": { "level.boxes": boxes(), "level.blocked": [3], "level.hum_volume": 0 },
        "runs": 200,
        "max_time_s": 2,
    });
    let r = sim(&files, "t7", "on_round", req.clone());
    let mc = r.monte_carlo.as_ref().unwrap();
    let count = |k: &str| {
        mc.watched
            .iter()
            .find(|(n, _)| n == k)
            .map_or(0, |(_, s)| s.n)
    };
    let (a, b) = (
        count("level.boxes[0].active"),
        count("level.boxes[1].active"),
    );
    // Box 2 is active and box 3 blocked: boxes 0 and 1 share the runs.
    assert_eq!(a + b, 200, "{}", r.to_text());
    assert!(a > 60 && b > 60, "{a} {b}");
    assert_eq!(count("level.boxes[3].active"), 0);
    let t = r.to_text();
    assert!(t.contains(" of 200 runs)"), "{t}");
    // Without a seed the order is unknown, and says how to get one.
    let t = text(
        &files,
        "t7",
        "on_round",
        json!({
            "args": [{ "round": 5 }],
            "skip": { "pick::is_special": 0, "show_progress": null },
            "inputs": { "level.boxes": boxes(), "level.blocked": [] },
        }),
    );
    assert!(t.contains("the order is random (give a seed"), "{t}");
}
