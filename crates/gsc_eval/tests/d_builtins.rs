//! Task D: the builtin stub table.

mod common;

use std::rc::Rc;

use gsc_eval::api::{Inputs, Players};
use gsc_eval::builtins::{call_builtin, is_stubbed, BuiltinCtx, BuiltinResult, Rng, STUBS};
use gsc_eval::value::{EntityKind, Fields, Key, Value};
use gsc_eval::SimRequest;

fn call(ctx: &mut BuiltinCtx, name: &str, args: &[Value]) -> BuiltinResult {
    call_builtin(name, None, args, ctx)
}

fn val(r: BuiltinResult) -> Value {
    match r {
        BuiltinResult::Value(v) => v,
        other => panic!("expected a value, got {other:?}"),
    }
}

fn int(r: BuiltinResult) -> i64 {
    match val(r) {
        Value::Int(i) => i,
        other => panic!("expected an int, got {}", other.type_name()),
    }
}

fn float(r: BuiltinResult) -> f64 {
    match val(r) {
        Value::Float(f) => f,
        Value::Int(i) => i as f64,
        other => panic!("expected a number, got {}", other.type_name()),
    }
}

fn range(r: BuiltinResult) -> (f64, f64, bool) {
    match val(r) {
        Value::Range { lo, hi, int } => (lo, hi, int),
        other => panic!("expected a range, got {}", other.type_name()),
    }
}

fn unknown(r: BuiltinResult) -> String {
    match r {
        BuiltinResult::Unknown(why) => why,
        other => panic!("expected unknown, got {other:?}"),
    }
}

fn strs(v: Value) -> Vec<String> {
    let Value::Array(a) = v else {
        panic!("expected an array, got {}", v.type_name());
    };
    let a = a.borrow();
    a.entries
        .values()
        .map(|x| match x {
            Value::Str(s) => s.to_string(),
            Value::Int(i) => i.to_string(),
            other => other.type_name().to_owned(),
        })
        .collect()
}

fn arr(values: &[Value]) -> Value {
    Value::Array(Rc::new(std::cell::RefCell::new(
        gsc_eval::value::GscArray::from_values(values.iter().cloned()),
    )))
}

fn s(x: &str) -> Value {
    Value::str(x)
}

fn vec3(x: f64, y: f64, z: f64) -> Value {
    Value::Vector([x, y, z])
}

#[test]
fn table_is_sorted_and_unique() {
    assert!(
        STUBS.windows(2).all(|w| w[0] < w[1]),
        "STUBS must be sorted"
    );
    assert!(is_stubbed("randomint") && is_stubbed("getdvarint"));
    assert!(!is_stubbed("no_such_builtin"));
}

#[test]
fn math() {
    let mut c = BuiltinCtx::default();
    assert_eq!(int(call(&mut c, "abs", &[Value::Int(-4)])), 4);
    assert_eq!(float(call(&mut c, "abs", &[Value::Float(-2.5)])), 2.5);
    assert_eq!(int(call(&mut c, "int", &[Value::Float(-2.7)])), -2);
    assert_eq!(int(call(&mut c, "int", &[s("42abc")])), 42);
    assert_eq!(float(call(&mut c, "float", &[s("1.5")])), 1.5);
    assert_eq!(float(call(&mut c, "floor", &[Value::Float(2.7)])), 2.0);
    assert_eq!(float(call(&mut c, "ceil", &[Value::Float(2.1)])), 3.0);
    assert_eq!(float(call(&mut c, "sqrt", &[Value::Int(16)])), 4.0);
    assert_eq!(
        int(call(&mut c, "pow", &[Value::Int(2), Value::Int(10)])),
        1024
    );
    assert_eq!(int(call(&mut c, "min", &[Value::Int(3), Value::Int(7)])), 3);
    assert_eq!(
        float(call(&mut c, "max", &[Value::Int(3), Value::Float(7.5)])),
        7.5
    );
    assert_eq!(
        int(call(
            &mut c,
            "clamp",
            &[Value::Int(12), Value::Int(0), Value::Int(10)]
        )),
        10
    );
    // Degrees, as in GSC.
    assert!((float(call(&mut c, "sin", &[Value::Int(90)])) - 1.0).abs() < 1e-9);
    assert!((float(call(&mut c, "cos", &[Value::Int(180)])) + 1.0).abs() < 1e-9);
    assert!((float(call(&mut c, "atan", &[Value::Int(1)])) - 45.0).abs() < 1e-9);
    assert!(c.unknowns.is_empty());
}

