//! The value model: what a GSC expression evaluates to in the simulator, including the abstract
//! values ([`Value::Range`], [`Value::Unknown`]) that stand for what the engine would provide.
//!
//! Owner: task A. See `DESIGN.md` ("Value model") for the semantics each operation must match.
//!
//! GSC has no boolean type: `true`/`false` are `Int(1)`/`Int(0)`, and comparisons give `Int`.
//! Arrays and structs are shared by reference (`Rc<RefCell<..>>`): the VM is single-threaded.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use gsc_sema::DefId;
use indexmap::IndexMap;

/// A GSC value.
#[derive(Clone)]
pub enum Value {
    Undefined,
    Int(i64),
    Float(f64),
    Str(Rc<str>),
    /// A localized string (`&"MENU_X"`): compares and prints as its reference.
    IStr(Rc<str>),
    /// A hash literal (`#"name"`) or a hashed identifier, already hashed with the game's scheme.
    Hash(u64),
    Vector([f64; 3]),
    /// An ordered map with int and string keys (insertion order kept).
    Array(Rc<RefCell<GscArray>>),
    /// A struct, or one of `level`, `game`, `anim`, `world`: fields by lower-case name.
    Struct(Rc<RefCell<Fields>>),
    /// An entity stub (player, actor, script_model...): fields by lower-case name.
    Entity(Rc<RefCell<Fields>>, EntityKind),
    /// `&name`, `&ns::name`, a builtin pointer.
    Func(FuncRef),
    /// Abstract number in `[lo, hi]` (both inclusive); `int`: only integers. `randomint(10)` is
    /// `Range { lo: 0.0, hi: 9.0, int: true }`.
    Range {
        lo: f64,
        hi: f64,
        int: bool,
    },
    /// A value the simulator cannot know, with the reason.
    Unknown(Rc<Unknown>),
}

/// Why a value is unknown: "builtin getdvarint", "level.foo not set by the simulated code nor
/// given as input"... Joined with "; " when an operation combines two unknowns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unknown {
    pub why: String,
}

/// The truth of a condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Truth {
    True,
    False,
    Unknown,
}

impl Truth {
    pub fn from_bool(b: bool) -> Truth {
        if b {
            Truth::True
        } else {
            Truth::False
        }
    }
}

/// Binary operators. `And`/`Or` are lowered to jumps by `lower.rs` (short-circuit) but are
/// accepted by [`binary`] for constant folding (`consts.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `===` (T8+: same type and value)
    StrictEq,
    /// `!==`
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    /// `&&`
    And,
    /// `||`
    Or,
}

impl BinOp {
    /// The operator as written in GSC.
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::StrictEq => "===",
            BinOp::StrictNe => "!==",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
        }
    }
}

/// Unary operators. `++`/`--` are lowered to `Const(1)` + `Bin(Add/Sub)` + store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnOp {
    /// `!x`: 0/1.
    Not,
    /// `~x`
    BitNot,
    /// `-x`
    Neg,
    /// `+x`
    Plus,
}

/// How `int / int` behaves (open question in DESIGN.md: the default is truncation toward zero;
/// a request can switch it, and the report says when it mattered).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IntDivision {
    #[default]
    Truncate,
    /// `5 / 2 == 2.5`
    Float,
}

/// Per-game or per-request semantic switches for the operators.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Semantics {
    pub int_division: IntDivision,
}

/// An array key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Int(i64),
    Str(Rc<str>),
    /// T8+ arrays keyed by hash.
    Hash(u64),
}

impl Key {
    /// The key as a value (for `foreach (k, v in a)` and `getarraykeys`).
    pub fn to_value(&self) -> Value {
        match self {
            Key::Int(i) => Value::Int(*i),
            Key::Str(s) => Value::Str(s.clone()),
            Key::Hash(h) => Value::Hash(*h),
        }
    }

    /// The key a value indexes with: ints, strings, hashes; `None` for anything else (the VM
    /// reports it).
    pub fn from_value(v: &Value) -> Option<Key> {
        match v {
            Value::Int(i) => Some(Key::Int(*i)),
            Value::Str(s) | Value::IStr(s) => Some(Key::Str(s.clone())),
            Value::Hash(h) => Some(Key::Hash(*h)),
            _ => None,
        }
    }
}

/// A GSC array: an ordered map, int and string keys, insertion order kept. `a[a.size] = x`
/// appends; `.size` is the number of entries.
#[derive(Clone, Debug, Default)]
pub struct GscArray {
    pub entries: IndexMap<Key, Value>,
}

impl GscArray {
    pub fn new() -> GscArray {
        GscArray::default()
    }

