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

/// `a op b` with the default [`Semantics`].
pub fn binary(op: BinOp, a: &Value, b: &Value) -> Value {
    binary_in(Semantics::default(), op, a, b)
}

/// `a op b`: engine semantics on concrete values, interval arithmetic on ranges, Unknown (reasons
/// joined) when either side is Unknown. See DESIGN.md for each rule.
pub fn binary_in(sem: Semantics, op: BinOp, a: &Value, b: &Value) -> Value {
    // Task A: implement.
    let _ = (sem, a, b);
    Value::unknown(format!("operator {} not implemented yet", op.symbol()))
}

/// `op v`.
pub fn unary(op: UnOp, v: &Value) -> Value {
    // Task A: implement.
    let _ = v;
    Value::unknown(format!("unary operator {op:?} not implemented yet"))
}

/// Truthiness: 0, 0.0, undefined, "" are false; everything else true. Range: decided when it
/// excludes 0 (or is exactly 0); Unknown: Unknown.
pub fn truth(v: &Value) -> Truth {
    // Task A: implement fully (strings, ranges...).
    match v {
        Value::Undefined => Truth::False,
        Value::Int(i) => Truth::from_bool(*i != 0),
        _ => Truth::Unknown,
    }
}

/// A short rendering for traces and reports: numbers like the engine prints them (floats without
/// trailing zeros), strings quoted, vectors `(x, y, z)`, arrays/structs summarised (size, first
/// entries, no recursion into cycles), ranges `0 .. 9`, unknowns `unknown (why)`.
pub fn display(v: &Value) -> String {
    // Task A: implement fully.
    match v {
        Value::Undefined => "undefined".to_owned(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Str(s) => format!("{s:?}"),
        Value::Unknown(u) => format!("unknown ({})", u.why),
        other => format!("<{}>", other.type_name()),
    }
}

/// A JSON input as a value: numbers (integral -> Int, else Float), strings, `true/false` (Int
/// 1/0), `null` (Undefined), arrays (GSC arrays), objects (closed structs; an object
/// `{"vector": [x, y, z]}` may be read as a vector: task A decides and documents it).
pub fn from_json(j: &serde_json::Value) -> Value {
    // Task A: implement.
    match j {
        serde_json::Value::Null => Value::Undefined,
        serde_json::Value::Bool(b) => Value::bool(*b),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Float(n.as_f64().unwrap_or(0.0)),
        },
        serde_json::Value::String(s) => Value::str(s),
        _ => Value::unknown("JSON arrays and objects not implemented yet"),
    }
}

/// A value as JSON (for MCP output): the inverse of [`from_json`] where possible; abstract values
/// become `{"range": [lo, hi]}` / `{"unknown": why}`.
pub fn to_json(v: &Value) -> serde_json::Value {
    // Task A: implement.
    serde_json::Value::String(display(v))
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
