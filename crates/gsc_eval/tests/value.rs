//! Value semantics, one test per rule (DESIGN.md, "Value model").

use std::rc::Rc;

use gsc_eval::value::{
    binary, binary_in, display, format_float, from_json, to_json, truth, unary, BinOp, Fields,
    FuncRef, IntDivision, Semantics, Truth, UnOp, Value,
};
use serde_json::json;

fn i(x: i64) -> Value {
    Value::Int(x)
}
fn f(x: f64) -> Value {
    Value::Float(x)
}
fn s(x: &str) -> Value {
    Value::str(x)
}
fn r(lo: f64, hi: f64) -> Value {
    Value::Range { lo, hi, int: true }
}
fn rf(lo: f64, hi: f64) -> Value {
    Value::Range { lo, hi, int: false }
}
fn d(v: &Value) -> String {
    display(v)
}
fn b(op: BinOp, a: &Value, c: &Value) -> String {
    display(&binary(op, a, c))
}

#[test]
fn int_arithmetic_stays_int() {
    assert_eq!(b(BinOp::Add, &i(2), &i(3)), "5");
    assert_eq!(b(BinOp::Sub, &i(2), &i(3)), "-1");
    assert_eq!(b(BinOp::Mul, &i(4), &i(3)), "12");
    assert!(matches!(binary(BinOp::Mul, &i(4), &i(3)), Value::Int(12)));
}

#[test]
fn int_division_truncates_toward_zero_by_default() {
    assert!(matches!(binary(BinOp::Div, &i(5), &i(2)), Value::Int(2)));
    assert!(matches!(binary(BinOp::Div, &i(-5), &i(2)), Value::Int(-2)));
}

#[test]
fn int_division_flag_gives_float() {
    let sem = Semantics {
        int_division: IntDivision::Float,
    };
    assert!(matches!(binary_in(sem, BinOp::Div, &i(5), &i(2)), Value::Float(x) if x == 2.5));
}

#[test]
fn any_float_gives_float() {
    assert!(matches!(binary(BinOp::Add, &i(1), &f(0.5)), Value::Float(x) if x == 1.5));
    assert!(matches!(binary(BinOp::Div, &f(5.0), &i(2)), Value::Float(x) if x == 2.5));
    assert!(matches!(binary(BinOp::Mul, &f(2.0), &i(3)), Value::Float(x) if x == 6.0));
}

#[test]
fn division_by_zero_is_a_script_error() {
    let v = binary(BinOp::Div, &i(1), &i(0));
    assert!(v.why().unwrap().starts_with("script error"), "{v}");
    assert!(binary(BinOp::Mod, &i(1), &i(0)).is_unknown());
    assert!(binary(BinOp::Div, &f(1.0), &f(0.0)).is_unknown());
}

#[test]
fn modulo_on_ints_and_floats() {
    assert!(matches!(binary(BinOp::Mod, &i(7), &i(3)), Value::Int(1)));
    assert!(matches!(binary(BinOp::Mod, &i(-7), &i(3)), Value::Int(-1)));
    assert!(matches!(binary(BinOp::Mod, &f(7.5), &i(2)), Value::Float(x) if x == 1.5));
}

#[test]
fn bitwise_ops_on_ints() {
    assert_eq!(b(BinOp::BitAnd, &i(6), &i(3)), "2");
    assert_eq!(b(BinOp::BitOr, &i(6), &i(3)), "7");
    assert_eq!(b(BinOp::BitXor, &i(6), &i(3)), "5");
    assert_eq!(b(BinOp::Shl, &i(1), &i(4)), "16");
    assert_eq!(b(BinOp::Shr, &i(-16), &i(2)), "-4");
    assert!(binary(BinOp::BitAnd, &f(1.0), &i(1)).is_unknown());
}

#[test]
fn plus_with_a_string_concatenates() {
    assert_eq!(b(BinOp::Add, &s("a"), &s("b")), "\"ab\"");
    assert_eq!(b(BinOp::Add, &s("n="), &i(3)), "\"n=3\"");
    assert_eq!(b(BinOp::Add, &i(3), &s("x")), "\"3x\"");
    assert_eq!(b(BinOp::Add, &s(""), &f(1.0)), "\"1\"");
    assert_eq!(b(BinOp::Add, &s(""), &f(0.25)), "\"0.25\"");
    assert_eq!(
        b(BinOp::Add, &s("v"), &Value::Vector([1.0, 2.5, 0.0])),
        "\"v(1, 2.5, 0)\""
    );
}

#[test]
fn string_plus_undefined_is_a_script_error() {
    let v = binary(BinOp::Add, &s("a"), &Value::Undefined);
    assert!(v.why().unwrap().starts_with("script error"));
}

