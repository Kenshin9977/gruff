//! The host interface: engine builtins as stubs over the simulator's inputs.
//!
//! Owner: task D. A table by lower-case name (DESIGN.md, "Builtins"). A script function with a
//! body always wins over a stub (the VM asks the linker first); a name that is neither gives
//! [`BuiltinResult::NotABuiltin`], which the VM turns into Unknown("unresolved call <name>").
//!
//! Builtins never block: anything that suspends (`wait`, `waittill`, `notify`, `endon`) is an IR
//! instruction, not a builtin.

use std::collections::BTreeMap;

use crate::api::Inputs;
use crate::value::Value;

/// What a builtin call gave.
#[derive(Clone, Debug)]
pub enum BuiltinResult {
    /// A value (possibly a Range, e.g. `randomint(10)` without a seed).
    Value(Value),
    /// A known builtin whose result the simulator cannot know (an input not given, an engine
    /// query): the reason, e.g. "builtin getdvarint(\"x\"): dvar not given". The VM pushes
    /// `Value::unknown(reason)` and logs the reason.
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
    /// `inputs.players`.
    pub players: Vec<Value>,
    /// Every unknown a builtin produced, in order ("builtin getdvarint(\"x\"): dvar not given"),
    /// for the report.
    pub unknowns: Vec<String>,
}

/// Call the builtin `name` (lower-case) with `self_obj` (method call) and `args`.
pub fn call_builtin(
    name: &str,
    self_obj: Option<&Value>,
    args: &[Value],
    ctx: &mut BuiltinCtx,
) -> BuiltinResult {
    // Task D: implement the stub table.
    let _ = (name, self_obj, args, ctx);
    BuiltinResult::NotABuiltin
}

/// Is `name` (lower-case) in the stub table? (For notes such as "builtin X stubbed".)
pub fn is_stubbed(name: &str) -> bool {
    // Task D: implement.
    let _ = name;
    false
}
