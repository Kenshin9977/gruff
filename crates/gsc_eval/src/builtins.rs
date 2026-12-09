//! The host interface: engine builtins as stubs over the simulator's inputs.
//!
//! Owner: task D. A table by lower-case name (DESIGN.md, "Builtins"). A script function with a
//! body always wins over a stub (the VM asks the linker first). A name not in the table is
//! [`BuiltinResult::Unknown`] ("builtin <name>") when the game's catalogue knows it as an engine
//! builtin, else [`BuiltinResult::NotABuiltin`] (the VM reports an unresolved call).
//!
//! Builtins never block: anything that suspends (`wait`, `waittill`, `notify`, `endon`) is an IR
//! instruction, not a builtin.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use gsc_sema::{Catalogue, Workspace};

use crate::api::{Inputs, Players, SimRequest};
use crate::value::{display, truth, EntityKind, Fields, GscArray, Key, Truth, Value};

/// What a builtin call gave.
#[derive(Clone, Debug)]
pub enum BuiltinResult {
    /// A value (possibly a Range, e.g. `randomint(10)` without a seed).
    Value(Value),
    /// A known builtin whose result the simulator cannot know (an input not given, an engine
    /// query): the reason, e.g. "builtin getdvarint(\"x\"): dvar not given". The VM pushes
    /// `Value::unknown(reason)`; [`call_builtin`] has already logged it in `ctx`.
    Unknown(String),
    /// Not a builtin the stub table knows.
    NotABuiltin,
}

/// A small deterministic PRNG (SplitMix64) for `request.seed`: same seed, same run.
#[derive(Clone, Debug)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// An int in `[0, n)` (`n <= 0`: 0).
    pub fn below(&mut self, n: i64) -> i64 {
        if n <= 0 {
            return 0;
        }
        (self.next_u64() % n as u64) as i64
    }

    /// A float in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// What builtins can see and change. Owned by the VM for the whole run.
#[derive(Clone, Debug, Default)]
pub struct BuiltinCtx {
    /// The virtual clock, in milliseconds since the start of the run (`gettime()`).
    pub now_ms: u64,
    /// The server frame length in seconds.
    pub frame_s: f64,
    /// `Some`: concrete random values (`request.seed`); `None`: random builtins give Ranges.
    pub rng: Option<Rng>,
    /// Dvars given as input, by lower-case name.
    pub dvars: BTreeMap<String, Value>,
    /// The request's inputs (players, entity lists...).
    pub inputs: Inputs,
    /// The player objects (`getplayers()`, `level.players`), built once by the VM from
    /// `inputs.players` (or on first use by `getplayers`, see [`players_from_inputs`]).
    pub players: Vec<Value>,
    /// Every distinct unknown a builtin produced, in first-seen order ("builtin
    /// getdvarint(\"x\"): dvar not given"), for the report; counts in `unknown_counts`.
    pub unknowns: Vec<String>,
    /// How many times each of `unknowns` was produced.
    pub unknown_counts: BTreeMap<String, u32>,
    /// The game's builtin catalogue: a name it knows that has no stub gives Unknown("builtin
    /// <name>"); `None` (no catalogue): such names are [`BuiltinResult::NotABuiltin`].
    pub engine: Option<Rc<Catalogue>>,
}

impl BuiltinCtx {
    /// The context for `req`: frame length, rng (from `req.seed`), dvars, inputs, players and
    /// the catalogue of the entry file's game. The VM may reseed `rng` per Monte Carlo run.
    pub fn for_request(ws: &Workspace, req: &SimRequest) -> BuiltinCtx {
        BuiltinCtx {
            now_ms: 0,
            frame_s: req.frame_s,
            rng: req.seed.map(Rng::new),
            dvars: req.dvars.clone(),
            inputs: req.inputs.clone(),
            players: req
                .inputs
                .players
                .as_ref()
                .map(players_from_inputs)
                .unwrap_or_default(),
            unknowns: Vec::new(),
            unknown_counts: BTreeMap::new(),
            engine: ws.profile_of(req.entry.file).builtins.clone().map(Rc::new),
        }
    }

    /// Log an unknown (deduplicated, counted).
    pub fn note_unknown(&mut self, why: &str) {
        match self.unknown_counts.get_mut(why) {
            Some(n) => *n += 1,
            None => {
                self.unknown_counts.insert(why.to_owned(), 1);
                self.unknowns.push(why.to_owned());
            }
        }
    }

    /// `unknowns` with their counts, "why (x12)" when produced more than once: what the VM
    /// puts in `SimReport::unknowns`.
    pub fn unknowns_with_counts(&self) -> Vec<String> {
        self.unknowns
            .iter()
            .map(|u| match self.unknown_counts.get(u).copied().unwrap_or(1) {
                1 => u.clone(),
                n => format!("{u} (x{n})"),
            })
            .collect()
    }