#[test]
fn floats_format_like_c_g() {
    assert_eq!(format_float(1.0), "1");
    assert_eq!(format_float(0.1), "0.1");
    assert_eq!(format_float(0.1 + 0.2), "0.3");
    assert_eq!(format_float(2.50), "2.5");
    assert_eq!(format_float(-3.0), "-3");
    assert_eq!(format_float(123456.0), "123456");
    assert_eq!(format_float(1234567.0), "1.23457e+06");
    assert_eq!(format_float(0.0001), "0.0001");
    assert_eq!(format_float(0.00001), "1e-05");
}

#[test]
fn comparisons_give_int_0_or_1() {
    assert!(matches!(binary(BinOp::Lt, &i(1), &i(2)), Value::Int(1)));
    assert!(matches!(binary(BinOp::Ge, &i(1), &f(2.0)), Value::Int(0)));
    assert!(matches!(binary(BinOp::Le, &f(2.0), &i(2)), Value::Int(1)));
    assert!(matches!(binary(BinOp::Gt, &i(3), &i(2)), Value::Int(1)));
    assert!(binary(BinOp::Lt, &s("a"), &s("b")).is_unknown());
}

#[test]
fn equality_across_types() {
    assert_eq!(b(BinOp::Eq, &i(1), &f(1.0)), "1");
    assert_eq!(b(BinOp::Eq, &Value::Undefined, &Value::Undefined), "1");
    assert_eq!(b(BinOp::Eq, &Value::Undefined, &i(0)), "0");
    assert_eq!(b(BinOp::Eq, &s("1"), &i(1)), "0");
    assert_eq!(b(BinOp::Ne, &s("a"), &s("b")), "1");
    assert_eq!(b(BinOp::Eq, &s("x"), &Value::IStr("x".into())), "1");
}

#[test]
fn strict_equality_needs_the_same_type() {
    assert_eq!(b(BinOp::StrictEq, &i(1), &f(1.0)), "0");
    assert_eq!(b(BinOp::StrictEq, &i(1), &i(1)), "1");
    assert_eq!(b(BinOp::StrictNe, &Value::Undefined, &i(0)), "1");
    assert_eq!(
        b(BinOp::StrictEq, &Value::Undefined, &Value::Undefined),
        "1"
    );
}

#[test]
fn hashes_and_objects_compare_by_identity_or_value() {
    assert_eq!(b(BinOp::Eq, &Value::Hash(7), &Value::Hash(7)), "1");
    assert_eq!(b(BinOp::Eq, &Value::Hash(7), &Value::Hash(8)), "0");
    let a = Value::new_struct("a");
    let c = Value::new_struct("c");
    assert_eq!(b(BinOp::Eq, &a, &a.clone()), "1");
    assert_eq!(b(BinOp::Eq, &a, &c), "0");
    let p = Value::Func(FuncRef::Builtin("x".into()));
    assert_eq!(b(BinOp::Eq, &p, &p.clone()), "1");
}

#[test]
fn vectors_componentwise_and_scaled() {
    let v = Value::Vector([1.0, 2.0, 3.0]);
    let w = Value::Vector([1.0, 1.0, 1.0]);
    assert_eq!(b(BinOp::Add, &v, &w), "(2, 3, 4)");
    assert_eq!(b(BinOp::Sub, &v, &w), "(0, 1, 2)");
    assert_eq!(b(BinOp::Mul, &v, &i(2)), "(2, 4, 6)");
    assert_eq!(b(BinOp::Mul, &f(0.5), &v), "(0.5, 1, 1.5)");
    assert_eq!(b(BinOp::Div, &v, &i(2)), "(0.5, 1, 1.5)");
    assert_eq!(b(BinOp::Eq, &v, &v.clone()), "1");
    assert!(binary(BinOp::Add, &v, &i(1)).is_unknown());
}

#[test]
fn unknown_is_contagious_and_joins_reasons() {
    let a = Value::unknown("builtin getdvarint");
    let c = Value::unknown("level.x not set");
    assert_eq!(
        binary(BinOp::Add, &a, &i(1)).why(),
        Some("builtin getdvarint")
    );
    assert_eq!(
        binary(BinOp::Mul, &a, &c).why(),
        Some("builtin getdvarint; level.x not set")
    );
    assert_eq!(binary(BinOp::Add, &a, &a).why(), Some("builtin getdvarint"));
    assert!(binary(BinOp::Eq, &a, &Value::Undefined).is_unknown());
    assert!(unary(UnOp::Neg, &a).is_unknown());
}