    /// An array of `values` under keys 0..n.
    pub fn from_values(values: impl IntoIterator<Item = Value>) -> GscArray {
        GscArray {
            entries: values
                .into_iter()
                .enumerate()
                .map(|(i, v)| (Key::Int(i as i64), v))
                .collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The value at `k`, `Undefined` when absent (engine behaviour).
    pub fn get(&self, k: &Key) -> Value {
        self.entries.get(k).cloned().unwrap_or(Value::Undefined)
    }

    /// Set `k`; setting `Undefined` removes the entry (engine behaviour), keeping the order of
    /// the others.
    pub fn set(&mut self, k: Key, v: Value) {
        if matches!(v, Value::Undefined) {
            self.entries.shift_remove(&k);
        } else {
            self.entries.insert(k, v);
        }
    }

    /// The keys in iteration order (`getarraykeys`, `foreach`).
    pub fn keys(&self) -> Vec<Key> {
        self.entries.keys().cloned().collect()
    }
}

/// The fields of a struct or entity, by lower-case name, in write order.
#[derive(Clone, Debug, Default)]
pub struct Fields {
    pub map: IndexMap<Rc<str>, Value>,
    /// An "open" object stands for a game object only partly given as input (`level`, `self`,
    /// players): a field never set nor given reads as Unknown, not Undefined. Objects created by
    /// the simulated code (`spawnstruct()`, `{}`) are closed.
    pub open: bool,
    /// How to name the object in messages ("level", "self", "players[0]", "struct@line 12").
    pub label: Rc<str>,
}

impl Fields {
    /// A closed object (created by the simulated code).
    pub fn closed(label: &str) -> Fields {
        Fields {
            map: IndexMap::new(),
            open: false,
            label: label.into(),
        }
    }

    /// An open object (a game object given, partly, as input).
    pub fn open(label: &str) -> Fields {
        Fields {
            map: IndexMap::new(),
            open: true,
            label: label.into(),
        }
    }

    /// Read a field (name already lower-case). Absent: Undefined on a closed object, Unknown on
    /// an open one ("<label>.<name> not set by the simulated code nor given as input").
    pub fn get(&self, name: &str) -> Value {
        match self.map.get(name) {
            Some(v) => v.clone(),
            None if self.open => Value::unknown(format!(
                "{}.{name} not set by the simulated code nor given as input",
                self.label
            )),
            None => Value::Undefined,
        }
    }

    /// Write a field (name already lower-case). Writing `Undefined` keeps the entry, so an open
    /// object then reads Undefined rather than Unknown.
    pub fn set(&mut self, name: Rc<str>, v: Value) {
        self.map.insert(name, v);
    }
}

/// What a function pointer points to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FuncRef {
    /// A script function, resolved.
    Script { def: DefId, name: Rc<str> },
    /// A builtin (`&getdvarint`, rare but legal).
    Builtin(Rc<str>),
    /// `&name` / `&ns::name` that the linker did not resolve (calling it gives Unknown).
    Unresolved { ns: Option<Rc<str>>, name: Rc<str> },
}

impl FuncRef {
    /// The name as written (`ns::name` when qualified).
    pub fn name(&self) -> String {
        match self {
            FuncRef::Script { name, .. } | FuncRef::Builtin(name) => name.to_string(),
            FuncRef::Unresolved { ns: Some(ns), name } => format!("{ns}::{name}"),
            FuncRef::Unresolved { ns: None, name } => name.to_string(),
        }
    }
}

/// The kind of an entity stub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntityKind {
    Player,
    Actor,
    ScriptModel,
    ScriptOrigin,
    Trigger,
    Vehicle,
    /// Any other classname.
    Other(Rc<str>),
}

impl EntityKind {
    pub fn name(&self) -> &str {
        match self {
            EntityKind::Player => "player",
            EntityKind::Actor => "actor",
            EntityKind::ScriptModel => "script_model",
            EntityKind::ScriptOrigin => "script_origin",
            EntityKind::Trigger => "trigger",
            EntityKind::Vehicle => "vehicle",
            EntityKind::Other(s) => s,
        }
    }
}

impl Value {
    /// An Unknown with its reason.
    pub fn unknown(why: impl Into<String>) -> Value {
        Value::Unknown(Rc::new(Unknown { why: why.into() }))
    }

    /// `true`/`false` as GSC ints.
    pub fn bool(b: bool) -> Value {
        Value::Int(b as i64)
    }

    pub fn str(s: &str) -> Value {
        Value::Str(s.into())
    }

    /// A new empty closed array.
    pub fn new_array() -> Value {
        Value::Array(Rc::new(RefCell::new(GscArray::new())))
    }

    /// A new closed struct (`spawnstruct()`, `{}`).
    pub fn new_struct(label: &str) -> Value {
        Value::Struct(Rc::new(RefCell::new(Fields::closed(label))))
    }

    /// A new open object standing for a game object (`level`, `self`, a player).
    pub fn new_open(label: &str) -> Value {
        Value::Struct(Rc::new(RefCell::new(Fields::open(label))))
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Value::Unknown(_))
    }

    /// Unknown or Range: a value that is not a single concrete one.
    pub fn is_abstract(&self) -> bool {
        matches!(self, Value::Unknown(_) | Value::Range { .. })
    }

    /// The reason, for an Unknown.
    pub fn why(&self) -> Option<&str> {
        match self {
            Value::Unknown(u) => Some(&u.why),
            _ => None,
        }
    }

    /// Identity of a reference value (array, struct, entity): the key the VM uses for events
    /// (`ent notify`, `ent waittill`, `ent endon`) and for `==` between objects.
    pub fn object_id(&self) -> Option<usize> {
        match self {
            Value::Array(a) => Some(Rc::as_ptr(a) as *const () as usize),
            Value::Struct(s) | Value::Entity(s, _) => Some(Rc::as_ptr(s) as *const () as usize),
            _ => None,
        }
    }

    /// The fields of a struct or entity.
    pub fn fields(&self) -> Option<&Rc<RefCell<Fields>>> {
        match self {
            Value::Struct(f) | Value::Entity(f, _) => Some(f),
            _ => None,
        }
    }

    /// The number, for Int and Float.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }

    /// The type name as GSC reports it (`typeof`/`isdefined` messages): "undefined", "int",
    /// "float", "string", "istring", "hash", "vector", "array", "struct", "entity", "function",
    /// and "range"/"unknown" for the abstract values.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Undefined => "undefined",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Str(_) => "string",
            Value::IStr(_) => "istring",
            Value::Hash(_) => "hash",
            Value::Vector(_) => "vector",
            Value::Array(_) => "array",
            Value::Struct(_) => "struct",
            Value::Entity(..) => "entity",
            Value::Func(_) => "function",
            Value::Range { .. } => "range",
            Value::Unknown(_) => "unknown",
        }
    }
}