    /// Is `name` (lower-case) an engine builtin of the game (catalogue)?
    pub fn is_engine_builtin(&self, name: &str) -> bool {
        self.engine.as_ref().is_some_and(|c| c.is_known(name))
    }
}

/// The player objects of `players`: open entities of kind Player labelled `players[i]`; a
/// count gives that many with no field known.
pub fn players_from_inputs(players: &Players) -> Vec<Value> {
    match players {
        Players::Count(n) => (0..*n)
            .map(|i| {
                Value::Entity(
                    Rc::new(RefCell::new(Fields::open(&format!("players[{i}]")))),
                    EntityKind::Player,
                )
            })
            .collect(),
        Players::List(v) => v.clone(),
    }
}

/// Every stubbed name, sorted (binary search; a unit test checks the order).
pub const STUBS: &[&str] = &[
    "abs",
    "acos",
    "anglestoforward",
    "anglestoright",
    "anglestoup",
    "array",
    "arraycombine",
    "arraycontains",
    "arrayrandomize",
    "arrayremoveindex",
    "arrayremovevalue",
    "asin",
    "assert",
    "assertex",
    "assertmsg",
    "atan",
    "ceil",
    "clamp",
    "cos",
    "distance",
    "distance2d",
    "distance2dsquared",
    "distancesquared",
    "earthquake",
    "float",
    "floor",
    "get_players",
    "getarraykeys",
    "getdvar",
    "getdvarfloat",
    "getdvarint",
    "getdvarstring",
    "getent",
    "getentarray",
    "getfirstarraykey",
    "getlastarraykey",
    "getnextarraykey",
    "getplayers",
    "getrealtime",
    "getstruct",
    "getstructarray",
    "getsubstr",
    "gettime",
    "int",
    "iprintln",
    "iprintlnbold",
    "isalive",
    "isarray",
    "isdefined",
    "isentity",
    "isfloat",
    "isfunctionptr",
    "ishash",
    "isinarray",
    "isint",
    "isistring",
    "isplayer",
    "isstring",
    "isstruct",
    "issubstr",
    "isvec",
    "isvector",
    "length",
    "length2d",
    "length2dsquared",
    "lengthsquared",
    "logprint",
    "max",
    "min",
    "playfx",
    "playfxontag",
    "playlocalsound",
    "playrumbleonentity",
    "playsound",
    "playsoundatposition",
    "pow",
    "print",
    "println",
    "randomfloat",
    "randomfloatrange",
    "randomint",
    "randomintrange",
    "round",
    "setdvar",
    "sin",
    "spawnstruct",
    "sqrt",
    "strendswith",
    "strstartswith",
    "strtok",
    "tan",
    "tolower",
    "toupper",
    "vectorcross",
    "vectordot",
    "vectornormalize",
    "vectorscale",
    "vectortoangles",
];

/// Entity methods answered from a field of the object when the input gives it: (method,
/// fields tried in order). Any other method also reads a field named like the method.
const METHOD_FIELDS: &[(&str, &[&str])] = &[
    ("getangles", &["angles"]),
    ("getcurrentweapon", &["currentweapon"]),
    ("getentitynumber", &["entnum", "entitynumber"]),
    ("getorigin", &["origin"]),
    ("getplayerangles", &["playerangles", "angles"]),
    ("getstance", &["stance"]),
    ("getteam", &["team"]),
    ("getvelocity", &["velocity"]),
    ("getweaponslist", &["weapons"]),
    ("getweaponslistprimaries", &["primaryweapons", "weapons"]),
    ("isonground", &["isonground"]),
];

/// Is `name` (lower-case) in the stub table? (For notes such as "builtin X stubbed".)
pub fn is_stubbed(name: &str) -> bool {
    STUBS.binary_search(&name).is_ok()
}

fn arg(args: &[Value], i: usize) -> &Value {
    args.get(i).unwrap_or(&Value::Undefined)
}

/// The first Unknown among `args` (an unknown argument makes the result unknown; it was
/// logged where it was produced).
fn unknown_arg(args: &[Value]) -> Option<Value> {
    args.iter().find(|a| a.is_unknown()).cloned()
}

/// A number, or the interval of a Range.
#[derive(Clone, Copy, Debug)]
enum Num {
    Int(i64),
    Float(f64),
    Range { lo: f64, hi: f64, int: bool },
}

fn num(v: &Value) -> Option<Num> {
    match v {
        Value::Int(i) => Some(Num::Int(*i)),
        Value::Float(f) => Some(Num::Float(*f)),
        Value::Range { lo, hi, int } => Some(Num::Range {
            lo: *lo,
            hi: *hi,
            int: *int,
        }),
        _ => None,
    }
}