#[test]
fn unknown_reasons_are_capped() {
    let mut v = Value::unknown("r0");
    for k in 1..100 {
        v = binary(
            BinOp::Add,
            &v,
            &Value::unknown(format!("reason number {k}")),
        );
    }
    let why = v.why().unwrap();
    assert!(
        why.chars().count() <= gsc_eval::value::WHY_CAP,
        "{}",
        why.len()
    );
    assert!(why.ends_with("..."));
}

#[test]
fn and_or_fold_with_unknowns() {
    let u = Value::unknown("u");
    assert_eq!(b(BinOp::And, &i(0), &u), "0");
    assert_eq!(b(BinOp::Or, &i(1), &u), "1");
    assert_eq!(b(BinOp::And, &i(1), &s("x")), "1");
    assert!(binary(BinOp::And, &i(1), &u).is_unknown());
}

#[test]
fn unary_ops() {
    assert_eq!(d(&unary(UnOp::Not, &i(0))), "1");
    assert_eq!(d(&unary(UnOp::Not, &s("a"))), "0");
    assert_eq!(d(&unary(UnOp::Not, &Value::Undefined)), "1");
    assert_eq!(d(&unary(UnOp::BitNot, &i(0))), "-1");
    assert_eq!(d(&unary(UnOp::Neg, &f(1.5))), "-1.5");
    assert_eq!(
        d(&unary(UnOp::Neg, &Value::Vector([1.0, 0.0, -2.0]))),
        "(-1, 0, 2)"
    );
    assert_eq!(d(&unary(UnOp::Neg, &r(0.0, 9.0))), "-9 .. 0");
    assert_eq!(d(&unary(UnOp::Plus, &i(3))), "3");
    assert!(unary(UnOp::Neg, &s("a")).is_unknown());
}

#[test]
fn truthiness() {
    assert_eq!(truth(&i(0)), Truth::False);
    assert_eq!(truth(&f(0.0)), Truth::False);
    assert_eq!(truth(&s("")), Truth::False);
    assert_eq!(truth(&Value::Undefined), Truth::False);
    assert_eq!(truth(&i(-1)), Truth::True);
    assert_eq!(truth(&f(0.1)), Truth::True);
    assert_eq!(truth(&s("0")), Truth::True);
    assert_eq!(truth(&Value::new_array()), Truth::True);
    assert_eq!(truth(&Value::new_struct("s")), Truth::True);
    assert_eq!(truth(&Value::unknown("x")), Truth::Unknown);
}

#[test]
fn range_truth_is_decided_when_it_excludes_zero() {
    assert_eq!(truth(&r(1.0, 9.0)), Truth::True);
    assert_eq!(truth(&r(-9.0, -1.0)), Truth::True);
    assert_eq!(truth(&r(0.0, 9.0)), Truth::Unknown);
    assert_eq!(
        truth(&Value::Range {
            lo: 0.0,
            hi: 0.0,
            int: true
        }),
        Truth::False
    );
}

#[test]
fn range_arithmetic_with_numbers() {
    assert_eq!(b(BinOp::Add, &r(0.0, 9.0), &i(1)), "1 .. 10");
    assert_eq!(b(BinOp::Sub, &i(10), &r(0.0, 9.0)), "1 .. 10");
    assert_eq!(b(BinOp::Mul, &r(-1.0, 2.0), &i(-3)), "-6 .. 3");
    assert_eq!(b(BinOp::Mul, &r(0.0, 9.0), &f(0.5)), "0 .. 4.5");
    assert_eq!(b(BinOp::Div, &r(0.0, 9.0), &i(2)), "0 .. 4");
    assert_eq!(b(BinOp::Div, &rf(1.0, 2.0), &i(4)), "0.25 .. 0.5");
    assert_eq!(b(BinOp::Mod, &r(0.0, 99.0), &i(10)), "0 .. 9");
    assert_eq!(b(BinOp::Mod, &r(0.0, 5.0), &i(10)), "0 .. 5");
}

#[test]
fn range_arithmetic_with_ranges() {
    assert_eq!(b(BinOp::Add, &r(0.0, 9.0), &r(1.0, 2.0)), "1 .. 11");
    assert_eq!(b(BinOp::Sub, &r(0.0, 9.0), &r(1.0, 2.0)), "-2 .. 8");
    assert_eq!(b(BinOp::Mul, &r(-1.0, 2.0), &r(3.0, 4.0)), "-4 .. 8");
    assert!(binary(BinOp::Div, &i(1), &r(-1.0, 1.0)).is_unknown());
}

#[test]
fn range_collapses_to_a_point() {
    assert!(matches!(
        binary(BinOp::Mul, &r(0.0, 9.0), &i(0)),
        Value::Int(0)
    ));
}