/// A copy of `v` whose arrays, structs and entities are new objects (fields copied deeply), so
/// that a run cannot change the request it came from. `memo` (old object id -> copy) keeps
/// sharing and cycles: an object reached twice is copied once (`self` = `players[0]` stays one
/// object). Other values are cloned.
pub fn deep_copy(v: &Value, memo: &mut std::collections::HashMap<usize, Value>) -> Value {
    let Some(id) = v.object_id() else {
        return v.clone();
    };
    if let Some(c) = memo.get(&id) {
        return c.clone();
    }
    match v {
        Value::Array(a) => {
            let new = Rc::new(RefCell::new(GscArray::new()));
            memo.insert(id, Value::Array(new.clone()));
            let entries: Vec<(Key, Value)> = a
                .borrow()
                .entries
                .iter()
                .map(|(k, x)| (k.clone(), x.clone()))
                .collect();
            let entries = entries
                .into_iter()
                .map(|(k, x)| (k, deep_copy(&x, memo)))
                .collect();
            new.borrow_mut().entries = entries;
            Value::Array(new)
        }
        Value::Struct(f) | Value::Entity(f, _) => {
            let (open, label, map) = {
                let f = f.borrow();
                (f.open, f.label.clone(), f.map.clone())
            };
            let new = Rc::new(RefCell::new(Fields {
                map: IndexMap::new(),
                open,
                label,
            }));
            let copy = match v {
                Value::Entity(_, k) => Value::Entity(new.clone(), k.clone()),
                _ => Value::Struct(new.clone()),
            };
            memo.insert(id, copy.clone());
            let map = map
                .into_iter()
                .map(|(k, x)| (k, deep_copy(&x, memo)))
                .collect();
            new.borrow_mut().map = map;
            copy
        }
        _ => v.clone(),
    }
}

/// Longest reason an Unknown keeps after joins (chars); longer ones end with "...".
pub const WHY_CAP: usize = 300;

fn cap_why(s: String) -> String {
    if s.chars().count() <= WHY_CAP {
        return s;
    }
    let mut t: String = s.chars().take(WHY_CAP - 3).collect();
    t.push_str("...");
    t
}

/// The reasons of two unknowns joined with "; " (no repeats, capped at [`WHY_CAP`]).
pub fn join_why(a: &str, b: &str) -> String {
    if a == b || b.is_empty() || a.contains(b) {
        return cap_why(a.to_owned());
    }
    if a.is_empty() || b.contains(a) {
        return cap_why(b.to_owned());
    }
    cap_why(format!("{a}; {b}"))
}

/// What the engine would stop the thread on (`"a" + undefined`, `1 / 0`...): an Unknown whose
/// reason starts with "script error: ".
pub fn script_error(msg: impl fmt::Display) -> Value {
    Value::unknown(format!("script error: {msg}"))
}

/// `a op b` with the default [`Semantics`].
pub fn binary(op: BinOp, a: &Value, b: &Value) -> Value {
    binary_in(Semantics::default(), op, a, b)
}

/// `a op b`: engine semantics on concrete values, interval arithmetic on ranges, Unknown (reasons
/// joined) when either side is Unknown. See DESIGN.md for each rule.
pub fn binary_in(sem: Semantics, op: BinOp, a: &Value, b: &Value) -> Value {
    if matches!(op, BinOp::And | BinOp::Or) {
        return logical(op, a, b);
    }
    match (a, b) {
        (Value::Unknown(x), Value::Unknown(y)) => return Value::unknown(join_why(&x.why, &y.why)),
        (Value::Unknown(x), _) | (_, Value::Unknown(x)) => return Value::Unknown(x.clone()),
        _ => {}
    }
    match op {
        BinOp::Eq => return tri(equals(a, b), || undecided(op, a, b)),
        BinOp::Ne => return tri(not(equals(a, b)), || undecided(op, a, b)),
        BinOp::StrictEq => return tri(strict_equals(a, b), || undecided(op, a, b)),
        BinOp::StrictNe => return tri(not(strict_equals(a, b)), || undecided(op, a, b)),
        _ => {}
    }
    if matches!(a, Value::Range { .. }) || matches!(b, Value::Range { .. }) {
        return range_binary(sem, op, a, b);
    }
    match op {
        BinOp::Add => add(a, b),
        BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => arith(sem, op, a, b),
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => match (a, b) {
            (Value::Int(x), Value::Int(y)) => Value::Int(int_bits(op, *x, *y)),
            _ => mismatch(op, a, b),
        },
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) => Value::bool(compare(op, x, y)),
            _ => mismatch(op, a, b),
        },
        BinOp::Eq | BinOp::Ne | BinOp::StrictEq | BinOp::StrictNe | BinOp::And | BinOp::Or => {
            unreachable!("handled above")
        }
    }
}

