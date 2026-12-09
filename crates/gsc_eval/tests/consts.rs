//! Level 1 (constant propagation) on hand-written fixtures.

mod common;

use gsc_eval::{ConstReport, ConstValue};

fn report(src: &str, name: &str) -> ConstReport {
    let (ws, _) = common::fixture(&[("scripts/fixture.gsc", src)], "t7");
    let def = common::def(&ws, name);
    gsc_eval::constants(&ws, def)
}

/// The rendered values written at `line` to `target`, in order.
fn at(r: &ConstReport, line: u32, target: &str) -> Vec<String> {
    r.lines
        .iter()
        .filter(|l| l.line == line && l.target == target)
        .map(|l| match &l.value {
            ConstValue::Known(v) => gsc_eval::value::display(v),
            ConstValue::Varies { loop_line } => format!("varies@{loop_line}"),
            ConstValue::Unknown(why) => format!("unknown: {why}"),
        })
        .collect()
}

fn one(r: &ConstReport, line: u32, target: &str) -> String {
    let v = at(r, line, target);
    assert_eq!(v.len(), 1, "line {line} {target}: {v:?}\n{}", r.to_text());
    v[0].clone()
}

const LITERALS: &str = r#"function f()
{
    a = 2;
    b = a * 3 + 1;
    c = b / 2;
    d = "n=" + c;
    e = 1.5 + a;
    v = (1, 2, 3) * 2;
    t = true;
    u = undefined;
    s = "ab".size;
    arr = [1, 2, 3];
    n = arr.size;
    x = v[1];
}
"#;

#[test]
fn literals_and_arithmetic_of_known_locals() {
    let r = report(LITERALS, "f");
    assert_eq!(one(&r, 3, "a"), "2");
    assert_eq!(one(&r, 4, "b"), "7");
    assert_eq!(one(&r, 5, "c"), "3");
    assert_eq!(one(&r, 6, "d"), "\"n=3\"");
    assert_eq!(one(&r, 7, "e"), "3.5");
    assert_eq!(one(&r, 8, "v"), "(2, 4, 6)");
    assert_eq!(one(&r, 9, "t"), "1");
    assert_eq!(one(&r, 10, "u"), "undefined");
    assert_eq!(one(&r, 11, "s"), "2");
    assert_eq!(one(&r, 12, "arr"), "[1, 2, 3]");
    assert_eq!(one(&r, 13, "n"), "3");
    assert_eq!(one(&r, 14, "x"), "4");
}

const BUILTINS: &str = r#"function f()
{
    a = int(2.7);
    b = float(3);
    c = abs(-4);
    d = min(3, 1, 2);
    e = max(1.5, 2);
    g = floor(1.5) + ceil(1.2);
    h = sqrt(16);
    i = (int) 9.9;
    j = randomint(10);
    k = int(j);
}
"#;

#[test]
fn pure_builtins_fold() {
    let r = report(BUILTINS, "f");
    assert_eq!(one(&r, 3, "a"), "2");
    assert_eq!(one(&r, 4, "b"), "3");
    assert_eq!(one(&r, 5, "c"), "4");
    assert_eq!(one(&r, 6, "d"), "1");
    assert_eq!(one(&r, 7, "e"), "2");
    assert_eq!(one(&r, 8, "g"), "3");
    assert_eq!(one(&r, 9, "h"), "4");
    assert_eq!(one(&r, 10, "i"), "9");
    assert_eq!(one(&r, 11, "j"), "0 .. 9");
    assert_eq!(one(&r, 12, "k"), "0 .. 9");
}

#[test]
fn script_functions_shadow_pure_builtins() {
    let src = "function abs(x)\n{\n    return 1;\n}\n\nfunction f()\n{\n    a = abs(-4);\n}\n";
    let r = report(src, "f");
    assert!(one(&r, 8, "a").contains("calls are not followed"));
}

const PARAMS: &str = r#"function f(n, m = 5)
{
    a = n + 1;
    b = m;
}
"#;

#[test]
fn parameters_are_unknown() {
    let r = report(PARAMS, "f");
    assert_eq!(one(&r, 3, "a"), "unknown: parameter n");
    assert_eq!(one(&r, 4, "b"), "unknown: parameter m, 5 when not given");
}

const BRANCHES: &str = r#"function f(p)
{
    x = 1;
    y = 1;
    if (p)
    {
        x = 2;
        y = 1;
    }
    else
    {
        x = 3;
    }
    a = x;
    b = y;
    if (p)
        z = 4;
    c = z;
    if (1)
        w = 5;
    else
        w = 6;
    d = w;
}
"#;