fn is_int(n: Num) -> bool {
    matches!(n, Num::Int(_) | Num::Range { int: true, .. })
}

fn bounds(n: Num) -> (f64, f64) {
    match n {
        Num::Int(i) => (i as f64, i as f64),
        Num::Float(f) => (f, f),
        Num::Range { lo, hi, .. } => (lo, hi),
    }
}

/// `[lo, hi]` as a value: a single number when `lo == hi`.
fn range(lo: f64, hi: f64, int: bool) -> Value {
    if lo == hi {
        return if int {
            Value::Int(lo as i64)
        } else {
            Value::Float(lo)
        };
    }
    Value::Range {
        lo: lo.min(hi),
        hi: lo.max(hi),
        int,
    }
}

fn vec3(v: &Value) -> Option<[f64; 3]> {
    match v {
        Value::Vector(x) => Some(*x),
        _ => None,
    }
}

fn str_of(v: &Value) -> Option<&str> {
    match v {
        Value::Str(s) | Value::IStr(s) => Some(s),
        _ => None,
    }
}

fn f2v(x: f64) -> Value {
    Value::Float(x)
}

/// `a == b` for `isinarray` / `arrayremovevalue`: numbers numerically, strings, hashes,
/// vectors, objects by identity; `None` when abstract.
fn same(a: &Value, b: &Value) -> Option<bool> {
    if a.is_abstract() || b.is_abstract() {
        return None;
    }
    if let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) {
        return Some(x == y);
    }
    Some(match (a, b) {
        (Value::Undefined, Value::Undefined) => true,
        (Value::Str(x), Value::Str(y)) | (Value::IStr(x), Value::IStr(y)) => x == y,
        (Value::Hash(x), Value::Hash(y)) => x == y,
        (Value::Vector(x), Value::Vector(y)) => x == y,
        (Value::Func(x), Value::Func(y)) => x == y,
        _ => match (a.object_id(), b.object_id()) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
    })
}

fn arr(v: &Value) -> Option<std::cell::Ref<'_, GscArray>> {
    match v {
        Value::Array(a) => Some(a.borrow()),
        _ => None,
    }
}

fn new_array(a: GscArray) -> Value {
    Value::Array(Rc::new(RefCell::new(a)))
}

fn array_of(values: impl IntoIterator<Item = Value>) -> Value {
    new_array(GscArray::from_values(values))
}

/// What a stub computed: a value, an unknown reason (logged), or "not mine".
enum Out {
    V(Value),
    U(String),
    No,
}

fn v(x: Value) -> Out {
    Out::V(x)
}

/// Call the builtin `name` (lower-case) with `self_obj` (method call) and `args`.
pub fn call_builtin(
    name: &str,
    self_obj: Option<&Value>,
    args: &[Value],
    ctx: &mut BuiltinCtx,
) -> BuiltinResult {
    let out = match stub(name, self_obj, args, ctx) {
        Out::No => match self_obj.and_then(|o| method_field(name, o)) {
            Some(x) => Out::V(x),
            None => {
                let mapped = METHOD_FIELDS.iter().find(|(m, _)| *m == name);
                let label = self_obj
                    .and_then(Value::fields)
                    .map(|f| f.borrow().label.to_string());
                match (mapped, label) {
                    (Some((_, fields)), Some(l)) => Out::U(format!(
                        "builtin {name} on {l}: field {} not given",
                        fields[0]
                    )),
                    _ if mapped.is_some() || ctx.is_engine_builtin(name) => {
                        Out::U(format!("builtin {name}"))
                    }
                    _ => Out::No,
                }
            }
        },
        o => o,
    };
    match out {
        Out::V(x) => BuiltinResult::Value(x),
        Out::U(why) => {
            ctx.note_unknown(&why);
            BuiltinResult::Unknown(why)
        }
        Out::No => BuiltinResult::NotABuiltin,
    }
}

/// A method answered from a field the input object has (`METHOD_FIELDS`, or a field named
/// like the method).
fn method_field(name: &str, obj: &Value) -> Option<Value> {
    let f = obj.fields()?.borrow();
    let mapped = METHOD_FIELDS
        .iter()
        .find(|(m, _)| *m == name)
        .map_or(&[][..], |(_, f)| *f);
    mapped
        .iter()
        .chain(std::iter::once(&name))
        .find_map(|k| f.map.get(*k).cloned())
}