fn mismatch(op: BinOp, a: &Value, b: &Value) -> Value {
    script_error(format_args!(
        "{} {} {}",
        a.type_name(),
        op.symbol(),
        b.type_name()
    ))
}

fn undecided(op: BinOp, a: &Value, b: &Value) -> String {
    format!(
        "{} {} {} is not decided",
        display(a),
        op.symbol(),
        display(b)
    )
}

fn tri(t: Truth, why: impl FnOnce() -> String) -> Value {
    match t {
        Truth::True => Value::Int(1),
        Truth::False => Value::Int(0),
        Truth::Unknown => Value::unknown(cap_why(why())),
    }
}

fn not(t: Truth) -> Truth {
    match t {
        Truth::True => Truth::False,
        Truth::False => Truth::True,
        Truth::Unknown => Truth::Unknown,
    }
}

/// `&&` / `||` on values (constant folding; the VM short-circuits with jumps).
fn logical(op: BinOp, a: &Value, b: &Value) -> Value {
    let (ta, tb) = (truth(a), truth(b));
    let r = match (op, ta, tb) {
        (BinOp::And, Truth::False, _) | (BinOp::And, _, Truth::False) => Truth::False,
        (BinOp::And, Truth::True, Truth::True) => Truth::True,
        (BinOp::Or, Truth::True, _) | (BinOp::Or, _, Truth::True) => Truth::True,
        (BinOp::Or, Truth::False, Truth::False) => Truth::False,
        _ => Truth::Unknown,
    };
    tri(r, || {
        let wa = (ta == Truth::Unknown).then(|| truth_why(a));
        let wb = (tb == Truth::Unknown).then(|| truth_why(b));
        match (wa, wb) {
            (Some(x), Some(y)) => join_why(&x, &y),
            (Some(x), None) | (None, Some(x)) => x,
            (None, None) => undecided(op, a, b),
        }
    })
}

/// Why the truth of `v` is not known.
fn truth_why(v: &Value) -> String {
    match v {
        Value::Unknown(u) => u.why.clone(),
        other => format!("the truth of {} is not decided", display(other)),
    }
}

/// An interval view of a number: Int and Float are points.
fn interval(v: &Value) -> Option<(f64, f64, bool)> {
    match v {
        Value::Int(i) => Some((*i as f64, *i as f64, true)),
        Value::Float(f) => Some((*f, *f, false)),
        Value::Range { lo, hi, int } => Some((*lo, *hi, *int)),
        _ => None,
    }
}

/// A range, collapsed to a number when it is a single point.
pub fn range(lo: f64, hi: f64, int: bool) -> Value {
    let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
    if lo == hi {
        return if int {
            Value::Int(lo as i64)
        } else {
            Value::Float(lo)
        };
    }
    Value::Range { lo, hi, int }
}

/// `==` on values that are not Unknown.
fn equals(a: &Value, b: &Value) -> Truth {
    use Value as V;
    match (a, b) {
        (V::Undefined, V::Undefined) => Truth::True,
        (V::Int(x), V::Int(y)) => Truth::from_bool(x == y),
        (V::Int(_) | V::Float(_) | V::Range { .. }, V::Int(_) | V::Float(_) | V::Range { .. }) => {
            let (Some((alo, ahi, aint)), Some((blo, bhi, bint))) = (interval(a), interval(b))
            else {
                return Truth::False;
            };
            if alo == ahi && blo == bhi {
                return Truth::from_bool(alo == blo);
            }
            let non_integral_point =
                |lo: f64, hi: f64| lo == hi && lo.fract() != 0.0 && lo.is_finite();
            if ahi < blo
                || bhi < alo
                || (aint && non_integral_point(blo, bhi))
                || (bint && non_integral_point(alo, ahi))
            {
                return Truth::False;
            }
            Truth::Unknown
        }
        (V::Str(x) | V::IStr(x), V::Str(y) | V::IStr(y)) => Truth::from_bool(x == y),
        (V::Hash(x), V::Hash(y)) => Truth::from_bool(x == y),
        (V::Hash(_), V::Str(_) | V::IStr(_)) | (V::Str(_) | V::IStr(_), V::Hash(_)) => {
            Truth::Unknown
        }
        (V::Vector(x), V::Vector(y)) => Truth::from_bool(x == y),
        (V::Func(x), V::Func(y)) => Truth::from_bool(x == y),
        (
            V::Array(_) | V::Struct(_) | V::Entity(..),
            V::Array(_) | V::Struct(_) | V::Entity(..),
        ) => Truth::from_bool(a.object_id() == b.object_id()),
        _ => Truth::False,
    }
}