#[test]
fn math_on_ranges() {
    let mut c = BuiltinCtx::default();
    let r = Value::Range {
        lo: -3.0,
        hi: 5.0,
        int: true,
    };
    assert_eq!(
        range(call(&mut c, "abs", std::slice::from_ref(&r))),
        (0.0, 5.0, true)
    );
    assert_eq!(
        range(call(&mut c, "min", &[r.clone(), Value::Int(2)])),
        (-3.0, 2.0, true)
    );
    assert_eq!(
        range(call(
            &mut c,
            "clamp",
            &[r.clone(), Value::Int(0), Value::Int(3)]
        )),
        (0.0, 3.0, true)
    );
    assert_eq!(
        range(call(&mut c, "sin", std::slice::from_ref(&r))),
        (-1.0, 1.0, false)
    );
    assert!(unknown(call(&mut c, "pow", &[r, Value::Int(2)])).contains("range"));
}

#[test]
fn vectors() {
    let mut c = BuiltinCtx::default();
    let a = vec3(0.0, 0.0, 0.0);
    let b = vec3(3.0, 4.0, 12.0);
    assert_eq!(
        float(call(&mut c, "distance", &[a.clone(), b.clone()])),
        13.0
    );
    assert_eq!(
        float(call(&mut c, "distance2d", &[a.clone(), b.clone()])),
        5.0
    );
    assert_eq!(
        float(call(&mut c, "distancesquared", &[a.clone(), b.clone()])),
        169.0
    );
    assert_eq!(
        float(call(&mut c, "length", std::slice::from_ref(&b))),
        13.0
    );
    assert_eq!(
        float(call(
            &mut c,
            "vectordot",
            &[vec3(1.0, 2.0, 3.0), vec3(4.0, 5.0, 6.0)]
        )),
        32.0
    );
    let Value::Vector(n) = val(call(&mut c, "vectornormalize", &[vec3(0.0, 3.0, 4.0)])) else {
        panic!()
    };
    assert!((n[1] - 0.6).abs() < 1e-9 && (n[2] - 0.8).abs() < 1e-9);
    let Value::Vector(f) = val(call(&mut c, "anglestoforward", &[vec3(0.0, 90.0, 0.0)])) else {
        panic!()
    };
    assert!(f[0].abs() < 1e-9 && (f[1] - 1.0).abs() < 1e-9 && f[2].abs() < 1e-9);
    assert!(unknown(call(&mut c, "length", &[Value::Int(1)])).contains("not vectors"));
}

#[test]
fn random_gives_ranges_without_seed() {
    let mut c = BuiltinCtx::default();
    assert_eq!(
        range(call(&mut c, "randomint", &[Value::Int(10)])),
        (0.0, 9.0, true)
    );
    assert_eq!(
        range(call(
            &mut c,
            "randomintrange",
            &[Value::Int(5), Value::Int(8)]
        )),
        (5.0, 7.0, true)
    );
    assert_eq!(
        range(call(&mut c, "randomfloat", &[Value::Int(2)])),
        (0.0, 2.0, false)
    );
    assert_eq!(
        range(call(
            &mut c,
            "randomfloatrange",
            &[Value::Float(0.5), Value::Int(1)]
        )),
        (0.5, 1.0, false)
    );
    // randomint(1) can only be 0.
    assert_eq!(int(call(&mut c, "randomint", &[Value::Int(1)])), 0);
}

#[test]
fn random_is_concrete_and_deterministic_with_a_seed() {
    let draw = |seed| {
        let mut c = BuiltinCtx {
            rng: Some(Rng::new(seed)),
            ..BuiltinCtx::default()
        };
        (0..50)
            .map(|_| {
                int(call(
                    &mut c,
                    "randomintrange",
                    &[Value::Int(5), Value::Int(8)],
                ))
            })
            .collect::<Vec<_>>()
    };
    let a = draw(7);
    assert_eq!(a, draw(7));
    assert!(a.iter().all(|x| (5..8).contains(x)));
    assert!(a.contains(&5) && a.contains(&7));
    let mut c = BuiltinCtx {
        rng: Some(Rng::new(1)),
        ..BuiltinCtx::default()
    };
    let f = float(call(&mut c, "randomfloat", &[Value::Int(3)]));
    assert!((0.0..3.0).contains(&f));
}

#[test]
fn type_checks() {
    let mut c = BuiltinCtx::default();
    assert_eq!(int(call(&mut c, "isdefined", &[Value::Undefined])), 0);
    assert_eq!(int(call(&mut c, "isdefined", &[Value::Int(0)])), 1);
    assert!(val(call(&mut c, "isdefined", &[Value::unknown("x")])).is_unknown());
    assert_eq!(int(call(&mut c, "isint", &[Value::Int(1)])), 1);
    assert_eq!(int(call(&mut c, "isfloat", &[Value::Int(1)])), 0);
    assert_eq!(int(call(&mut c, "isstring", &[s("a")])), 1);
    assert_eq!(int(call(&mut c, "isarray", &[arr(&[])])), 1);
    assert_eq!(int(call(&mut c, "isstruct", &[Value::new_struct("s")])), 1);
    assert_eq!(int(call(&mut c, "isvec", &[vec3(1.0, 2.0, 3.0)])), 1);
    let player = Value::Entity(
        Rc::new(std::cell::RefCell::new(Fields::open("p"))),
        EntityKind::Player,
    );
    assert_eq!(int(call(&mut c, "isplayer", &[player])), 1);
    assert_eq!(int(call(&mut c, "isplayer", &[Value::new_struct("s")])), 0);
    assert!(unknown(call(&mut c, "isplayer", &[Value::new_open("self")])).contains("kind"));
}