fn stub(name: &str, self_obj: Option<&Value>, args: &[Value], ctx: &mut BuiltinCtx) -> Out {
    if !is_stubbed(name) {
        return Out::No;
    }
    match name {
        // Output, assertions, sound and effects: no value, nothing the simulation needs.
        "println"
        | "iprintln"
        | "iprintlnbold"
        | "print"
        | "logprint"
        | "assert"
        | "assertex"
        | "assertmsg"
        | "earthquake"
        | "playfx"
        | "playfxontag"
        | "playlocalsound"
        | "playrumbleonentity"
        | "playsound"
        | "playsoundatposition" => v(Value::Undefined),
        "gettime" | "getrealtime" => v(Value::Int(ctx.now_ms as i64)),
        "spawnstruct" => v(Value::new_struct("struct")),
        "isdefined" | "isint" | "isfloat" | "isstring" | "isistring" | "isarray" | "isstruct"
        | "isvec" | "isvector" | "isfunctionptr" | "ishash" | "isentity" | "isplayer" => {
            type_check(name, arg(args, 0))
        }
        "isalive" => isalive(self_obj.unwrap_or(arg(args, 0))),
        "getdvar" | "getdvarint" | "getdvarfloat" | "getdvarstring" => getdvar(name, args, ctx),
        "setdvar" => {
            if let Some(n) = str_of(arg(args, 0)) {
                ctx.dvars
                    .insert(n.to_ascii_lowercase(), arg(args, 1).clone());
            }
            v(Value::Undefined)
        }
        "getent" | "getentarray" | "getstruct" | "getstructarray" => ents(name, args, ctx),
        "getplayers" | "get_players" => getplayers(name, args, ctx),
        "randomint" | "randomintrange" | "randomfloat" | "randomfloatrange" => {
            random(name, args, ctx)
        }
        "arrayrandomize" => shuffle(name, args, ctx),
        _ => match unknown_arg(args) {
            Some(u) => v(u),
            None => pure(name, args),
        },
    }
}

fn type_check(name: &str, x: &Value) -> Out {
    if x.is_unknown() {
        return v(x.clone());
    }
    let b = |c: bool| v(Value::bool(c));
    match name {
        "isdefined" => b(!matches!(x, Value::Undefined)),
        "isint" => b(matches!(x, Value::Int(_) | Value::Range { int: true, .. })),
        "isfloat" => b(matches!(
            x,
            Value::Float(_) | Value::Range { int: false, .. }
        )),
        "isstring" => b(matches!(x, Value::Str(_))),
        "isistring" => b(matches!(x, Value::IStr(_))),
        "isarray" => b(matches!(x, Value::Array(_))),
        "isstruct" => b(matches!(x, Value::Struct(_))),
        "isvec" | "isvector" => b(matches!(x, Value::Vector(_))),
        "isfunctionptr" => b(matches!(x, Value::Func(_))),
        "ishash" => b(matches!(x, Value::Hash(_))),
        // isentity / isplayer: an open struct stands for a game object of unknown kind.
        _ => match x {
            Value::Entity(_, k) => b(name == "isentity" || *k == EntityKind::Player),
            Value::Struct(f) if f.borrow().open => Out::U(format!(
                "builtin {name}({}): the object's kind is not given",
                f.borrow().label
            )),
            _ => b(false),
        },
    }
}

fn isalive(obj: &Value) -> Out {
    if obj.is_unknown() {
        return v(obj.clone());
    }
    let Some(f) = obj.fields() else {
        return v(Value::bool(false));
    };
    let f = f.borrow();
    if let Some(x) = f.map.get("isalive") {
        return v(x.clone());
    }
    match f.map.get("health").and_then(Value::as_f64) {
        Some(h) => v(Value::bool(h > 0.0)),
        None => Out::U(format!(
            "builtin isalive({}): neither isalive nor health given",
            f.label
        )),
    }
}

fn getdvar(name: &str, args: &[Value], ctx: &BuiltinCtx) -> Out {
    let Some(dvar) = str_of(arg(args, 0)) else {
        return match unknown_arg(args) {
            Some(u) => v(u),
            None => Out::U(format!("builtin {name}: dvar name not a string")),
        };
    };
    let Some(val) = ctx.dvars.get(&dvar.to_ascii_lowercase()) else {
        return Out::U(format!("builtin {name}(\"{dvar}\"): dvar not given"));
    };
    let parse = |s: &str| s.trim().parse::<f64>().ok();
    match (name, val) {
        ("getdvarint", Value::Float(f)) => v(Value::Int(f.trunc() as i64)),
        ("getdvarint", Value::Str(s)) => v(Value::Int(parse(s).map_or(0, |f| f.trunc() as i64))),
        ("getdvarfloat", Value::Int(i)) => v(Value::Float(*i as f64)),
        ("getdvarfloat", Value::Str(s)) => v(Value::Float(parse(s).unwrap_or(0.0))),
        ("getdvar" | "getdvarstring", Value::Int(i)) => v(Value::str(&i.to_string())),
        ("getdvar" | "getdvarstring", Value::Float(f)) => v(Value::str(&f.to_string())),
        _ => v(val.clone()),
    }
}