/// `===`: same type, then `==`. An int range is an int, a float range a float.
fn strict_equals(a: &Value, b: &Value) -> Truth {
    let kind = |v: &Value| match v {
        Value::Range { int: true, .. } => "int",
        Value::Range { int: false, .. } => "float",
        Value::Struct(_) | Value::Entity(..) => "object",
        other => other.type_name(),
    };
    if kind(a) != kind(b) {
        return Truth::False;
    }
    equals(a, b)
}

fn compare(op: BinOp, x: f64, y: f64) -> bool {
    match op {
        BinOp::Lt => x < y,
        BinOp::Le => x <= y,
        BinOp::Gt => x > y,
        _ => x >= y,
    }
}

fn int_bits(op: BinOp, x: i64, y: i64) -> i64 {
    match op {
        BinOp::BitAnd => x & y,
        BinOp::BitOr => x | y,
        BinOp::BitXor => x ^ y,
        BinOp::Shl => {
            if (0..64).contains(&y) {
                x.wrapping_shl(y as u32)
            } else {
                0
            }
        }
        _ => {
            if (0..64).contains(&y) {
                x >> y
            } else if x < 0 {
                -1
            } else {
                0
            }
        }
    }
}

/// The text a value concatenates as, `None` when the engine refuses it.
fn concat_text(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) | Value::IStr(s) => Some(s.to_string()),
        Value::Int(i) => Some(i.to_string()),
        Value::Float(f) => Some(format_float(*f)),
        Value::Vector([x, y, z]) => Some(format!(
            "({}, {}, {})",
            format_float(*x),
            format_float(*y),
            format_float(*z)
        )),
        _ => None,
    }
}

fn add(a: &Value, b: &Value) -> Value {
    use Value as V;
    match (a, b) {
        (V::Str(_) | V::IStr(_), _) | (_, V::Str(_) | V::IStr(_)) => {
            match (concat_text(a), concat_text(b)) {
                (Some(x), Some(y)) => Value::Str(format!("{x}{y}").into()),
                _ => mismatch(BinOp::Add, a, b),
            }
        }
        _ => arith(Semantics::default(), BinOp::Add, a, b),
    }
}

fn arith(sem: Semantics, op: BinOp, a: &Value, b: &Value) -> Value {
    use Value as V;
    match (a, b) {
        (V::Int(x), V::Int(y)) => int_arith(sem, op, *x, *y),
        (V::Int(_) | V::Float(_), V::Int(_) | V::Float(_)) => {
            let (x, y) = (a.as_f64().unwrap_or(0.0), b.as_f64().unwrap_or(0.0));
            float_arith(op, x, y)
        }
        (V::Vector(x), V::Vector(y)) => match op {
            BinOp::Add => V::Vector([x[0] + y[0], x[1] + y[1], x[2] + y[2]]),
            BinOp::Sub => V::Vector([x[0] - y[0], x[1] - y[1], x[2] - y[2]]),
            BinOp::Mul => V::Vector([x[0] * y[0], x[1] * y[1], x[2] * y[2]]),
            _ => mismatch(op, a, b),
        },
        (V::Vector(v), V::Int(_) | V::Float(_)) if matches!(op, BinOp::Mul | BinOp::Div) => {
            let s = b.as_f64().unwrap_or(0.0);
            if op == BinOp::Div && s == 0.0 {
                return script_error("division by zero");
            }
            let f = |c: f64| if op == BinOp::Mul { c * s } else { c / s };
            V::Vector([f(v[0]), f(v[1]), f(v[2])])
        }
        (V::Int(_) | V::Float(_), V::Vector(v)) if op == BinOp::Mul => {
            let s = a.as_f64().unwrap_or(0.0);
            V::Vector([v[0] * s, v[1] * s, v[2] * s])
        }
        _ => mismatch(op, a, b),
    }
}

fn int_arith(sem: Semantics, op: BinOp, x: i64, y: i64) -> Value {
    match op {
        BinOp::Add => Value::Int(x.wrapping_add(y)),
        BinOp::Sub => Value::Int(x.wrapping_sub(y)),
        BinOp::Mul => Value::Int(x.wrapping_mul(y)),
        BinOp::Div if y == 0 => script_error("division by zero"),
        BinOp::Div => match sem.int_division {
            IntDivision::Truncate => Value::Int(x.wrapping_div(y)),
            IntDivision::Float => Value::Float(x as f64 / y as f64),
        },
        BinOp::Mod if y == 0 => script_error("modulo by zero"),
        _ => Value::Int(x.wrapping_rem(y)),
    }
}

fn float_arith(op: BinOp, x: f64, y: f64) -> Value {
    match op {
        BinOp::Add => Value::Float(x + y),
        BinOp::Sub => Value::Float(x - y),
        BinOp::Mul => Value::Float(x * y),
        BinOp::Div if y == 0.0 => script_error("division by zero"),
        BinOp::Div => Value::Float(x / y),
        BinOp::Mod if y == 0.0 => script_error("modulo by zero"),
        _ => Value::Float(x % y),
    }
}

