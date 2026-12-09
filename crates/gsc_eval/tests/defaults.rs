//! Defaults mode (`"defaults": true`): guesses instead of stops, each an assumption in the
//! report; and `sim_interest`. Hand-written fixtures only.

mod common;

use gsc_eval::{
    find_function, sim_interest, AssumptionKind, Outcome, SimReport, SimRequest, Value,
};
use serde_json::json;

const FIXTURE: &str = "#namespace dm;

function reads_level()
{
    n = 0;
    for ( i = 0; i < 3; i++ )
    {
        if ( isdefined( level.mode ) )
        {
            n += 10;
        }
        n += 1;
    }
    return n;
}

function reads_deeper()
{
    if ( isdefined( level.quest.stage ) )
    {
        return 1;
    }
    return level.quest.stage;
}

function writes_deeper()
{
    level.quest.total = 0;
    while ( level.quest.total < 5 )
    {
        level.quest.total += 2.5;
        wait 0.5;
    }
    level.deep.a.b = 7;
    return level.quest.total;
}

function bad_helper()
{
    x = 1 / 0;
    return 4;
}

function calls_bad()
{
    v = bad_helper();
    level.after = 1;
    return v;
}

function by_dvar()
{
    n = 0;
    while ( getdvarint( \"scr_go\" ) )
    {
        n++;
        wait 1;
    }
    if ( getdvarint( \"scr_fast\" ) )
    {
        return 1;
    }
    return 2 + n;
}

function fill()
{
    total = 0;
    while ( total < 10 )
    {
        foreach ( p in level.players )
        {
            if ( p.in_zone )
            {
                total += 1;
            }
        }
        wait 0.1;
    }
    return total;
}

function helper_reads()
{
    return level.helper_value;
}

function entry_and_callee()
{
    a = helper_reads();
    b = level.entry_value;
    return 1;
}

function dull()
{
    return 1;
}

function lively()
{
    level.score = 0;
    for ( i = 0; i < 10; i++ )
    {
        if ( randomint( 100 ) < 30 )
        {
            level.score += 2.5 * i;
        }
        wait 0.05;
    }
}
";

fn sim(name: &str, req: serde_json::Value) -> (SimReport, String) {
    let (ws, _) = common::fixture(&[("scripts/dm.gsc", FIXTURE)], "t7");
    let def = find_function(&ws, name, None).unwrap();
    let req = SimRequest::from_json(&ws, def, &req).unwrap();
    let r = gsc_eval::simulate(&ws, &req);
    let t = r.to_text_in(&ws);
    assert!(t.len() < gsc_eval::api::TEXT_BUDGET + 200, "{t}");
    (r, t)
}

/// The returned value as displayed, or the outcome's debug text.
fn ret(r: &SimReport) -> String {
    match &r.outcome {
        Outcome::Returned(v) => gsc_eval::value::display(v),
        o => format!("{o:?}"),
    }
}

fn returned(r: &SimReport) -> Option<&Value> {
    match &r.outcome {
        Outcome::Returned(v) => Some(v),
        _ => None,
    }
}

#[test]
fn unset_level_field_reads_undefined_once_per_path() {
    let (r, t) = sim("reads_level", json!({ "defaults": true }));
    assert_eq!(ret(&r), "3", "{t}");
    assert_eq!(r.assumptions.len(), 1, "{t}");
    let a = &r.assumptions[0];
    assert_eq!(a.key, "level.mode");
    assert_eq!(a.uses, 3);
    assert_eq!(a.kind, AssumptionKind::Value);
    assert!(a.in_entry);
    assert!(
        t.contains("assumptions (change with inputs / assume / skip):\n  line 8: level.mode assumed undefined (not set by the simulated code; give it in inputs to change) (x3)"),
        "{t}"
    );
    assert!(
        t.contains("hint: most useful input to give next: \"inputs\": {\"level.mode\": ...}"),
        "{t}"
    );
    // Given, there is nothing to assume.
    let (r, t) = sim(
        "reads_level",
        json!({ "defaults": true, "inputs": { "level.mode": 1 } }),
    );
    assert_eq!(ret(&r), "33", "{t}");
    assert!(
        r.assumptions.is_empty() && !t.contains("assumptions"),
        "{t}"
    );
}

#[test]
fn strict_mode_is_unchanged() {
    let (r, t) = sim("reads_level", json!({}));
    assert!(matches!(r.outcome, Outcome::Stopped { line: 8, .. }), "{t}");
    assert!(r.assumptions.is_empty());
    let (r, _) = sim("reads_level", json!({ "defaults": false }));
    assert!(matches!(r.outcome, Outcome::Stopped { .. }));
    let (ws, _) = common::fixture(&[("scripts/dm.gsc", FIXTURE)], "t7");
    let def = find_function(&ws, "reads_level", None).unwrap();
    let e = SimRequest::from_json(&ws, def, &json!({ "defaults": "yes" })).unwrap_err();
    assert!(e.contains("defaults"), "{e}");
}

#[test]
fn field_of_undefined_reads_undefined() {
    let (r, t) = sim("reads_deeper", json!({ "defaults": true }));
    assert_eq!(ret(&r), "undefined", "{t}");
    let keys: Vec<&str> = r.assumptions.iter().map(|a| a.key.as_str()).collect();
    assert_eq!(keys, ["level.quest", "level.quest.stage"], "{t}");
    assert_eq!(r.assumptions[1].uses, 2);
    assert!(
        t.contains("level.quest.stage assumed undefined (level.quest is undefined; give it in inputs to change)"),
        "{t}"
    );
}

#[test]
fn writing_a_field_of_an_undefined_game_path_creates_the_struct() {
    let (r, t) = sim("writes_deeper", json!({ "defaults": true }));
    assert_eq!(ret(&r), "5", "{t}");
    assert!(t.contains("t=0.5 line 31: level.quest.total = 5"), "{t}");
    assert!((r.time_s - 1.0).abs() < 1e-9, "{t}");
    assert!(t.contains("level.deep.a.b = 7"), "{t}");
    let q = r
        .assumptions
        .iter()
        .find(|a| a.key == "level.quest")
        .unwrap();
    assert_eq!(q.kind, AssumptionKind::Struct);
    assert!(
        q.text.starts_with("assumed level.quest exists as a struct"),
        "{t}"
    );
    for k in ["level.deep", "level.deep.a"] {
        assert!(r.assumptions.iter().any(|a| a.key == k), "{k}: {t}");
    }
}

#[test]
fn a_call_that_stops_inside_is_abandoned() {
    let (r, t) = sim("calls_bad", json!({ "defaults": true }));
    let Some(Value::Unknown(u)) = returned(&r) else {
        panic!("{t}");
    };
    assert!(
        u.why
            .starts_with("call dm::bad_helper abandoned at scripts/dm.gsc:40: script error"),
        "{t}"
    );
    assert!(t.contains("level.after = 1"), "{t}");
    let a = &r.assumptions[0];
    assert_eq!(a.kind, AssumptionKind::Call);
    assert!(
        a.fix
            .starts_with("\"skip\": {\"dm::bad_helper\": <value it returns>}"),
        "{t}"
    );
    // The skip it suggests works; strict mode stops in the callee.
    let (r, t) = sim(
        "calls_bad",
        json!({ "defaults": true, "skip": { "dm::bad_helper": 4 } }),
    );
    assert_eq!(ret(&r), "4", "{t}");
    let (r, _) = sim("calls_bad", json!({}));
    assert!(matches!(r.outcome, Outcome::Stopped { line: 40, .. }));
}

#[test]
fn unknown_conditions_take_the_false_branch() {
    let (r, t) = sim("by_dvar", json!({ "defaults": true }));
    assert_eq!(ret(&r), "2", "{t}");
    assert_eq!(r.assumptions.len(), 2, "{t}");
    assert!(
        t.contains("line 54: condition unknown (builtin getdvarint(\"scr_go\"): dvar not given), took the false branch (left the loop); use assume to change"),
        "{t}"
    );
    assert!(
        t.contains("line 59: condition unknown (builtin getdvarint(\"scr_fast\"): dvar not given), took the false branch; use assume"),
        "{t}"
    );
    // A builtin's unknown names the input that gives it.
    assert!(
        t.contains("hint: most useful input to give next: \"dvars\": {\"scr_go\": ...}"),
        "{t}"
    );
    // `assume` still decides the branch.
    let (r, t) = sim(
        "by_dvar",
        json!({ "defaults": true, "assume": { "59": true } }),
    );
    assert_eq!(ret(&r), "1", "{t}");
}

#[test]
fn players_fill_and_the_hint_names_their_fields() {
    let (r, t) = sim("fill", json!({ "defaults": true, "max_time_s": 5 }));
    assert!(
        matches!(r.outcome, Outcome::Limit { .. }),
        "no player: never filled: {t}"
    );
    assert_eq!(r.assumptions[0].key, "level.players", "{t}");
    assert!(
        t.contains("hint: most useful input to give next: \"players\": [{\"in_zone\": ...}, ...]"),
        "{t}"
    );
    let (r, t) = sim(
        "fill",
        json!({ "defaults": true, "players": [{ "in_zone": 1 }, {}] }),
    );
    assert_eq!(ret(&r), "10", "{t}");
    assert!((r.time_s - 1.0).abs() < 1e-9, "{t}");
    assert!(
        t.contains("players[1].in_zone assumed undefined (not set by the simulated code; give it in \"players\" to change)"),
        "{t}"
    );
}

#[test]
fn the_entry_functions_assumptions_rank_first() {
    let (r, t) = sim("entry_and_callee", json!({ "defaults": true }));
    let keys: Vec<(&str, bool)> = r
        .assumptions
        .iter()
        .map(|a| (a.key.as_str(), a.in_entry))
        .collect();
    assert_eq!(
        keys,
        [("level.entry_value", true), ("level.helper_value", false)],
        "{t}"
    );
}

#[test]
fn interest_counts_what_makes_a_simulation_worth_it() {
    let (ws, _) = common::fixture(&[("scripts/dm.gsc", FIXTURE)], "t7");
    let dull = sim_interest(&ws, find_function(&ws, "dull", None).unwrap());
    assert_eq!(dull.score, 0);
    assert!(dull.reason().starts_with("no loop with wait"), "{dull:?}");
    let l = sim_interest(&ws, find_function(&ws, "lively", None).unwrap());
    assert_eq!(
        (l.wait_loops, l.randoms, l.arith_assigns, l.numeric_compares),
        (1, 1, 1, 2),
        "{l:?}"
    );
    assert_eq!(l.score, 4 + 3 + 2 + 2);
    assert_eq!(
        l.reason(),
        "1 loop with wait, 1 random call, 1 arithmetic assignment, 2 comparisons with numbers"
    );
    let f = sim_interest(&ws, find_function(&ws, "fill", None).unwrap());
    assert!(f.score > dull.score && f.wait_loops == 1, "{f:?}");
}