/// `getent(value, key)` and friends: `inputs.ents["<key>=<value>"]` (`"*"` without arguments).
fn ents(name: &str, args: &[Value], ctx: &BuiltinCtx) -> Out {
    if let Some(u) = unknown_arg(args) {
        return v(u);
    }
    let single = matches!(name, "getent" | "getstruct");
    let (key, shown) = match (str_of(arg(args, 0)), str_of(arg(args, 1))) {
        (Some(value), Some(key)) => (
            format!("{}={value}", key.to_ascii_lowercase()),
            format!("builtin {name}(\"{value}\", \"{key}\")"),
        ),
        _ if args.is_empty() => ("*".to_owned(), format!("builtin {name}()")),
        _ => return Out::U(format!("builtin {name}: arguments not strings")),
    };
    let list = ctx.inputs.ents.get(&key).or_else(|| {
        ctx.inputs
            .ents
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&key))
            .map(|(_, l)| l)
    });
    match list {
        None => Out::U(format!("{shown}: not given in ents[\"{key}\"]")),
        Some(l) if single => v(l.first().cloned().unwrap_or(Value::Undefined)),
        Some(l) => v(array_of(l.iter().cloned())),
    }
}

fn getplayers(name: &str, args: &[Value], ctx: &mut BuiltinCtx) -> Out {
    let Some(p) = &ctx.inputs.players else {
        return Out::U(format!("builtin {name}: players not given"));
    };
    if ctx.players.is_empty() {
        ctx.players = players_from_inputs(p);
    }
    let team = arg(args, 0);
    if matches!(team, Value::Undefined) {
        return v(array_of(ctx.players.iter().cloned()));
    }
    let mut out = Vec::new();
    for pl in &ctx.players {
        let t = pl
            .fields()
            .map_or(Value::Undefined, |f| f.borrow().get("team"));
        match same(&t, team) {
            Some(true) => out.push(pl.clone()),
            Some(false) => {}
            None => {
                return Out::U(format!(
                    "builtin {name}({}): a player's team not given",
                    display(team)
                ))
            }
        }
    }
    v(array_of(out))
}

fn random(name: &str, args: &[Value], ctx: &mut BuiltinCtx) -> Out {
    if let Some(u) = unknown_arg(args) {
        return v(u);
    }
    let int = name.starts_with("randomint");
    let (lo, hi) = if name.ends_with("range") {
        match (num(arg(args, 0)), num(arg(args, 1))) {
            (Some(a), Some(b)) => (bounds(a).0, bounds(b).1),
            _ => return Out::U(format!("builtin {name}: arguments not numbers")),
        }
    } else {
        match num(arg(args, 0)) {
            Some(n) => (0.0, bounds(n).1),
            None => return Out::U(format!("builtin {name}: argument not a number")),
        }
    };
    // randomint(n) is in [0, n-1], randomintrange(a, b) in [a, b-1].
    let (lo, hi) = if int {
        (lo.trunc(), (hi.trunc() - 1.0).max(lo.trunc()))
    } else {
        (lo, hi)
    };
    match &mut ctx.rng {
        Some(r) if int => v(Value::Int(lo as i64 + r.below(hi as i64 - lo as i64 + 1))),
        Some(r) => v(Value::Float(lo + r.unit() * (hi - lo))),
        None => v(range(lo, hi, int)),
    }
}

/// `arrayrandomize(a)`: a new array of `a`'s values in a random order, keys 0..n (Fisher-Yates
/// with the request's rng). Without a seed the order is unknown, unless it cannot matter (at
/// most one value).
fn shuffle(name: &str, args: &[Value], ctx: &mut BuiltinCtx) -> Out {
    let a0 = arg(args, 0);
    if a0.is_unknown() {
        return v(a0.clone());
    }
    let Some(a) = arr(a0) else {
        return array_expected(name, a0);
    };
    let mut vals: Vec<Value> = a.entries.values().cloned().collect();
    drop(a);
    match &mut ctx.rng {
        _ if vals.len() <= 1 => {}
        Some(r) => {
            for i in (1..vals.len()).rev() {
                let j = r.below(i as i64 + 1) as usize;
                vals.swap(i, j);
            }
        }
        None => {
            return Out::U(format!(
                "builtin {name}: the order is random (give a seed, or runs for a distribution)"
            ))
        }
    }
    v(new_array(GscArray::from_values(vals)))
}