#[test]
fn arrays() {
    let mut c = BuiltinCtx::default();
    let a = arr(&[s("a"), s("b"), s("c")]);
    assert_eq!(
        strs(val(call(&mut c, "getarraykeys", std::slice::from_ref(&a)))),
        ["0", "1", "2"]
    );
    assert_eq!(int(call(&mut c, "isinarray", &[a.clone(), s("b")])), 1);
    assert_eq!(int(call(&mut c, "isinarray", &[a.clone(), s("z")])), 0);
    assert_eq!(
        strs(val(call(&mut c, "arrayremovevalue", &[a.clone(), s("b")]))),
        ["a", "c"]
    );
    assert_eq!(
        strs(val(call(
            &mut c,
            "arrayremoveindex",
            &[a.clone(), Value::Int(0)]
        ))),
        ["b", "c"]
    );
    let b = arr(&[s("c"), s("d")]);
    assert_eq!(
        strs(val(call(
            &mut c,
            "arraycombine",
            &[a.clone(), b.clone(), Value::Int(0), Value::Int(0)]
        ))),
        ["a", "b", "c", "d"]
    );
    assert_eq!(
        strs(val(call(
            &mut c,
            "arraycombine",
            &[a.clone(), b, Value::Int(1), Value::Int(0)]
        ))),
        ["a", "b", "c", "c", "d"]
    );
    assert_eq!(
        strs(val(call(&mut c, "array", &[s("x"), s("y")]))),
        ["x", "y"]
    );
    assert_eq!(
        int(call(&mut c, "getfirstarraykey", std::slice::from_ref(&a))),
        0
    );
    assert_eq!(
        int(call(&mut c, "getnextarraykey", &[a.clone(), Value::Int(1)])),
        2
    );
    assert!(matches!(
        val(call(&mut c, "getnextarraykey", &[a, Value::Int(2)])),
        Value::Undefined
    ));
    assert!(unknown(call(
        &mut c,
        "isinarray",
        &[arr(&[Value::unknown("u")]), s("x")]
    ))
    .contains("abstract"));
}

#[test]
fn strings() {
    let mut c = BuiltinCtx::default();
    let text = |r| match val(r) {
        Value::Str(x) => x.to_string(),
        other => panic!("{}", other.type_name()),
    };
    assert_eq!(text(call(&mut c, "tolower", &[s("AbC")])), "abc");
    assert_eq!(text(call(&mut c, "toupper", &[s("AbC")])), "ABC");
    assert_eq!(
        text(call(
            &mut c,
            "getsubstr",
            &[s("hello"), Value::Int(1), Value::Int(3)]
        )),
        "el"
    );
    assert_eq!(
        text(call(&mut c, "getsubstr", &[s("hello"), Value::Int(2)])),
        "llo"
    );
    assert_eq!(
        strs(val(call(&mut c, "strtok", &[s("a,b;;c"), s(",;")]))),
        ["a", "b", "c"]
    );
    assert_eq!(int(call(&mut c, "issubstr", &[s("hello"), s("ell")])), 1);
    assert!(unknown(call(&mut c, "tolower", &[Value::Int(3)])).contains("not a string"));
}

#[test]
fn clock_and_structs() {
    let mut c = BuiltinCtx {
        now_ms: 1250,
        ..BuiltinCtx::default()
    };
    assert_eq!(int(call(&mut c, "gettime", &[])), 1250);
    let st = val(call(&mut c, "spawnstruct", &[]));
    assert!(matches!(&st, Value::Struct(f) if !f.borrow().open));
    assert!(matches!(
        val(call(&mut c, "iprintln", &[s("hi")])),
        Value::Undefined
    ));
}

