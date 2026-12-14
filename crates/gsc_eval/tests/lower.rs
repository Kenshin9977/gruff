//! Lowering: hand-written fixtures for every statement and expression kind, checked as
//! instruction listings (insta snapshots) and by a stack-depth checker that walks every path
//! with the stack effects documented in `ir.rs`.

mod common;

use gsc_eval::ir::{CallMode, Callee, Function, Instr};
use gsc_eval::{lower, Value};

/// `(pops, pushes)` of an instruction, as documented on `ir::Instr`.
fn effect(i: &Instr) -> (i32, i32) {
    match i {
        Instr::Const(_) | Instr::LoadLocal(_) | Instr::LoadGlobal(_) | Instr::FuncRef { .. } => {
            (0, 1)
        }
        Instr::StoreLocal(_) | Instr::Pop => (1, 0),
        Instr::Dup => (1, 2),
        Instr::Swap => (2, 2),
        Instr::LoadField(_) | Instr::Size | Instr::Un(_) | Instr::IsType(_) | Instr::IterKeys => {
            (1, 1)
        }
        Instr::StoreField(_) => (2, 0),
        Instr::LoadIndex | Instr::Bin(_) => (2, 1),
        Instr::StoreIndex => (3, 1),
        Instr::Jump(_) | Instr::WaittillFrameEnd | Instr::Unsupported(_) | Instr::Return => (0, 0),
        Instr::JumpIfFalse(_) | Instr::JumpIfTrue(_) | Instr::JumpIfDefined(_) => (1, 0),
        Instr::MakeArray(n) => (i32::from(*n), 1),
        Instr::MakeArrayKeyed(n) => (2 * i32::from(*n), 1),
        Instr::MakeStruct(f) => (f.len() as i32, 1),
        Instr::MakeVector => (3, 1),
        Instr::Call {
            target,
            argc,
            has_self,
            ..
        } => {
            let ptr = i32::from(matches!(target, Callee::Pointer));
            (i32::from(*has_self) + ptr + i32::from(*argc), 1)
        }
        Instr::ReturnValue | Instr::Wait | Instr::WaitFrame | Instr::WaitRealTime => (1, 0),
        Instr::Notify(n) | Instr::Endon(n) => (1 + i32::from(*n), 0),
        Instr::Waittill { events, binds } => (1 + i32::from(*events), 1 + i32::from(*binds)),
        Instr::WaittillMatch { binds } => (3, 1 + i32::from(*binds)),
    }
}

/// Every path from the entry keeps the operand stack consistent: no underflow, one depth per
/// instruction whatever the path, empty at `Return` (one value at `ReturnValue`), and no path
/// runs off the end. Also: one line per instruction, every line set.
fn check_stack(f: &Function) {
    let n = f.code.len();
    assert_eq!(f.lines.len(), n, "lines.len() != code.len()");
    assert!(f.lines.iter().all(|&l| l > 0), "line 0 in\n{}", f.listing());
    let mut depth: Vec<Option<i32>> = vec![None; n];
    let mut work = vec![(0usize, 0i32)];
    while let Some((pc, d)) = work.pop() {
        assert!(pc < n, "a path runs off the end\n{}", f.listing());
        if let Some(e) = depth[pc] {
            assert_eq!(e, d, "stack depth differs at {pc}\n{}", f.listing());
            continue;
        }
        depth[pc] = Some(d);
        let i = &f.code[pc];
        let (pops, pushes) = effect(i);
        assert!(d >= pops, "stack underflow at {pc}\n{}", f.listing());
        let nd = d - pops + pushes;
        match i {
            Instr::Return | Instr::ReturnValue => {
                assert_eq!(nd, 0, "values left on the stack at {pc}\n{}", f.listing())
            }
            Instr::Jump(t) => work.push((*t as usize, nd)),
            Instr::JumpIfFalse(t) | Instr::JumpIfTrue(t) | Instr::JumpIfDefined(t) => {
                work.push((*t as usize, nd));
                work.push((pc + 1, nd));
            }
            _ => work.push((pc + 1, nd)),
        }
    }
}

/// Lower function `name` of a one-file fixture read as `game`, and check it.
fn lower_fn(game: &str, src: &str, name: &str) -> Function {
    let (ws, _) = common::fixture(&[("scripts/test.gsc", src)], game);
    let f = lower(&ws, common::def(&ws, name)).unwrap_or_else(|e| panic!("{e}"));
    check_stack(&f);
    f
}