/// A monotone non-decreasing `f` over a number or interval; `keep_int`: an int input gives an
/// int.
fn monotone(x: &Value, f: impl Fn(f64) -> f64, keep_int: bool) -> Option<Value> {
    Some(match num(x)? {
        Num::Int(i) if keep_int => Value::Int(f(i as f64) as i64),
        Num::Int(i) => f2v(f(i as f64)),
        Num::Float(x) => f2v(f(x)),
        Num::Range { lo, hi, int } => range(f(lo), f(hi), int && keep_int),
    })
}

fn not_number(name: &str, x: &Value) -> Out {
    Out::U(format!(
        "builtin {name}: argument is {} ({})",
        x.type_name(),
        display(x)
    ))
}

/// Pure functions of concrete (or ranged) arguments, no Unknown among them.
fn pure(name: &str, args: &[Value]) -> Out {
    let a0 = arg(args, 0);
    let a1 = arg(args, 1);
    let num_or = |x: Option<Value>| x.map_or_else(|| not_number(name, a0), Out::V);
    match name {
        "abs" => num_or(num(a0).map(|n| match n {
            Num::Int(i) => Value::Int(i.abs()),
            Num::Float(f) => f2v(f.abs()),
            Num::Range { lo, hi, int } if lo >= 0.0 => range(lo, hi, int),
            Num::Range { lo, hi, int } if hi <= 0.0 => range(-hi, -lo, int),
            Num::Range { lo, hi, int } => range(0.0, hi.max(-lo), int),
        })),
        "int" => match a0 {
            Value::Str(s) => v(Value::Int(int_prefix(s))),
            _ => num_or(monotone(a0, f64::trunc, true).map(|x| match x {
                Value::Float(f) => Value::Int(f as i64),
                Value::Range { lo, hi, .. } => range(lo, hi, true),
                x => x,
            })),
        },
        "float" => match a0 {
            Value::Str(s) => v(f2v(s.trim().parse().unwrap_or(0.0))),
            _ => num_or(monotone(a0, |x| x, false)),
        },
        "floor" => num_or(monotone(a0, f64::floor, true)),
        "ceil" => num_or(monotone(a0, f64::ceil, true)),
        "round" => num_or(monotone(a0, f64::round, true)),
        "sqrt" => num_or(monotone(a0, f64::sqrt, false)),
        "sin" | "cos" | "tan" | "asin" | "acos" | "atan" => trig(name, a0),
        "pow" => match (num(a0), num(a1)) {
            (Some(Num::Int(a)), Some(Num::Int(b))) if (0..=62).contains(&b) => v(a
                .checked_pow(b as u32)
                .map_or_else(|| f2v((a as f64).powi(b as i32)), Value::Int)),
            (Some(Num::Range { .. }), _) | (_, Some(Num::Range { .. })) => {
                Out::U("builtin pow of a range".to_owned())
            }
            (Some(a), Some(b)) => v(f2v(bounds(a).0.powf(bounds(b).0))),
            _ => not_number(name, a0),
        },
        "min" | "max" => min_max(name, a0, a1),
        "clamp" => clamp(a0, a1, arg(args, 2)),
        "array" => v(array_of(args.iter().cloned())),
        "getarraykeys" | "getfirstarraykey" | "getlastarraykey" | "getnextarraykey" => {
            array_keys(name, a0, a1)
        }
        "isinarray" | "arraycontains" | "arrayremovevalue" | "arrayremoveindex"
        | "arraycombine" => arrays(name, args),
        "tolower" | "toupper" | "getsubstr" | "strtok" | "issubstr" | "strstartswith"
        | "strendswith" => strings(name, args),
        _ => vectors(name, args),
    }
}

fn trig(name: &str, a0: &Value) -> Out {
    let deg = std::f64::consts::PI / 180.0;
    match num(a0) {
        // GSC angles are in degrees.
        Some(Num::Range { .. }) if matches!(name, "sin" | "cos") => v(range(-1.0, 1.0, false)),
        Some(Num::Range { .. }) => Out::U(format!("builtin {name} of a range")),
        Some(n) => {
            let x = bounds(n).0;
            v(f2v(match name {
                "sin" => (x * deg).sin(),
                "cos" => (x * deg).cos(),
                "tan" => (x * deg).tan(),
                "asin" => x.asin() / deg,
                "acos" => x.acos() / deg,
                _ => x.atan() / deg,
            }))
        }
        None => not_number(name, a0),
    }
}

