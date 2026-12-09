//! Task D: request parsing (`SimRequest::from_json`) and report rendering
//! (`SimReport::to_text`) on hand-built reports.

mod common;

use std::rc::Rc;

use gsc_eval::api::{Limit, MonteCarlo, Outcome, Players, Repeat, Stats, TraceLine, WaitingThread};
use gsc_eval::value::{EntityKind, IntDivision, Value};
use gsc_eval::{SimReport, SimRequest};
use gsc_sema::{DefId, FileId, Workspace};
use serde_json::json;

fn ws() -> (Workspace, DefId) {
    let (ws, _) = common::fixture(&[("scripts/zm/fill.gsc", "function fill()\n{\n}\n")], "t7");
    let d = common::def(&ws, "fill");
    (ws, d)
}

fn parse(j: serde_json::Value) -> Result<SimRequest, String> {
    let (ws, d) = ws();
    SimRequest::from_json(&ws, d, &j)
}

fn label(v: &Value) -> String {
    v.fields()
        .map(|f| f.borrow().label.to_string())
        .unwrap_or_default()
}

#[test]
fn empty_request_has_the_defaults() {
    let r = parse(json!({})).unwrap();
    assert_eq!(r.frame_s, 0.05);
    assert_eq!(r.max_time_s, 3600.0);
    assert_eq!(r.max_steps, 2_000_000);
    assert_eq!(r.runs, 1);
    assert!(r.seed.is_none() && r.args.is_empty() && r.self_obj.is_none());
    assert!(parse(serde_json::Value::Null).is_ok());
}

#[test]
fn full_request() {
    let r = parse(json!({
        "args": [3, 1.5, "x", true],
        "self": { "health": 100, "classname": "player" },
        "inputs": { "level.round_number": 5, "Level.A.B": 2, "game": { "state": "playing" } },
        "players": 4,
        "ents": { "targetname=door": { "origin_z": 10 }, "script_noteworthy=spot": [{}, {}] },
        "dvars": { "SCR_X": 3 },
        "assume": { "scripts/zm/fill.gsc:12": true, "14": false, "line 20": 1 },
        "frame_s": 0.1,
        "max_time_s": 60,
        "max_steps": 1000,
        "seed": 9,
        "runs": 50,
        "watch": ["level.Total", "self.score"],
        "notify_at": [{ "at": 2.5, "target": "Level", "event": "start", "args": [1] }],
        "int_division": "float",
    }))
    .unwrap();
    assert_eq!(r.args.len(), 4);
    assert!(matches!(r.args[0], Value::Int(3)));
    assert!(matches!(r.args[3], Value::Int(1)));
    let me = r.self_obj.as_ref().unwrap();
    assert!(matches!(me, Value::Entity(_, EntityKind::Player)));
    assert!(me.fields().unwrap().borrow().open);
    assert!(matches!(
        me.fields().unwrap().borrow().get("health"),
        Value::Int(100)
    ));
    assert!(me.fields().unwrap().borrow().get("score").is_unknown());
    let keys: Vec<&str> = r.inputs.paths.keys().map(String::as_str).collect();
    assert_eq!(keys, ["game.state", "level.a.b", "level.round_number"]);
    assert!(matches!(r.inputs.players, Some(Players::Count(4))));
    let door = &r.inputs.ents["targetname=door"];
    assert_eq!(door.len(), 1);
    // The key's field is set on the entity.
    assert!(matches!(
        door[0].fields().unwrap().borrow().get("targetname"),
        Value::Str(ref s) if &**s == "door"
    ));
    assert_eq!(r.inputs.ents["script_noteworthy=spot"].len(), 2);
    assert!(r.dvars.contains_key("scr_x"));
    let assumed: Vec<(&str, bool)> = r.assume.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    assert_eq!(
        assumed,
        [
            ("scripts/zm/fill.gsc:12", true),
            ("scripts/zm/fill.gsc:14", false),
            ("scripts/zm/fill.gsc:20", true)
        ]
    );
    assert_eq!(r.frame_s, 0.1);
    assert_eq!(r.max_time_s, 60.0);
    assert_eq!(r.max_steps, 1000);
    assert_eq!(r.seed, Some(9));
    assert_eq!(r.runs, 50);
    assert_eq!(r.watch, ["level.total", "self.score"]);
    assert_eq!(r.notify_at.len(), 1);
    assert_eq!(r.notify_at[0].at_s, 2.5);
    assert_eq!(r.notify_at[0].target, "level");
    assert_eq!(r.notify_at[0].event, "start");
    assert_eq!(r.semantics.int_division, IntDivision::Float);
}