/// Interval arithmetic: one side at least is a Range, neither is Unknown.
fn range_binary(sem: Semantics, op: BinOp, a: &Value, b: &Value) -> Value {
    let (Some((alo, ahi, aint)), Some((blo, bhi, bint))) = (interval(a), interval(b)) else {
        return match (op, a, b) {
            (BinOp::Add, Value::Str(_) | Value::IStr(_), _)
            | (BinOp::Add, _, Value::Str(_) | Value::IStr(_)) => Value::unknown(format!(
                "text of {}",
                display(if a.is_abstract() { a } else { b })
            )),
            (BinOp::Mul | BinOp::Div, Value::Vector(_), _) | (BinOp::Mul, _, Value::Vector(_)) => {
                Value::unknown(format!(
                    "vector scaled by {}",
                    display(if a.is_abstract() { a } else { b })
                ))
            }
            _ => mismatch(op, a, b),
        };
    };
    let corners = |f: &dyn Fn(f64, f64) -> f64| {
        let c = [f(alo, blo), f(alo, bhi), f(ahi, blo), f(ahi, bhi)];
        let lo = c.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = c.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (lo, hi)
    };
    let both_int = aint && bint;
    match op {
        BinOp::Add => range(alo + blo, ahi + bhi, both_int),
        BinOp::Sub => range(alo - bhi, ahi - blo, both_int),
        BinOp::Mul => {
            let (lo, hi) = corners(&|x, y| x * y);
            range(lo, hi, both_int)
        }
        BinOp::Div => {
            if blo <= 0.0 && bhi >= 0.0 {
                return if blo == 0.0 && bhi == 0.0 {
                    script_error("division by zero")
                } else {
                    Value::unknown(format!("division by {}, which may be 0", display(b)))
                };
            }
            let (lo, hi) = corners(&|x, y| x / y);
            if both_int && sem.int_division == IntDivision::Truncate {
                range(lo.trunc(), hi.trunc(), true)
            } else {
                range(lo, hi, false)
            }
        }
        BinOp::Mod => match b {
            Value::Int(m) if *m != 0 && aint => {
                let m = m.unsigned_abs() as f64 - 1.0;
                let (lo, hi) = if alo >= 0.0 && ahi <= m {
                    (alo, ahi)
                } else if alo >= 0.0 {
                    (0.0, ahi.min(m))
                } else if ahi <= 0.0 {
                    (alo.max(-m), 0.0)
                } else {
                    (alo.max(-m), ahi.min(m))
                };
                range(lo, hi, true)
            }
            _ => Value::unknown(format!("{} % {}", display(a), display(b))),
        },
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let all = [(alo, blo), (alo, bhi), (ahi, blo), (ahi, bhi)];
            if all.iter().all(|&(x, y)| compare(op, x, y)) {
                Value::Int(1)
            } else if all.iter().all(|&(x, y)| !compare(op, x, y)) {
                Value::Int(0)
            } else {
                Value::unknown(undecided(op, a, b))
            }
        }
        _ => Value::unknown(format!("{} {} {}", display(a), op.symbol(), display(b))),
    }
}

/// `op v`.
pub fn unary(op: UnOp, v: &Value) -> Value {
    if let Value::Unknown(u) = v {
        return Value::Unknown(u.clone());
    }
    match op {
        UnOp::Not => tri(not(truth(v)), || truth_why(v)),
        UnOp::BitNot => match v {
            Value::Int(i) => Value::Int(!i),
            Value::Range { .. } => Value::unknown(format!("~{}", display(v))),
            _ => script_error(format_args!("~ on {}", v.type_name())),
        },
        UnOp::Neg => match v {
            Value::Int(i) => Value::Int(i.wrapping_neg()),
            Value::Float(f) => Value::Float(-f),
            Value::Vector([x, y, z]) => Value::Vector([-x, -y, -z]),
            Value::Range { lo, hi, int } => range(-hi, -lo, *int),
            _ => script_error(format_args!("- on {}", v.type_name())),
        },
        UnOp::Plus => match v {
            Value::Int(_) | Value::Float(_) | Value::Vector(_) | Value::Range { .. } => v.clone(),
            _ => script_error(format_args!("+ on {}", v.type_name())),
        },
    }
}

/// Truthiness: 0, 0.0, undefined, "" are false; everything else true. Range: decided when it
/// excludes 0 (or is exactly 0); Unknown: Unknown.
pub fn truth(v: &Value) -> Truth {
    match v {
        Value::Undefined => Truth::False,
        Value::Int(i) => Truth::from_bool(*i != 0),
        Value::Float(f) => Truth::from_bool(*f != 0.0),
        Value::Str(s) | Value::IStr(s) => Truth::from_bool(!s.is_empty()),
        Value::Hash(h) => Truth::from_bool(*h != 0),
        Value::Vector(_)
        | Value::Array(_)
        | Value::Struct(_)
        | Value::Entity(..)
        | Value::Func(_) => Truth::True,
        Value::Range { lo, hi, .. } => {
            if *lo == 0.0 && *hi == 0.0 {
                Truth::False
            } else if *lo > 0.0 || *hi < 0.0 {
                Truth::True
            } else {
                Truth::Unknown
            }
        }
        Value::Unknown(_) => Truth::Unknown,
    }
}