#[test]
fn branches_merge() {
    let r = report(BRANCHES, "f");
    assert_eq!(one(&r, 14, "a"), "unknown: depends on the branch at line 5");
    assert_eq!(one(&r, 15, "b"), "1");
    assert_eq!(
        one(&r, 18, "c"),
        "unknown: depends on the branch at line 16"
    );
    assert_eq!(one(&r, 23, "d"), "5");
    assert!(at(&r, 22, "w").is_empty(), "dead branch analysed");
    assert!(
        r.notes.iter().any(|n| n.contains("line 19")),
        "{:?}",
        r.notes
    );
}

const RETURNS: &str = r#"function f(p)
{
    x = 1;
    if (p)
    {
        x = 2;
        return;
    }
    a = x;
}
"#;

#[test]
fn a_branch_that_returns_does_not_merge() {
    let r = report(RETURNS, "f");
    assert_eq!(one(&r, 9, "a"), "1");
}

const LOOP: &str = r#"function f()
{
    step = 0.1;
    total = 0;
    while (true)
    {
        k = 5;
        total += 0.075 + k;
        level.score = level.score + 1;
        wait step;
    }
}
"#;

#[test]
fn loop_values_vary_and_timing_is_per_pass() {
    let r = report(LOOP, "f");
    assert_eq!(one(&r, 3, "step"), "0.1");
    assert_eq!(one(&r, 7, "k"), "5");
    assert_eq!(one(&r, 8, "total"), "varies@5");
    assert_eq!(one(&r, 9, "level.score"), "varies@5");
    assert_eq!(r.loops.len(), 1);
    let l = &r.loops[0];
    assert_eq!(l.line, 5);
    assert_eq!(l.per_iteration_s, Some(0.1));
    assert!(l.text.contains("10 passes per second"), "{}", l.text);
    assert!(l.text.contains("lines 8, 9"), "{}", l.text);
    assert!(l.text.contains("(step = 0.1 at line 3)"), "{}", l.text);
    insta::assert_snapshot!(r.to_text());
}

const FOR_LOOP: &str = r#"function f(n)
{
    total = 0;
    for (i = 0; i < n; i++)
    {
        total += 2;
        waitframe();
        wait 0.05;
    }
    level.total = total;
    after = i;
}
"#;

#[test]
fn for_loop_and_values_after_the_loop() {
    let r = report(FOR_LOOP, "f");
    assert_eq!(at(&r, 4, "i"), ["0", "varies@4"], "init, then the step");
    assert_eq!(one(&r, 6, "total"), "varies@4");
    assert_eq!(
        one(&r, 10, "level.total"),
        "unknown: changed by the for loop at line 4"
    );
    let l = &r.loops[0];
    assert_eq!(l.per_iteration_s, Some(0.1));
    assert!(
        l.text.contains("(line 6)"),
        "the step is not a change: {}",
        l.text
    );
    insta::assert_snapshot!(r.to_text());
}

const UNKNOWN_WAIT: &str = r#"function f(delay)
{
    while (1)
    {
        self.hits++;
        wait delay;
    }
}
"#;

#[test]
fn unknown_wait_says_so() {
    let r = report(UNKNOWN_WAIT, "f");
    let l = &r.loops[0];
    assert_eq!(l.per_iteration_s, None);
    assert!(l.text.contains("parameter delay"), "{}", l.text);
    assert!(l.text.contains("find that value"), "{}", l.text);
    assert_eq!(one(&r, 5, "self.hits"), "varies@3");
}

const WAITS: &str = r#"function f(p)
{
    foreach (e in p)
    {
        wait randomfloatrange(1, 2);
    }
    while (1)
    {
        wait 0.07;
        if (p)
            wait 1;
        self waittill("go", who);
        x = who;
    }
}
"#;

#[test]
fn rounded_conditional_and_event_waits() {
    let r = report(WAITS, "f");
    assert_eq!(r.loops.len(), 2, "{}", r.to_text());
    let first = &r.loops[0];
    assert!(
        first.text.contains("one pass lasts 1 .. 2 s"),
        "{}",
        first.text
    );
    assert_eq!(first.per_iteration_s, None);
    let second = &r.loops[1];
    assert_eq!(second.per_iteration_s, None);
    assert!(
        second.text.contains("= 0.1 s"),
        "rounded up: {}",
        second.text
    );
    assert!(
        second.text.contains("only when its branch runs"),
        "{}",
        second.text
    );
    assert!(
        second.text.contains("waittill at line 12"),
        "{}",
        second.text
    );
    assert_eq!(one(&r, 13, "x"), "varies@7");
}

const FIELDS: &str = r#"function f()
{
    level.a = 3;
    b = level.a * 2;
    self.c = level.a;
    foo();
    d = level.a;
    e = level.unset;
    level.s = spawnstruct();
    level.s.x = 1;
    g = level.s.x;
}

function foo()
{
}
"#;