/// Lower every function of a fixture, check each, and return the listings joined.
fn lower_all(game: &str, src: &str) -> Vec<Function> {
    let (ws, files) = common::fixture(&[("scripts/test.gsc", src)], game);
    let errors: Vec<_> = ws
        .file(files[0])
        .errors
        .iter()
        .filter(|e| e.is_syntax())
        .collect();
    assert!(errors.is_empty(), "fixture does not parse: {errors:?}");
    let defs: Vec<_> = ws
        .all_defs()
        .filter(|&d| gsc_eval::lower::function_syntax(&ws, d).is_some())
        .collect();
    assert!(!defs.is_empty());
    defs.into_iter()
        .map(|d| {
            let f = lower(&ws, d).unwrap_or_else(|e| panic!("{e}"));
            check_stack(&f);
            f
        })
        .collect()
}

fn unsupported(f: &Function) -> Vec<String> {
    f.code
        .iter()
        .filter_map(|i| match i {
            Instr::Unsupported(w) => Some(w.to_string()),
            _ => None,
        })
        .collect()
}

macro_rules! snap {
    ($name:literal, $game:literal, $src:expr, $fn:literal) => {{
        let f = lower_fn($game, $src, $fn);
        insta::assert_snapshot!($name, f.listing());
        f
    }};
}

#[test]
fn params_defaults_and_locals() {
    let src =
        "function f( a, &b, c = 2, d = a + 1 )\n{\n    x = c;\n    y = x;\n    return y;\n}\n";
    let f = snap!("params_defaults", "t7", src, "f");
    assert_eq!(f.params.len(), 4);
    assert!(f.params[1].by_ref && !f.params[0].by_ref);
    assert!(f.params[2].has_default && !f.params[1].has_default);
    let locals: Vec<&str> = f.locals.iter().map(|l| &**l).collect();
    assert_eq!(locals, ["a", "b", "c", "d", "x", "y"]);
}

#[test]
fn vararg_slot_follows_params() {
    let src = "function f( a, ... )\n{\n    n = vararg.size;\n    return a + n;\n}\n";
    let f = lower_fn("t9", src, "f");
    assert!(f.vararg);
    let locals: Vec<&str> = f.locals.iter().map(|l| &**l).collect();
    assert_eq!(locals, ["a", "vararg", "n"]);
    assert!(matches!(f.code[0], Instr::LoadLocal(1)));
    assert!(matches!(f.code[1], Instr::Size));
}

#[test]
fn control_flow() {
    let src = "function f( n )
{
    total = 0;
    if ( n > 10 )
        total = 1;
    else if ( n > 5 )
        total = 2;
    else
    {
        total = 3;
    }
    while ( total < 100 )
    {
        if ( total == 50 )
            break;
        total++;
        if ( total % 2 )
            continue;
        total += 3;
    }
    do
    {
        total--;
    } while ( total > 0 );
    for ( i = 0; i < n; i++ )
    {
        if ( i == 2 )
            continue;
        total += i;
    }
    for ( ;; )
    {
        break;
    }
    while ( 1 )
        wait 1;
}
";
    snap!("control_flow", "t7", src, "f");
}

#[test]
fn foreach_key_value() {
    let src = "function f( arr )
{
    sum = 0;
    foreach ( v in arr )
        sum += v;
    foreach ( k, v in arr )
    {
        if ( k == 0 )
            continue;
        sum += k * v;
    }
    return sum;
}
";
    let f = snap!("foreach", "t7", src, "f");
    assert!(f.code.iter().any(|i| matches!(i, Instr::IterKeys)));
    assert!(f.locals.iter().any(|l| &**l == "$keys0"));
    // Temporaries come after the named locals.
    let first_temp = f.locals.iter().position(|l| l.starts_with('$')).unwrap();
    assert!(f.locals[first_temp..].iter().all(|l| l.starts_with('$')));
}

#[test]
fn switch_fallthrough_default_break() {
    let src = "function f( x )
{
    r = 0;
    for ( i = 0; i < 3; i++ )
    {
        switch ( x )
        {
            case 1:
            case 2:
                r += 1;
            case \"three\":
                r += 10;
                break;
            default:
                r = -1;
                continue;
            case 4:
                r = 4;
        }
        r *= 2;
    }
    return r;
}
";
    snap!("switch", "t7", src, "f");
}