#[test]
fn players_as_a_list_and_self_as_one_of_them() {
    let r = parse(json!({
        "players": [{ "score": 500 }, null],
        "self": "players[1]",
    }))
    .unwrap();
    let Some(Players::List(list)) = &r.inputs.players else {
        panic!("{:?}", r.inputs.players)
    };
    assert_eq!(list.len(), 2);
    assert_eq!(label(&list[0]), "players[0]");
    assert!(matches!(list[0], Value::Entity(_, EntityKind::Player)));
    // `self` is the same object as players[1].
    assert_eq!(
        r.self_obj.as_ref().unwrap().object_id(),
        list[1].object_id()
    );
    // A count is turned into a list so that self can be one of them.
    let r = parse(json!({ "players": 2, "self": "players[0]" })).unwrap();
    assert!(matches!(&r.inputs.players, Some(Players::List(l)) if l.len() == 2));
    assert!(parse(json!({ "players": 1, "self": "players[3]" })).is_err());
    assert!(parse(json!({ "self": "players[0]" })).is_err());
}

#[test]
fn runs_default_the_seed() {
    let r = parse(json!({ "runs": 10 })).unwrap();
    assert_eq!(r.seed, Some(0));
    let r = parse(json!({ "runs": 1 })).unwrap();
    assert_eq!(r.seed, None);
}

#[test]
fn errors_name_the_problem() {
    let e = parse(json!({ "argz": [] })).unwrap_err();
    assert!(e.contains("argz") && e.contains("args"), "{e}");
    let e = parse(json!({ "inputs": { "players.x": 1 } })).unwrap_err();
    assert!(e.contains("level"), "{e}");
    assert!(parse(json!({ "args": 3 })).is_err());
    assert!(parse(json!({ "frame_s": 0 })).is_err());
    assert!(parse(json!({ "max_time_s": -1 })).is_err());
    assert!(parse(json!({ "runs": 0 })).is_err());
    assert!(parse(json!({ "runs": 1_000_000 })).is_err());
    assert!(parse(json!({ "assume": { "file.gsc:x": true } })).is_err());
    assert!(parse(json!({ "assume": { "12": "yes" } })).is_err());
    assert!(parse(json!({ "ents": { "door": {} } })).is_err());
    assert!(parse(json!({ "notify_at": [{ "at": 1 }] })).is_err());
    assert!(parse(json!({ "notify_at": [{ "at": 1, "event": "x", "when": 2 }] })).is_err());
    assert!(parse(json!({ "int_division": "round" })).is_err());
    assert!(parse(json!([1, 2])).is_err());
}

fn tl(time_s: f64, line: u32, target: &str, value: Value) -> TraceLine {
    TraceLine {
        time_s,
        thread: 0,
        file: FileId(0),
        line,
        target: target.to_owned(),
        value,
        repeat: None,
    }
}

fn base(outcome: Outcome) -> SimReport {
    let mut r = SimReport::stopped("zm_fill::fill", "");
    r.outcome = outcome;
    r
}

#[test]
fn returned_report() {
    let mut r = base(Outcome::Returned(Value::Int(800)));
    r.time_s = 20.0;
    r.steps = 4812;
    r.trace = vec![
        tl(0.0, 5, "total", Value::Int(0)),
        TraceLine {
            repeat: Some(Repeat {
                count: 400,
                last: Value::Int(800),
                last_time_s: 19.95,
            }),
            ..tl(0.0, 8, "total", Value::Int(2))
        },
        tl(20.0, 11, "level.total", Value::Int(800)),
    ];
    r.final_locals = vec![
        (Rc::from("total"), Value::Int(800)),
        (Rc::from("i"), Value::Int(400)),
    ];
    r.writes_to_level = vec![("level.total".to_owned(), Value::Int(800))];
    let t = r.to_text();
    let expected = "simulate zm_fill::fill
outcome: returned 800
game time simulated: 20 s (all t= values are seconds of game time; a count of writes is not a time), 4812 steps
trace (3 writes to watched variables):
  t=0 line 5: total = 0
  t=0..19.95 s line 8: total written 400 times, 2 first, 800 last (at t=19.95 s)
  t=20 line 11: level.total = 800
final locals:
  total = 800
  i = 400
level writes:
  level.total = 800
";
    assert_eq!(t, expected);
}