#[test]
fn field_writes_and_calls() {
    let r = report(FIELDS, "f");
    assert_eq!(one(&r, 3, "level.a"), "3");
    assert_eq!(one(&r, 4, "b"), "6");
    assert_eq!(one(&r, 5, "self.c"), "3");
    assert_eq!(
        one(&r, 7, "d"),
        "unknown: level.a may change during the call to foo at line 6"
    );
    assert_eq!(
        one(&r, 8, "e"),
        "unknown: level.unset is not set earlier in this function"
    );
    assert_eq!(one(&r, 10, "level.s.x"), "1");
    assert_eq!(one(&r, 11, "g"), "1");
}

const SWITCH: &str = r#"function f(p)
{
    x = 0;
    switch (p)
    {
        case 1:
            x = 1;
            break;
        case 2:
            x = 1;
        default:
            x = 1;
            break;
    }
    a = x;
    y = 0;
    switch (p)
    {
        case 1:
            y = 5;
            break;
    }
    b = y;
}
"#;

#[test]
fn switch_merges_its_clauses() {
    let r = report(SWITCH, "f");
    assert_eq!(one(&r, 15, "a"), "1");
    assert_eq!(
        one(&r, 23, "b"),
        "unknown: depends on the branch at line 17"
    );
}

const TERNARY: &str = r#"function f(p)
{
    a = p ? 1 : 1;
    b = p ? 1 : 2;
    c = 1 ? 3 : 4;
    d = undefined ?? 7;
    e = 0 && p;
    g = (a is undefined);
    h = !a;
}
"#;

#[test]
fn ternary_coalesce_and_logic() {
    let r = report(TERNARY, "f");
    assert_eq!(one(&r, 3, "a"), "1");
    assert_eq!(
        one(&r, 4, "b"),
        "unknown: depends on the condition at line 4"
    );
    assert_eq!(one(&r, 5, "c"), "3");
    assert_eq!(one(&r, 6, "d"), "7");
    assert_eq!(one(&r, 7, "e"), "0");
    assert_eq!(one(&r, 8, "g"), "0");
    assert_eq!(one(&r, 9, "h"), "0");
}

const ELEMENTS: &str = r#"function f()
{
    arr = [];
    arr[arr.size] = 4;
    n = arr.size;
}
"#;

#[test]
fn element_writes_forget_the_array() {
    let r = report(ELEMENTS, "f");
    assert_eq!(one(&r, 4, "arr[arr.size]"), "4");
    assert_eq!(one(&r, 5, "n"), "unknown: arr was changed at line 4");
}

const NESTED: &str = r#"function f()
{
    while (1)
    {
        count = 0;
        for (i = 0; i < 3; i++)
        {
            count++;
            wait 0.5;
        }
        seen = count;
        wait 1;
    }
}
"#;

#[test]
fn nested_loops() {
    let r = report(NESTED, "f");
    assert_eq!(one(&r, 5, "count"), "0");
    assert_eq!(one(&r, 8, "count"), "varies@6");
    assert_eq!(one(&r, 11, "seen"), "varies@3");
    assert_eq!(r.loops.len(), 2);
    let outer = &r.loops[0];
    assert_eq!(outer.line, 3);
    assert_eq!(outer.per_iteration_s, None);
    assert!(
        outer.text.contains("inner loop(s) at line 6"),
        "{}",
        outer.text
    );
    assert_eq!(r.loops[1].per_iteration_s, Some(0.5));
}

#[test]
fn text_stays_under_budget() {
    let mut src = String::from("function f()\n{\n");
    for k in 0..400 {
        src.push_str(&format!(
            "    v{k} = \"a fairly long string value number {k}\";\n"
        ));
    }
    src.push_str("    while (1)\n    {\n        wait 1;\n    }\n}\n");
    let r = report(&src, "f");
    let t = r.to_text();
    assert!(t.len() <= gsc_eval::api::CONST_TEXT_BUDGET, "{}", t.len());
    assert!(t.contains("more assignments"));
    assert!(t.contains("loop timing:"));
}

#[test]
fn hash_literals_use_the_game_scheme() {
    let r = report("function f()\n{\n    h = #\"abc\";\n}\n", "f");
    let v = one(&r, 3, "h");
    // The superset dialect (no gruff-data) has no hash scheme.
    assert!(v.starts_with('#') || v.contains("does not hash"), "{v}");
}

#[test]
fn code_after_an_endless_loop_is_never_reached() {
    let r = report(
        "function f()\n{\n    while (1)\n    {\n        wait 1;\n    }\n    x = 1;\n}\n",
        "f",
    );
    assert!(at(&r, 7, "x").is_empty());
    assert!(
        r.notes.iter().any(|n| n == "line 7: never reached"),
        "{:?}",
        r.notes
    );
}