#[test]
fn assignments_and_places() {
    let src = "function f( a, i, j )
{
    x = 1;
    x += 2; x -= 3; x *= 4; x /= 5; x %= 6;
    x &= 7; x |= 8; x ^= 9; x <<= 1; x >>= 2;
    a.b = x;
    a.b.c = 2;
    self.hp -= 10;
    a[i] = 3;
    a[i][j] += 4;
    a.list[i] = 5;
    level.arr[level.arr.size] = 6;
    get()[0] = 7;
    x++; ++x; x--; --x;
    a.n++;
    a[i]++;
    y = x++;
    z = ++a.n;
    w = ( a.k = 3 );
}
";
    snap!("assignments", "t7", src, "f");
}

#[test]
fn conditions_short_circuit_ternary_is() {
    let src = "function f( a, b, c )
{
    if ( a && b || !c )
        x = 1;
    if ( !( a || b ) && c )
        x = 2;
    y = a && b;
    z = a || b;
    t = a ? b : c;
    u = a ?? b;
    v = a?.field;
    if ( a is defined && !( b is not struct ) )
        x = 3;
    w = a is undefined;
    return x;
}
";
    snap!("conditions", "t9", src, "f");
}

#[test]
fn literals_and_constructors() {
    // The snapshot holds hashes computed with the game's hash scheme, from gruff-data.
    if common::profiles_dir().is_none() {
        eprintln!("gruff-data not found; skipping");
        return;
    }
    let src = "function f()
{
    a = 1; b = 0x1F; c = 0.5; d = .25; e = -3; e2 = -2.5;
    s = \"a\\\"b\\n\";
    t = true; u = false; n = undefined;
    h = #\"my_hash\";
    v = ( 1, 2.5, a );
    arr = [];
    arr2 = [ 1, \"two\", a ];
    st = { #\"x\": 1, y: 2, \"Z\": 3 };
    sp = spawnstruct();
    sz = arr2.size;
    neg = -a;
    bn = ~a;
    nt = !a;
    return h;
}
";
    let f = snap!("literals", "t9", src, "f");
    let hash = f.code.iter().find_map(|i| match i {
        Instr::Const(Value::Hash(h)) => Some(*h),
        _ => None,
    });
    assert!(hash.is_some(), "a #\"...\" literal lowers to a hash");
}

#[test]
fn istring_and_t7_literals() {
    let src = "function f()\n{\n    m = &\"MENU_X\";\n    h = #\"weapon\";\n    return m;\n}\n";
    let f = lower_fn("t7", src, "f");
    assert!(f
        .code
        .iter()
        .any(|i| matches!(i, Instr::Const(Value::IStr(s)) if &**s == "MENU_X")));
}

#[test]
fn calls_and_references() {
    let src = "#namespace mine;

function f( ent )
{
    g();
    x = g( 1, 2 );
    other::h( x );
    ent g();
    ent thread g( 1 );
    self childthread g();
    thread g();
    fp = &g;
    fq = &other::h;
    [[ fp ]]( 1 );
    r = self [[ fp ]]( 2, 3 );
    ent thread [[ level.callbacks[\"x\"] ]]();
    isdefined( x );
    return x;
}

function g( a, b )
{
}
";
    let f = snap!("calls", "t7", src, "f");
    let modes: Vec<(CallMode, bool)> = f
        .code
        .iter()
        .filter_map(|i| match i {
            Instr::Call { mode, has_self, .. } => Some((*mode, *has_self)),
            _ => None,
        })
        .collect();
    assert!(modes.contains(&(CallMode::Thread, true)));
    assert!(modes.contains(&(CallMode::ChildThread, true)));
    assert!(modes.contains(&(CallMode::Thread, false)));
}

#[test]
fn iw_function_refs_and_waitframe() {
    let src = "f()
{
    level.x = ::g;
    y = maps\\mp\\_utility::g;
    maps\\mp\\_utility::g( 1 );
    waitframe();
    childthread g();
    prof_begin( \"x\" );
    wait( 0.05 );
    prof_end( \"x\" );
    waittillframeend;
}

g()
{
}
";
    let f = snap!("iw_refs", "iw8", src, "f");
    assert!(unsupported(&f).is_empty(), "profiler markers are no-ops");
}

#[test]
fn events_t7_bindings() {
    let src = "function f( ent )
{
    self endon( \"death\" );
    ent endon( \"disconnect\" );
    self waittill( \"damage\", amount, attacker );
    ent waittill( \"trigger\", who );
    self waittillmatch( \"anim\", \"end\" );
    self notify( \"hit\", amount, attacker );
    level notify( \"done\" );
    waittill( \"x\", a.field );
    return amount + who;
}
";
    let f = snap!("events_t7", "t7", src, "f");
    assert!(f.code.iter().any(|i| matches!(
        i,
        Instr::Waittill {
            events: 1,
            binds: 2
        }
    )));
}

#[test]
fn events_t9_multiple_and_result() {
    // The snapshot holds hashes computed with the game's hash scheme, from gruff-data.
    if common::profiles_dir().is_none() {
        eprintln!("gruff-data not found; skipping");
        return;
    }
    let src = "function f()
{
    self endon( #\"death\", #\"disconnect\" );
    r = self waittill( #\"a\", #\"b\" );
    self waittill( #\"c\" );
    level waittill( #\"d\", #\"e\", #\"f\" );
    self notify( #\"g\", { x: 1 } );
    waitframe( 2 );
    waitframe( 1 );
    return r._notify;
}
";
    let f = snap!("events_t9", "t9", src, "f");
    assert!(f.code.iter().any(|i| matches!(i, Instr::Endon(2))));
    assert!(f.code.iter().any(|i| matches!(
        i,
        Instr::Waittill {
            events: 3,
            binds: 0
        }
    )));
    assert!(f.code.iter().any(|i| matches!(i, Instr::WaitFrame)));
}

#[test]
fn waits() {
    let src = "function f()\n{\n    wait 0.5;\n    waitrealtime 1;\n    waittillframeend;\n    wait( 0.05 );\n}\n";
    snap!("waits", "t7", src, "f");
}

#[test]
fn unsupported_constructs_do_not_fail() {
    let src = "function f( x )
{
    /#
        y = 1;
        iprintln( \"dev\" );
    #/
    if ( x )
        goto LOC_1;
    o = new thing();
    [[ o ]]->method();
    break;
    continue;
LOC_1:
    return x;
}
";
    let f = snap!("unsupported", "t7", src, "f");
    let u = unsupported(&f);
    assert!(u.iter().any(|w| w == "goto"), "{u:?}");
    assert!(u.iter().any(|w| w.contains("new")), "{u:?}");
    assert!(u.iter().any(|w| w.contains("class method call")), "{u:?}");
    assert!(u.iter().any(|w| w.contains("break outside")), "{u:?}");
    // Dev blocks are skipped: no local `y`, no call.
    assert!(!f.locals.iter().any(|l| &**l == "y"));
    assert!(!f.code.iter().any(|i| matches!(i, Instr::Call { .. })));
}

#[test]
fn const_statements_and_file_constants() {
    let src = "function f()\n{\n    const RATE = 2;\n    return RATE * 3;\n}\n";
    let f = lower_fn("t8", src, "f");
    assert_eq!(&*f.locals[0], "RATE");
    let iw = "LIMIT = 10;\n\nf()\n{\n    return LIMIT + 1;\n}\n";
    let f = lower_fn("iw8", iw, "f");
    assert!(f.locals.is_empty(), "{}", f.listing());
    assert!(matches!(f.code[0], Instr::Const(Value::Int(10))));
}

#[test]
fn macros_are_expanded() {
    let src = "#define MAX_HP 100
#define ADD( a, b ) ( a + b )
#define WAIT_FRAME wait 0.05;

function f( x )
{
    y = MAX_HP;
    z = ADD( x, 2 );
    WAIT_FRAME
    UNKNOWN_MACRO
    wait SERVER_FRAME;
    return y + z;
}
";
    let f = snap!("macros", "t7", src, "f");
    assert!(f
        .code
        .iter()
        .any(|i| matches!(i, Instr::Const(Value::Int(100)))));
    assert!(f.code.iter().any(|i| matches!(i, Instr::Wait)));
    let u = unsupported(&f);
    assert_eq!(
        u,
        [
            "macro UNKNOWN_MACRO not expanded",
            "macro SERVER_FRAME not expanded"
        ]
    );
    // The expansion's instructions carry the line of the use.
    let wait = f
        .code
        .iter()
        .position(|i| matches!(i, Instr::Wait))
        .unwrap();
    assert_eq!(f.lines[wait], 9);
}

#[test]
fn tuple_assignment_iw() {
    let src = "f( v )\n{\n    [ a, b ] = v;\n    return a + b;\n}\n";
    let f = snap!("tuple", "iw8", src, "f");
    let locals: Vec<&str> = f.locals.iter().map(|l| &**l).collect();
    assert_eq!(&locals[..3], ["v", "a", "b"]);
}

#[test]
fn instruction_lines() {
    let src = "function f( a )
{
    x = g(
        a,
        a + 1 );
    if ( x )
    {
        wait 1;
    }
}
";
    let f = lower_fn("t7", src, "f");
    let at = |pred: &dyn Fn(&Instr) -> bool| {
        let pc = f.code.iter().position(pred).unwrap();
        f.lines[pc]
    };
    assert_eq!(at(&|i| matches!(i, Instr::Call { .. })), 3);
    assert_eq!(at(&|i| matches!(i, Instr::Bin(_))), 5);
    assert_eq!(at(&|i| matches!(i, Instr::JumpIfFalse(_))), 6);
    assert_eq!(at(&|i| matches!(i, Instr::Wait)), 8);
    assert_eq!(
        *f.lines.last().unwrap(),
        10,
        "the final Return is on the }}"
    );
    assert_eq!(f.line, 1);
}

#[test]
fn parse_errors_are_lower_errors() {
    let src = "function ok()\n{\n}\n\nfunction f( a )\n{\n    x = ;\n    return a;\n}\n";
    let (ws, _) = common::fixture(&[("scripts/test.gsc", src)], "t7");
    let e = lower(&ws, common::def(&ws, "f")).unwrap_err();
    assert_eq!(e.line, 7, "{e}");
    assert!(lower(&ws, common::def(&ws, "ok")).is_ok());
}

#[test]
fn listing_shows_names() {
    let src = "function f( a )\n{\n    b = a;\n}\n";
    let f = lower_fn("t7", src, "f");
    let l = f.listing();
    assert!(l.contains("LoadLocal a"), "{l}");
    assert!(l.contains("StoreLocal b"), "{l}");
}

const T7_BIG: &str = r#"#using scripts\shared\util_shared;

#insert scripts\shared\shared.gsh;

#namespace big_t7;

function autoexec __init__sytem__()
{
    level.big_t7 = spawnstruct();
}

function private compute_cost( base, perks, &out )
{
    cost = base;
    discounts = array( 0.9, 0.8, 0.75 );
    for ( i = 0; i < perks.size; i++ )
    {
        if ( isdefined( discounts[ i ] ) && perks[ i ].active )
        {
            cost = int( cost * discounts[ i ] );
        }
        else if ( !isdefined( perks[ i ] ) )
        {
            break;
        }
    }
    out = cost;
    switch ( perks.size )
    {
        case 0:
            return base;
        case 1:
        case 2:
            cost += 100;
            break;
        default:
            cost *= 2;
    }
    return ( cost > 9000 ? 9000 : cost );
}

function watch_player( player )
{
    self endon( "death" );
    player endon( "disconnect" );
    level.watchers[ level.watchers.size ] = player;
    while ( true )
    {
        player waittill( "damage", amount, attacker, dir, point, mod );
        if ( !isdefined( attacker ) || attacker == player )
            continue;
        attacker.score += int( amount / 10 );
        attacker notify( "scored", amount );
        if ( isplayer( attacker ) && attacker.score >= 1000 )
        {
            level thread [[ level.on_win ]]( attacker );
            break;
        }
        wait 0.05;
    }
    foreach ( key, w in level.watchers )
    {
        if ( w == player )
            arrayremoveindex( level.watchers, key );
    }
    /#
        println( "done" );
    #/
}

function fill_bar( rate, max_time = 10 )
{
    progress = 0;
    elapsed = 0;
    while ( progress < 1 && elapsed < max_time )
    {
        progress += rate * 0.05;
        elapsed += 0.05;
        self.bar.frac = min( progress, 1 );
        WAIT_SERVER_FRAME;
    }
    self.bar.frac = 1;
    self notify( "bar_full" );
    return elapsed;
}
"#;

const T9_BIG: &str = r#"#namespace big_t9;

function private event_handler[ player_spawned ] on_spawn( eventstruct )
{
    self endon( #"death", #"disconnect" );
    self.stats = { #kills: 0, #deaths: 0, name: "p" };
    self thread track();
}

function track()
{
    self endon( #"disconnect" );
    while ( true )
    {
        result = self waittill( #"kill", #"death" );
        if ( result._notify == #"kill" )
        {
            self.stats.kills++;
        }
        else
        {
            self.stats.deaths++;
        }
        ratio = self.stats.kills / max( 1, self.stats.deaths );
        if ( ratio is defined && ratio > 2 )
        {
            level notify( #"hot_streak", { #player: self, #ratio: ratio } );
        }
        waitframe( 1 );
    }
}

function compute( values, scale = 1, ... )
{
    total = 0;
    foreach ( v in values )
    {
        total += ( isdefined( v ) ? v : 0 ) * scale;
    }
    foreach ( extra in vararg )
    {
        total += extra ?? 0;
    }
    table = [];
    table[ #"a" ] = total;
    table[ #"b" ][ 0 ] = total * 2;
    callback = &big_t9::track;
    self [[ callback ]]();
    return table;
}
"#;

const IW_BIG: &str = r#"#include maps\mp\_utility;

DEFAULT_SPEED = 190;

init()
{
    level.speeds = [];
    level.on_spawn = ::on_spawn;
    level thread watch_all();
}

on_spawn()
{
    self endon( "death" );
    self endon( "disconnect" );
    self.speed = DEFAULT_SPEED;
    for ( ;; )
    {
        self waittill( "weapon_change", weapon );
        prof_begin( "speed" );
        switch ( weapon )
        {
            case "knife":
                self.speed = DEFAULT_SPEED * 1.1;
                break;
            case "lmg":
            case "rpg":
                self.speed = DEFAULT_SPEED * 0.8;
                break;
            default:
                self.speed = DEFAULT_SPEED;
                break;
        }
        prof_end( "speed" );
        level.speeds[ self getentitynumber() ] = self.speed;
        waitframe();
    }
}

watch_all()
{
    level endon( "game_ended" );
    while ( true )
    {
        foreach ( player in level.players )
        {
            if ( !isalive( player ) )
                continue;
            player childthread maps\mp\_utility::giveperk( "specialty_fastreload" );
        }
        wait 1.0;
    }
}
"#;

#[test]
fn big_functions_t7() {
    let fs = lower_all("t7", T7_BIG);
    assert_eq!(fs.len(), 4);
    for f in &fs {
        // WAIT_SERVER_FRAME comes from a header the fixture does not have.
        for u in unsupported(f) {
            assert!(u.contains("WAIT_SERVER_FRAME") || u.is_empty(), "{u}");
        }
    }
    let watch = fs.iter().find(|f| &*f.name == "watch_player").unwrap();
    insta::assert_snapshot!("big_t7_watch_player", watch.listing());
}

#[test]
fn big_functions_t9() {
    // The snapshot holds hashes computed with the game's hash scheme, from gruff-data.
    if common::profiles_dir().is_none() {
        eprintln!("gruff-data not found; skipping");
        return;
    }
    let fs = lower_all("t9", T9_BIG);
    assert_eq!(fs.len(), 3);
    for f in &fs {
        assert!(unsupported(f).is_empty(), "{}", f.listing());
    }
    let compute = fs.iter().find(|f| &*f.name == "compute").unwrap();
    insta::assert_snapshot!("big_t9_compute", compute.listing());
}

#[test]
fn big_functions_iw() {
    let fs = lower_all("iw5", IW_BIG);
    assert_eq!(fs.len(), 3);
    for f in &fs {
        assert!(unsupported(f).is_empty(), "{}", f.listing());
    }
    let fs = lower_all("iw8", IW_BIG);
    let on_spawn = fs.iter().find(|f| &*f.name == "on_spawn").unwrap();
    insta::assert_snapshot!("big_iw8_on_spawn", on_spawn.listing());
}

#[test]
fn broken_code_never_panics() {
    let src = "LIMIT = 3;

f( a )
{
    if ( a
        b = 1;
}

g()
{
    x = [[ ]]();
    y = a.;
    switch ( x ) { case : break; }
}

h()
{
    foreach ( in arr ) {}
    for ( i = 0; i < ; ) {}
    z = ( 1, 2 );
}

ok()
{
    return LIMIT;
}
";
    for game in ["t7", "t9", "iw8"] {
        let (ws, _) = common::fixture(&[("scripts/test.gsc", src)], game);
        let mut lowered = 0;
        for d in ws.all_defs().collect::<Vec<_>>() {
            match lower(&ws, d) {
                Ok(f) => {
                    check_stack(&f);
                    lowered += 1;
                }
                Err(e) => assert!(!e.message.is_empty()),
            }
        }
        assert!(lowered >= 1, "{game}: `ok` lowers");
        let e = lower(&ws, common::def(&ws, "f")).unwrap_err();
        assert!(e.line >= 5, "{game}: {e}");
    }
}