#[test]
fn dvars() {
    let mut c = BuiltinCtx::default();
    c.dvars.insert("scr_x".into(), s("12"));
    c.dvars.insert("scr_f".into(), Value::Float(0.5));
    assert_eq!(int(call(&mut c, "getdvarint", &[s("SCR_X")])), 12);
    assert_eq!(float(call(&mut c, "getdvarfloat", &[s("scr_f")])), 0.5);
    assert!(
        matches!(val(call(&mut c, "getdvar", &[s("scr_x")])), Value::Str(ref x) if &**x == "12")
    );
    let why = unknown(call(&mut c, "getdvarint", &[s("scr_missing")]));
    assert_eq!(why, "builtin getdvarint(\"scr_missing\"): dvar not given");
    call(&mut c, "getdvarint", &[s("scr_missing")]);
    // Logged once, counted twice.
    assert_eq!(c.unknowns.len(), 1);
    assert_eq!(
        c.unknowns_with_counts(),
        ["builtin getdvarint(\"scr_missing\"): dvar not given (x2)"]
    );
    call(&mut c, "setdvar", &[s("scr_missing"), Value::Int(3)]);
    assert_eq!(int(call(&mut c, "getdvarint", &[s("scr_missing")])), 3);
}

#[test]
fn entities_from_inputs() {
    let door = Value::new_open("door");
    let mut inputs = Inputs::default();
    inputs
        .ents
        .insert("targetname=door".into(), vec![door.clone()]);
    let mut c = BuiltinCtx {
        inputs,
        ..BuiltinCtx::default()
    };
    let got = val(call(&mut c, "getent", &[s("door"), s("targetname")]));
    assert_eq!(got.object_id(), door.object_id());
    let all = val(call(&mut c, "getentarray", &[s("door"), s("targetname")]));
    assert!(matches!(&all, Value::Array(a) if a.borrow().len() == 1));
    let why = unknown(call(
        &mut c,
        "getstructarray",
        &[s("spot"), s("targetname")],
    ));
    assert!(why.contains("targetname=spot"), "{why}");
}

#[test]
fn players_from_inputs() {
    let mut c = BuiltinCtx::default();
    assert!(unknown(call(&mut c, "getplayers", &[])).contains("players not given"));
    c.inputs.players = Some(Players::Count(3));
    let p = val(call(&mut c, "getplayers", &[]));
    let Value::Array(a) = &p else { panic!() };
    assert_eq!(a.borrow().len(), 3);
    // The same objects on every call.
    let again = val(call(&mut c, "getplayers", &[]));
    let first = |v: &Value| match v {
        Value::Array(a) => a.borrow().get(&Key::Int(0)).object_id(),
        _ => None,
    };
    assert_eq!(first(&p), first(&again));
}

#[test]
fn entity_methods_read_given_fields() {
    let mut c = BuiltinCtx::default();
    let ent = Value::new_open("players[0]");
    ent.fields()
        .unwrap()
        .borrow_mut()
        .set("origin".into(), vec3(1.0, 2.0, 3.0));
    ent.fields()
        .unwrap()
        .borrow_mut()
        .set("health".into(), Value::Int(100));
    ent.fields()
        .unwrap()
        .borrow_mut()
        .set("istouching".into(), Value::Int(1));
    let o = val(call_builtin("getorigin", Some(&ent), &[], &mut c));
    assert!(matches!(o, Value::Vector([1.0, 2.0, 3.0])));
    assert_eq!(int(call_builtin("isalive", Some(&ent), &[], &mut c)), 1);
    // Any method reads a field named like it.
    assert_eq!(
        int(call_builtin(
            "istouching",
            Some(&ent),
            &[Value::Undefined],
            &mut c
        )),
        1
    );
    let why = unknown(call_builtin("getvelocity", Some(&ent), &[], &mut c));
    assert_eq!(
        why,
        "builtin getvelocity on players[0]: field velocity not given"
    );
}

#[test]
fn unknown_engine_builtins_and_non_builtins() {
    let (ws, files) = common::fixture(&[("scripts/x.gsc", "function f()\n{\n}\n")], "t7");
    let req = SimRequest::new(common::def(&ws, "f"));
    let mut c = BuiltinCtx::for_request(&ws, &req);
    assert_eq!(files.len(), 1);
    if c.engine.is_none() {
        eprintln!("no catalogue (gruff-data missing): skipped");
        return;
    }
    // A real engine builtin with no stub: Unknown, logged.
    let why = unknown(call(&mut c, "bullettrace", &[]));
    assert_eq!(why, "builtin bullettrace");
    assert_eq!(c.unknowns, ["builtin bullettrace"]);
    // Not a builtin at all: the VM reports an unresolved call.
    assert!(matches!(
        call(&mut c, "zz_not_a_builtin", &[]),
        BuiltinResult::NotABuiltin
    ));
}

#[test]
fn context_for_a_request() {
    let (ws, _) = common::fixture(&[("scripts/x.gsc", "function f()\n{\n}\n")], "t7");
    let mut req = SimRequest::new(common::def(&ws, "f"));
    req.seed = Some(3);
    req.frame_s = 0.1;
    req.inputs.players = Some(Players::Count(2));
    let c = BuiltinCtx::for_request(&ws, &req);
    assert!(c.rng.is_some());
    assert_eq!(c.frame_s, 0.1);
    assert_eq!(c.players.len(), 2);
}