#[test]
fn range_comparisons_decided_by_the_interval() {
    assert_eq!(b(BinOp::Lt, &r(0.0, 9.0), &i(10)), "1");
    assert_eq!(b(BinOp::Ge, &r(0.0, 9.0), &i(10)), "0");
    assert!(binary(BinOp::Lt, &r(0.0, 9.0), &i(5)).is_unknown());
    assert_eq!(b(BinOp::Eq, &r(0.0, 9.0), &i(10)), "0");
    assert_eq!(b(BinOp::Eq, &r(0.0, 9.0), &f(2.5)), "0");
    assert!(binary(BinOp::Eq, &r(0.0, 9.0), &i(5)).is_unknown());
    assert_eq!(b(BinOp::Lt, &r(0.0, 4.0), &r(5.0, 9.0)), "1");
    assert_eq!(b(BinOp::StrictEq, &r(0.0, 9.0), &f(20.0)), "0");
}

#[test]
fn range_in_a_string_is_unknown() {
    let v = binary(BinOp::Add, &s("n="), &r(0.0, 9.0));
    assert!(v.why().unwrap().contains("0 .. 9"));
}

#[test]
fn display_is_compact() {
    assert_eq!(d(&Value::Undefined), "undefined");
    assert_eq!(d(&f(0.1 + 0.2)), "0.3");
    assert_eq!(d(&f(1234567.5)), "1234567.5");
    assert_eq!(d(&Value::IStr("MENU_X".into())), "&\"MENU_X\"");
    assert_eq!(d(&Value::Hash(0xabc)), "#abc");
    assert_eq!(d(&rf(0.5, 1.5)), "0.5 .. 1.5");
    assert_eq!(d(&Value::unknown("why")), "unknown (why)");
    let arr = from_json(&json!([1, 2, 3, 4, 5, 6, 7]));
    assert_eq!(d(&arr), "[1, 2, 3, 4, 5, ... 7 entries]");
    let st = from_json(&json!({"a": 1, "b": [1, 2]}));
    assert_eq!(d(&st), "{a: 1, b: [...2]}");
    assert_eq!(
        d(&Value::Func(FuncRef::Unresolved {
            ns: Some("zm".into()),
            name: "f".into()
        })),
        "&zm::f"
    );
}

#[test]
fn display_never_recurses_into_cycles() {
    let st = Value::new_struct("s");
    st.fields()
        .unwrap()
        .borrow_mut()
        .set(Rc::from("me"), st.clone());
    assert_eq!(d(&st), "{me: {...}}");
    assert_eq!(format!("{st:?}"), "{me: {...}}");
    assert_eq!(to_json(&st), json!({"me": "{me: {...}}"}));
}

#[test]
fn json_inputs() {
    assert!(matches!(from_json(&json!(true)), Value::Int(1)));
    assert!(matches!(from_json(&json!(false)), Value::Int(0)));
    assert!(matches!(from_json(&json!(null)), Value::Undefined));
    assert!(matches!(from_json(&json!(3)), Value::Int(3)));
    assert!(matches!(from_json(&json!(2.5)), Value::Float(x) if x == 2.5));
    assert!(matches!(
        from_json(&json!({"vector": [1, 2, 3]})),
        Value::Vector(_)
    ));
    assert_eq!(
        d(&from_json(&json!({"range": [0, 9], "int": true}))),
        "0 .. 9"
    );
    assert_eq!(from_json(&json!({"unknown": "x"})).why(), Some("x"));
    let st = from_json(&json!({"Health": 100}));
    let Value::Struct(fields) = &st else {
        panic!("struct expected")
    };
    let fields: &Fields = &fields.borrow();
    assert!(!fields.open);
    assert!(matches!(fields.get("health"), Value::Int(100)));
    assert!(matches!(fields.get("missing"), Value::Undefined));
}

#[test]
fn json_round_trip() {
    for j in [
        json!(1),
        json!(1.5),
        json!("s"),
        json!(null),
        json!([1, "a", [2]]),
        json!({"a": {"b": 1}}),
        json!({"vector": [1.0, 2.0, 3.0]}),
        json!({"range": [0.0, 9.0], "int": true}),
        json!({"unknown": "why"}),
        json!({"istring": "MENU"}),
    ] {
        assert_eq!(to_json(&from_json(&j)), j, "{j}");
    }
}

#[test]
fn json_of_keyed_arrays_is_an_object() {
    let arr = Value::new_array();
    if let Value::Array(a) = &arr {
        a.borrow_mut()
            .set(gsc_eval::value::Key::Str("k".into()), Value::Int(1));
    }
    assert_eq!(to_json(&arr), json!({"k": 1}));
}