#[test]
fn stopped_on_an_unknown_condition() {
    let mut r = base(Outcome::Stopped {
        reason: "condition unknown because builtin getdvarint(\"scr_x\"): dvar not given"
            .to_owned(),
        file: "scripts/zm/fill.gsc".to_owned(),
        line: 14,
    });
    r.unknowns = vec![
        "builtin getdvarint(\"scr_x\"): dvar not given".to_owned(),
        "builtin bullettrace (x3)".to_owned(),
    ];
    r.final_locals = vec![(
        Rc::from("speed"),
        Value::unknown("level.speed not set by the simulated code nor given as input"),
    )];
    let t = r.to_text();
    assert!(
        t.contains("outcome: stopped at scripts/zm/fill.gsc:14: condition unknown"),
        "{t}"
    );
    let reached = t
        .split("unknowns that influenced the result:")
        .nth(1)
        .unwrap();
    let (reached, other) = reached
        .split_once("other unknowns met (did not reach the result):")
        .unwrap();
    assert!(reached.contains("getdvarint(\"scr_x\")"), "{t}");
    assert!(reached.contains("level.speed not set"), "{t}");
    assert!(other.contains("builtin bullettrace (x3)"), "{t}");
    assert!(
        t.contains("\"assume\": {\"scripts/zm/fill.gsc:14\": true}"),
        "{t}"
    );
}

#[test]
fn limit_waiting_monte_carlo_and_notes() {
    let mut r = base(Outcome::Limit { which: Limit::Time });
    r.notes = vec!["int division mattered at line 9".to_owned()];
    r.monte_carlo = Some(MonteCarlo {
        runs: 100,
        time_s: Stats {
            min: 1.0,
            median: 2.5,
            max: 9.25,
            n: 100,
        },
        watched: vec![(
            "level.kills".to_owned(),
            Stats {
                min: 3.0,
                median: 5.0,
                max: 9.0,
                n: 60,
            },
        )],
        outcomes: vec![
            ("returned".to_owned(), 97),
            ("limit max_time_s".to_owned(), 3),
        ],
    });
    let t = r.to_text();
    assert!(t.contains("outcome: limit reached: max_time_s"), "{t}");
    assert!(t.contains("monte carlo: 100 runs"), "{t}");
    assert!(t.contains("(set in 60 of 100 runs)"), "{t}");
    assert!(t.contains("time (s): min 1 / median 2.5 / max 9.25"), "{t}");
    assert!(t.contains("level.kills: min 3 / median 5 / max 9"), "{t}");
    assert!(
        t.contains("outcomes: returned: 97, limit max_time_s: 3"),
        "{t}"
    );
    assert!(
        t.contains("notes:\n  int division mattered at line 9"),
        "{t}"
    );

    let r = base(Outcome::Waiting {
        threads: vec![WaitingThread {
            thread: 2,
            function: "zm_fill::watcher".to_owned(),
            line: 30,
            on: "waittill level \"start\"".to_owned(),
        }],
    });
    let t = r.to_text();
    assert!(t.contains("1 waiting"), "{t}");
    assert!(
        t.contains("thread 2 in zm_fill::watcher line 30: waittill level \"start\""),
        "{t}"
    );
}

#[test]
fn long_traces_are_cut_under_the_budget() {
    let mut r = base(Outcome::Returned(Value::Undefined));
    r.trace = (0..2000)
        .map(|i| {
            tl(
                i as f64 * 0.05,
                100 + i,
                &format!("v{i}"),
                Value::Int(i as i64),
            )
        })
        .collect();
    let t = r.to_text();
    assert!(
        t.len() <= gsc_eval::api::TEXT_BUDGET + 200,
        "{} bytes",
        t.len()
    );
    assert!(t.contains("trace (2000 writes"), "{t}");
    assert!(t.contains("trace lines left out"), "{t}");
    // The head and the tail are kept.
    assert!(t.contains("line 100: v0 = 0"), "{t}");
    assert!(t.contains("line 2099: v1999 = 1999"), "{t}");
}

#[test]
fn trace_lines_name_threads_and_files_when_several() {
    let (ws, _) = common::fixture(
        &[
            ("scripts/a.gsc", "function a()\n{\n}\n"),
            ("scripts/b.gsc", "function b()\n{\n}\n"),
        ],
        "t7",
    );
    let mut r = base(Outcome::Returned(Value::Int(1)));
    r.trace = vec![
        tl(0.0, 3, "x", Value::Int(1)),
        TraceLine {
            thread: 1,
            file: FileId(1),
            ..tl(0.5, 7, "level.y", Value::Int(2))
        },
    ];
    let t = r.to_text_in(&ws);
    // Lines in the first line's file (the entry's) keep `line N`; the others name their file.
    assert!(t.contains("t=0 line 3: x = 1"), "{t}");
    assert!(
        t.contains("[thread 1] t=0.5 scripts/b.gsc:7: level.y = 2"),
        "{t}"
    );
    // One file: plain line numbers.
    r.trace.truncate(1);
    assert!(r.to_text_in(&ws).contains("t=0 line 3: x = 1"));
}