fn min_max(name: &str, a0: &Value, a1: &Value) -> Out {
    let (Some(a), Some(b)) = (num(a0), num(a1)) else {
        return not_number(name, if num(a0).is_none() { a0 } else { a1 });
    };
    let ((al, ah), (bl, bh)) = (bounds(a), bounds(b));
    let min = name == "min";
    let pick = |x: f64, y: f64| if min { x.min(y) } else { x.max(y) };
    match (a, b) {
        (Num::Range { .. }, _) | (_, Num::Range { .. }) => {
            v(range(pick(al, bl), pick(ah, bh), is_int(a) && is_int(b)))
        }
        // The chosen argument, with its type.
        _ if (min && al <= bl) || (!min && al >= bl) => v(a0.clone()),
        _ => v(a1.clone()),
    }
}

fn clamp(a0: &Value, a1: &Value, a2: &Value) -> Out {
    let (Some(x), Some(lo), Some(hi)) = (num(a0), num(a1), num(a2)) else {
        return not_number("clamp", a0);
    };
    let (xl, xh) = bounds(x);
    let (l, h) = (bounds(lo).0, bounds(hi).1);
    match x {
        Num::Range { int, .. } => {
            let c = |y: f64| y.max(l).min(h);
            v(range(c(xl), c(xh), int))
        }
        _ if xl < l => v(a1.clone()),
        _ if xl > h => v(a2.clone()),
        _ => v(a0.clone()),
    }
}

fn array_keys(name: &str, a0: &Value, a1: &Value) -> Out {
    let Some(a) = arr(a0) else {
        return array_expected(name, a0);
    };
    let keys = a.keys();
    let key = |k: Option<&Key>| k.map_or(Value::Undefined, Key::to_value);
    v(match name {
        "getarraykeys" => array_of(keys.iter().map(Key::to_value)),
        "getfirstarraykey" => key(keys.first()),
        "getlastarraykey" => key(keys.last()),
        _ => key(Key::from_value(a1).and_then(|k| {
            let i = keys.iter().position(|x| *x == k)?;
            keys.get(i + 1)
        })),
    })
}

fn flag(x: &Value) -> bool {
    truth(x) == Truth::True
}

fn arrays(name: &str, args: &[Value]) -> Out {
    let (a0, a1) = (arg(args, 0), arg(args, 1));
    let Some(a) = arr(a0) else {
        return array_expected(name, a0);
    };
    let abstract_cmp = || Out::U(format!("builtin {name}: an abstract value compared"));
    match name {
        "isinarray" | "arraycontains" => {
            let mut unknown = false;
            for x in a.entries.values() {
                match same(x, a1) {
                    Some(true) => return v(Value::bool(true)),
                    Some(false) => {}
                    None => unknown = true,
                }
            }
            if unknown {
                abstract_cmp()
            } else {
                v(Value::bool(false))
            }
        }
        "arrayremovevalue" | "arrayremoveindex" => {
            let keep_keys = flag(arg(args, 2));
            let key = Key::from_value(a1);
            let mut out = GscArray::new();
            for (k, x) in &a.entries {
                let drop = if name == "arrayremoveindex" {
                    key.as_ref() == Some(k)
                } else {
                    match same(x, a1) {
                        Some(b) => b,
                        None => return abstract_cmp(),
                    }
                };
                if !drop {
                    push_kept(&mut out, k, x, keep_keys);
                }
            }
            v(new_array(out))
        }
        _ => {
            // arraycombine(a, b, allow_dupes, keep_keys)
            let Some(b) = arr(a1) else {
                return array_expected(name, a1);
            };
            let dupes = truth(arg(args, 2)) != Truth::False;
            let keep_keys = flag(arg(args, 3));
            let mut out = GscArray::new();
            for (k, x) in &a.entries {
                push_kept(&mut out, k, x, keep_keys);
            }
            for (k, x) in &b.entries {
                if !dupes {
                    let seen: Option<Vec<bool>> =
                        out.entries.values().map(|y| same(x, y)).collect();
                    match seen {
                        Some(m) if m.contains(&true) => continue,
                        Some(_) => {}
                        None => return abstract_cmp(),
                    }
                }
                push_kept(&mut out, k, x, keep_keys);
            }
            v(new_array(out))
        }
    }
}

fn strings(name: &str, args: &[Value]) -> Out {
    let (a0, a1) = (arg(args, 0), arg(args, 1));
    let Some(s) = str_of(a0) else {
        return string_expected(name, a0);
    };
    match name {
        "tolower" => v(Value::str(&s.to_lowercase())),
        "toupper" => v(Value::str(&s.to_uppercase())),
        "getsubstr" => {
            let Some(start) = a1.as_f64() else {
                return not_number(name, a1);
            };
            let chars: Vec<char> = s.chars().collect();
            let start = (start.max(0.0) as usize).min(chars.len());
            let end = arg(args, 2)
                .as_f64()
                .map_or(chars.len(), |e| e.max(0.0) as usize)
                .clamp(start, chars.len());
            v(Value::str(&chars[start..end].iter().collect::<String>()))
        }
        _ => {
            let Some(t) = str_of(a1) else {
                return string_expected(name, a1);
            };
            v(match name {
                "strtok" => array_of(
                    s.split(|c| t.contains(c))
                        .filter(|t| !t.is_empty())
                        .map(Value::str),
                ),
                "issubstr" => Value::bool(s.contains(t)),
                "strstartswith" => Value::bool(s.starts_with(t)),
                _ => Value::bool(s.ends_with(t)),
            })
        }
    }
}