/// A float as the engine turns it into text (string concatenation): C's `%g`, 6 significant
/// digits, no trailing zeros (`1.0` -> "1", `0.1` -> "0.1", `1234567.0` -> "1.23457e+06").
pub fn format_float(f: f64) -> String {
    if !f.is_finite() {
        return if f.is_nan() {
            "nan"
        } else if f > 0.0 {
            "inf"
        } else {
            "-inf"
        }
        .to_owned();
    }
    if f == 0.0 {
        return "0".to_owned();
    }
    let sci = format!("{f:.5e}");
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if !(-4..6).contains(&exp) {
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{}e{sign}{:02}", trim_zeros(mant), exp.abs());
    }
    let decimals = (5 - exp).max(0) as usize;
    trim_zeros(&format!("{f:.decimals$}")).to_owned()
}

fn trim_zeros(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

/// A float for traces: up to 6 decimals, no trailing zeros, no exponent for ordinary sizes.
fn display_float(f: f64) -> String {
    if !f.is_finite() || (f != 0.0 && (f.abs() < 1e-4 || f.abs() >= 1e15)) {
        return format_float(f);
    }
    let s = format!("{f:.6}");
    let t = trim_zeros(&s);
    if t == "-0" {
        "0".to_owned()
    } else {
        t.to_owned()
    }
}

const SHOW_ENTRIES: usize = 5;
const SHOW_STR: usize = 80;

fn quote(s: &str) -> String {
    let q = format!("{s:?}");
    if q.chars().count() <= SHOW_STR {
        return q;
    }
    let t: String = q.chars().take(SHOW_STR - 4).collect();
    format!("{t}...\"")
}

/// `display` one level deep: containers inside containers are summarised.
fn display_inner(v: &Value) -> String {
    match v {
        Value::Array(a) => match a.try_borrow() {
            Ok(a) if a.is_empty() => "[]".to_owned(),
            Ok(a) => format!("[...{}]", a.len()),
            Err(_) => "[...]".to_owned(),
        },
        Value::Struct(_) => "{...}".to_owned(),
        Value::Entity(_, k) => format!("<{}>", k.name()),
        other => display(other),
    }
}

fn display_key(k: &Key) -> String {
    match k {
        Key::Int(i) => i.to_string(),
        Key::Str(s) => quote(s),
        Key::Hash(h) => format!("#{h:x}"),
    }
}

fn display_fields(f: &Fields) -> String {
    let mut parts: Vec<String> = f
        .map
        .iter()
        .take(SHOW_ENTRIES)
        .map(|(k, v)| format!("{k}: {}", display_inner(v)))
        .collect();
    if f.map.len() > SHOW_ENTRIES {
        parts.push(format!("... {} fields", f.map.len()));
    }
    format!("{{{}}}", parts.join(", "))
}

/// A short rendering for traces and reports: numbers like the engine prints them (floats without
/// trailing zeros), strings quoted, vectors `(x, y, z)`, arrays/structs summarised (size, first
/// entries, no recursion into cycles), ranges `0 .. 9`, unknowns `unknown (why)`.
pub fn display(v: &Value) -> String {
    match v {
        Value::Undefined => "undefined".to_owned(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => display_float(*f),
        Value::Str(s) => quote(s),
        Value::IStr(s) => format!("&{}", quote(s)),
        Value::Hash(h) => format!("#{h:x}"),
        Value::Vector([x, y, z]) => format!(
            "({}, {}, {})",
            display_float(*x),
            display_float(*y),
            display_float(*z)
        ),
        Value::Array(a) => {
            let Ok(a) = a.try_borrow() else {
                return "[...]".to_owned();
            };
            let seq = a
                .entries
                .keys()
                .enumerate()
                .all(|(i, k)| *k == Key::Int(i as i64));
            let mut parts: Vec<String> = a
                .entries
                .iter()
                .take(SHOW_ENTRIES)
                .map(|(k, v)| {
                    if seq {
                        display_inner(v)
                    } else {
                        format!("{}: {}", display_key(k), display_inner(v))
                    }
                })
                .collect();
            if a.len() > SHOW_ENTRIES {
                parts.push(format!("... {} entries", a.len()));
            }
            format!("[{}]", parts.join(", "))
        }
        Value::Struct(f) => match f.try_borrow() {
            Ok(f) => display_fields(&f),
            Err(_) => "{...}".to_owned(),
        },
        Value::Entity(f, k) => match f.try_borrow() {
            Ok(f) if f.map.is_empty() => format!("<{} {}>", k.name(), f.label),
            Ok(f) => format!("<{} {} {}>", k.name(), f.label, display_fields(&f)),
            Err(_) => format!("<{}>", k.name()),
        },
        Value::Func(r) => format!("&{}", r.name()),
        Value::Range { lo, hi, int } => {
            if *int {
                format!("{} .. {}", *lo as i64, *hi as i64)
            } else {
                format!("{} .. {}", display_float(*lo), display_float(*hi))
            }
        }
        Value::Unknown(u) => format!("unknown ({})", u.why),
    }
}

fn json_f64(j: &serde_json::Value) -> Option<f64> {
    j.as_f64()
}

/// A JSON input as a value: numbers (integral -> Int, else Float), strings, `true/false` (Int
/// 1/0), `null` (Undefined), arrays (GSC arrays), objects (closed structs, lower-case fields).
/// Objects with a single tag key read back what [`to_json`] writes: `{"vector": [x, y, z]}`,
/// `{"range": [lo, hi], "int": true}`, `{"unknown": why}`, `{"istring": s}`.
pub fn from_json(j: &serde_json::Value) -> Value {
    use serde_json::Value as J;
    match j {
        J::Null => Value::Undefined,
        J::Bool(b) => Value::bool(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Float(n.as_f64().unwrap_or(0.0)),
        },
        J::String(s) => Value::str(s),
        J::Array(items) => Value::Array(Rc::new(RefCell::new(GscArray::from_values(
            items.iter().map(from_json),
        )))),
        J::Object(m) => {
            if let Some(v) = tagged_json(m) {
                return v;
            }
            let mut f = Fields::closed("input");
            for (k, v) in m {
                f.set(k.to_lowercase().into(), from_json(v));
            }
            Value::Struct(Rc::new(RefCell::new(f)))
        }
    }
}

fn tagged_json(m: &serde_json::Map<String, serde_json::Value>) -> Option<Value> {
    if let Some(serde_json::Value::Array(c)) = m.get("vector") {
        if m.len() == 1 && c.len() == 3 {
            let c: Vec<f64> = c.iter().filter_map(json_f64).collect();
            if c.len() == 3 {
                return Some(Value::Vector([c[0], c[1], c[2]]));
            }
        }
    }
    if let Some(serde_json::Value::Array(r)) = m.get("range") {
        let int = m.get("int").and_then(|i| i.as_bool()).unwrap_or(false);
        let extra = m.len() - 1 - usize::from(m.contains_key("int"));
        if extra == 0 && r.len() == 2 {
            if let (Some(lo), Some(hi)) = (json_f64(&r[0]), json_f64(&r[1])) {
                return Some(range(lo, hi, int));
            }
        }
    }
    if m.len() == 1 {
        if let Some(serde_json::Value::String(s)) = m.get("unknown") {
            return Some(Value::unknown(s.clone()));
        }
        if let Some(serde_json::Value::String(s)) = m.get("istring") {
            return Some(Value::IStr(s.as_str().into()));
        }
    }
    None
}

/// Deepest nesting [`to_json`] renders; deeper containers become their [`display`].
const JSON_DEPTH: usize = 8;

/// A value as JSON (for MCP output): the inverse of [`from_json`] where possible; abstract values
/// become `{"range": [lo, hi]}` / `{"unknown": why}`.
pub fn to_json(v: &Value) -> serde_json::Value {
    to_json_at(v, &mut Vec::new())
}

fn to_json_at(v: &Value, seen: &mut Vec<usize>) -> serde_json::Value {
    use serde_json::{json, Value as J};
    if let Some(id) = v.object_id() {
        if seen.contains(&id) || seen.len() >= JSON_DEPTH {
            return J::String(display(v));
        }
        seen.push(id);
        let out = container_json(v, seen);
        seen.pop();
        return out;
    }
    match v {
        Value::Undefined => J::Null,
        Value::Int(i) => json!(i),
        Value::Float(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Number),
        Value::Str(s) => J::String(s.to_string()),
        Value::IStr(s) => json!({ "istring": s.as_ref() }),
        Value::Hash(h) => json!({ "hash": format!("#{h:x}") }),
        Value::Vector(c) => json!({ "vector": c }),
        Value::Func(r) => json!({ "function": r.name() }),
        Value::Range { lo, hi, int } if *int => json!({ "range": [lo, hi], "int": true }),
        Value::Range { lo, hi, .. } => json!({ "range": [lo, hi] }),
        Value::Unknown(u) => json!({ "unknown": u.why }),
        _ => J::String(display(v)),
    }
}

fn container_json(v: &Value, seen: &mut Vec<usize>) -> serde_json::Value {
    use serde_json::Value as J;
    let fields_json = |f: &Fields, seen: &mut Vec<usize>| {
        J::Object(
            f.map
                .iter()
                .map(|(k, v)| (k.to_string(), to_json_at(v, seen)))
                .collect(),
        )
    };
    match v {
        Value::Array(a) => {
            let Ok(a) = a.try_borrow() else {
                return J::String(display(v));
            };
            let seq = a
                .entries
                .keys()
                .enumerate()
                .all(|(i, k)| *k == Key::Int(i as i64));
            if seq {
                J::Array(a.entries.values().map(|x| to_json_at(x, seen)).collect())
            } else {
                J::Object(
                    a.entries
                        .iter()
                        .map(|(k, x)| {
                            let k = match k {
                                Key::Int(i) => i.to_string(),
                                Key::Str(s) => s.to_string(),
                                Key::Hash(h) => format!("#{h:x}"),
                            };
                            (k, to_json_at(x, seen))
                        })
                        .collect(),
                )
            }
        }
        Value::Struct(f) => match f.try_borrow() {
            Ok(f) => fields_json(&f, seen),
            Err(_) => J::String(display(v)),
        },
        Value::Entity(f, kind) => match f.try_borrow() {
            Ok(f) => {
                let mut o = fields_json(&f, seen);
                if let J::Object(m) = &mut o {
                    m.insert("$entity".to_owned(), J::String(kind.name().to_owned()));
                }
                o
            }
            Err(_) => J::String(display(v)),
        },
        _ => J::String(display(v)),
    }
}

impl fmt::Debug for Value {
    /// Never recurses into arrays/structs (they can be cyclic): delegates to [`display`].
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&display(self))
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&display(self))
    }
}
