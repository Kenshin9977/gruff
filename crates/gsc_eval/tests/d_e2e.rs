//! Task D end to end: JSON request -> simulate -> `to_text`, on hand-written fixtures. The
//! expectations need lowering, values and the VM (tasks A-C): ignored until they land.

mod common;

use gsc_eval::{find_function, SimRequest};
use serde_json::json;

const FIXTURE: &str = "#namespace e2e;

function add_up( n )
{
    total = 0;
    for ( i = 0; i < n; i++ )
    {
        total += 2;
        wait 0.05;
    }
    level.total = total;
    return total;
}

function by_dvar()
{
    if ( getdvarint( \"scr_fast\" ) )
    {
        return 1;
    }
    return 2;
}

function roll()
{
    level.hits = 0;
    for ( i = 0; i < 10; i++ )
    {
        if ( randomint( 100 ) < 30 )
        {
            level.hits++;
        }
    }
    return level.hits;
}

function count_alive()
{
    n = 0;
    foreach ( p in getplayers() )
    {
        if ( isalive( p ) )
        {
            n++;
        }
    }
    return n;
}

function waits_for_start()
{
    level waittill( \"start\" );
    return gettime();
}
";

fn run(name: &str, req: serde_json::Value) -> String {
    let (ws, _) = common::fixture(&[("scripts/e2e.gsc", FIXTURE)], "t7");
    let def = find_function(&ws, name, None).unwrap();
    let req = SimRequest::from_json(&ws, def, &req).unwrap();
    gsc_eval::simulate(&ws, &req).to_text_in(&ws)
}

#[test]
fn the_pipeline_holds_together_today() {
    let t = run("add_up", json!({ "args": [3] }));
    assert!(t.starts_with("simulate e2e::add_up\noutcome: "), "{t}");
    assert!(t.len() < gsc_eval::api::TEXT_BUDGET, "{t}");
}

#[test]
#[ignore = "needs tasks A-C"]
fn loop_with_waits() {
    let t = run("add_up", json!({ "args": [400] }));
    assert!(t.contains("outcome: returned 800"), "{t}");
    assert!(t.contains("virtual time: 20 s"), "{t}");
    assert!(t.contains("total x"), "{t}");
    assert!(t.contains("level.total = 800"), "{t}");
}

#[test]
#[ignore = "needs tasks A-C"]
fn unknown_dvar_stops_then_assume_continues() {
    let t = run("by_dvar", json!({}));
    assert!(t.contains("outcome: stopped at scripts/e2e.gsc:17"), "{t}");
    assert!(
        t.contains("getdvarint(\"scr_fast\"): dvar not given"),
        "{t}"
    );
    let t = run("by_dvar", json!({ "assume": { "17": false } }));
    assert!(t.contains("outcome: returned 2"), "{t}");
    let t = run("by_dvar", json!({ "dvars": { "scr_fast": 1 } }));
    assert!(t.contains("outcome: returned 1"), "{t}");
}

#[test]
#[ignore = "needs tasks A-C"]
fn random_monte_carlo() {
    let t = run("roll", json!({ "seed": 1 }));
    assert!(t.contains("outcome: returned "), "{t}");
    let t = run("roll", json!({ "runs": 200, "watch": ["level.hits"] }));
    assert!(t.contains("monte carlo: 200 runs"), "{t}");
    assert!(t.contains("level.hits: min "), "{t}");
}

#[test]
#[ignore = "needs tasks A-C"]
fn players_from_inputs() {
    let t = run(
        "count_alive",
        json!({ "players": [{ "health": 100 }, { "health": 0 }, { "isalive": 1 }] }),
    );
    assert!(t.contains("outcome: returned 2"), "{t}");
    let t = run("count_alive", json!({ "players": 2 }));
    assert!(t.contains("isalive(players[0])"), "{t}");
}

#[test]
#[ignore = "needs tasks A-C"]
fn scheduled_notify() {
    let t = run("waits_for_start", json!({}));
    assert!(t.contains("waiting"), "{t}");
    let t = run(
        "waits_for_start",
        json!({ "notify_at": [{ "at": 2.5, "event": "start" }] }),
    );
    assert!(t.contains("outcome: returned 2500"), "{t}");
}