fn vectors(name: &str, args: &[Value]) -> Out {
    let (a0, a1) = (arg(args, 0), arg(args, 1));
    let deg = std::f64::consts::PI / 180.0;
    let two = || Some((vec3(a0)?, vec3(a1)?));
    let r = match name {
        "distance" | "distance2d" | "distancesquared" | "distance2dsquared" => {
            two().map(|(a, b)| f2v(len_of(name, [a[0] - b[0], a[1] - b[1], a[2] - b[2]])))
        }
        "length" | "lengthsquared" | "length2d" | "length2dsquared" => {
            vec3(a0).map(|a| f2v(len_of(name, a)))
        }
        "vectornormalize" => vec3(a0).map(|a| {
            let l = len_of("length", a);
            Value::Vector(if l == 0.0 {
                [0.0; 3]
            } else {
                [a[0] / l, a[1] / l, a[2] / l]
            })
        }),
        "vectordot" => two().map(|(a, b)| f2v(a[0] * b[0] + a[1] * b[1] + a[2] * b[2])),
        "vectorcross" => two().map(|(a, b)| {
            Value::Vector([
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ])
        }),
        "vectorscale" => vec3(a0)
            .zip(a1.as_f64())
            .map(|(a, s)| Value::Vector([a[0] * s, a[1] * s, a[2] * s])),
        "anglestoforward" | "anglestoright" | "anglestoup" => {
            vec3(a0).map(|a| Value::Vector(angle_vector(name, a)))
        }
        "vectortoangles" => vec3(a0).map(|a| {
            let norm = |x: f64| (x / deg).rem_euclid(360.0);
            let yaw = norm(a[1].atan2(a[0]));
            let pitch = norm((-a[2]).atan2(a[0].hypot(a[1])));
            Value::Vector([pitch, yaw, 0.0])
        }),
        _ => return Out::No,
    };
    match r {
        Some(x) => v(x),
        None if args.iter().any(|a| matches!(a, Value::Range { .. })) => {
            Out::U(format!("builtin {name} of a range"))
        }
        None => Out::U(format!("builtin {name}: arguments are not vectors")),
    }
}

/// Keep `k => x` in `out`: int keys renumbered (appended) unless `keep_keys`, string keys kept.
fn push_kept(out: &mut GscArray, k: &Key, x: &Value, keep_keys: bool) {
    match k {
        Key::Int(_) if !keep_keys => {
            let n = out.len() as i64;
            out.set(Key::Int(n), x.clone());
        }
        _ => out.set(k.clone(), x.clone()),
    }
}

/// `int("12abc")`: the leading integer, 0 when none.
fn int_prefix(s: &str) -> i64 {
    let t = s.trim_start();
    let end = t
        .char_indices()
        .take_while(|&(i, c)| c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+')))
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    t[..end].parse().unwrap_or(0)
}

fn len_of(name: &str, d: [f64; 3]) -> f64 {
    let flat = name.contains("2d");
    let sq = d[0] * d[0] + d[1] * d[1] + if flat { 0.0 } else { d[2] * d[2] };
    if name.ends_with("squared") {
        sq
    } else {
        sq.sqrt()
    }
}

/// `anglestoforward/right/up` of (pitch, yaw, roll) in degrees.
fn angle_vector(name: &str, a: [f64; 3]) -> [f64; 3] {
    let r = std::f64::consts::PI / 180.0;
    let (sp, cp) = (a[0] * r).sin_cos();
    let (sy, cy) = (a[1] * r).sin_cos();
    let (sr, cr) = (a[2] * r).sin_cos();
    match name {
        "anglestoforward" => [cp * cy, cp * sy, -sp],
        "anglestoright" => [-sr * sp * cy + cr * sy, -sr * sp * sy - cr * cy, -sr * cp],
        _ => [cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp],
    }
}

fn array_expected(name: &str, x: &Value) -> Out {
    Out::U(format!(
        "builtin {name}: argument is {}, not an array",
        x.type_name()
    ))
}

fn string_expected(name: &str, x: &Value) -> Out {
    Out::U(format!(
        "builtin {name}: argument is {}, not a string",
        x.type_name()
    ))
}
