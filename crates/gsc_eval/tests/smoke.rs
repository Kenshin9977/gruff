//! The skeleton holds together: a hand-written fixture parses, its function is found, and every
//! entry point runs without panicking. Replace the placeholder expectations as modules land.

mod common;

use gsc_eval::builtins::{call_builtin, BuiltinCtx, BuiltinResult, Rng};
use gsc_eval::value::{self, BinOp, Truth, UnOp, Value};
use gsc_eval::{lower, Linker, SimRequest};

const FIXTURE: &str = "#namespace smoke;\n\
\n\
function add_up( n )\n\
{\n\
    total = 0;\n\
    for ( i = 0; i < n; i++ )\n\
    {\n\
        total += 2;\n\
        wait 0.05;\n\
    }\n\
    level.total = total;\n\
    return total;\n\
}\n";

#[test]
fn skeleton_runs_end_to_end() {
    let (ws, files) = common::fixture(&[("scripts/smoke.gsc", FIXTURE)], "t7");
    assert_eq!(files.len(), 1);
    let def = common::def(&ws, "add_up");
    assert_eq!(def.file, files[0]);

    // The syntax node of the definition is found (used by lowering).
    let node = gsc_eval::lower::function_syntax(&ws, def).expect("function node");
    assert!(node.body().is_some());

    // Lowering, linking.
    let _ = lower(&ws, def);
    let mut linker = Linker::new(&ws);
    let _ = linker.function(def);
    let _ = linker.resolve_call(def, None, "add_up");
    let _ = gsc_eval::find_function(&ws, "add_up", None);

    // Values.
    let two = Value::Int(2);
    let _ = value::binary(BinOp::Add, &two, &Value::Int(3));
    let _ = value::unary(UnOp::Neg, &two);
    assert_eq!(value::truth(&Value::Undefined), Truth::False);
    let _ = value::display(&two);
    let _ = value::to_json(&value::from_json(&serde_json::json!(1.5)));
    assert_eq!(two.type_name(), "int");

    // Builtins.
    let mut ctx = BuiltinCtx {
        rng: Some(Rng::new(1)),
        ..BuiltinCtx::default()
    };
    let r = call_builtin("abs", None, &[Value::Int(-1)], &mut ctx);
    assert!(matches!(
        r,
        BuiltinResult::Value(_) | BuiltinResult::Unknown(_) | BuiltinResult::NotABuiltin
    ));

    // Level 1 and level 2.
    let consts = gsc_eval::constants(&ws, def);
    assert!(!consts.to_text().is_empty());
    let mut req = SimRequest::from_json(&ws, def, &serde_json::json!({})).unwrap();
    req.args = vec![Value::Int(3)];
    let report = gsc_eval::simulate(&ws, &req);
    assert!(report.to_text().contains("add_up"));
}

#[test]
fn rng_is_deterministic() {
    let mut a = Rng::new(42);
    let mut b = Rng::new(42);
    for _ in 0..10 {
        assert_eq!(a.below(100), b.below(100));
    }
    let u = a.unit();
    assert!((0.0..1.0).contains(&u));
}
