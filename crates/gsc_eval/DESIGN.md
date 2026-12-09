# gsc_eval: partial evaluation and simulation of GSC functions

Status: design for v1. Crate `crates/gsc_eval` in the gruff workspace.

## Why

Questions about game scripts are often numeric: "how long does this fill", "what does this perk cost with
3 perks", "how many kills". The answer is the result of running a slice of script. Doing that arithmetic by
reading code goes wrong (a per-tick gain read as per second). This crate runs the slice instead, outside the
engine: what the engine provides (players, entities, dvars, bundles, random, events) is either given as an input
or stays *unknown*, and the report says which unknown stopped or blurred the result.

It never executes anything but GSC semantics on values: no file, process or network access. It is safe to expose
to an LLM.

## Prior art (research, 2026-12-09)

- Only one out-of-engine GSC executor exists: gscvm (https://github.com/Gustavo10Destroyer/gscvm, C++20,
  GPL-3.0-only, T6 bytecode, young). It confirms the design below (explicit-stack VM, cooperative scheduler,
  fuel, host/native split, virtual tick clock). Use its README and docs/opcodes.md as a semantics reference
  only: do not copy its code (licence and provenance).
- GscInterpreter (Haskell, tree-walking) gave up on threads/notify: hence the explicit-stack IR here.
- Everything else (gsc-tool, atian-cod-tools, Cerberus, OpenAssetTools) compiles/decompiles only.
- Semantics references: IW5 docs https://lastdemon99.github.io/IW5-Documentation/gsc/variables.html, UGX wiki
  scripting guide. Frame: BO3 `SERVER_FRAME .05`; T8/T9 compute it at runtime from a builtin, so the frame
  length is a parameter (default 0.05 s) and waits round up to whole frames. `waitframe(n)` = n frames.
- Thread order: `thread f()` runs f immediately until its first suspension, then returns to the caller; a
  notify resumes matching waittills during the notify call (FIFO), and kills endon threads.
- Open question: int / int. Do not assume truncation: check gscvm docs/opcodes.md and the IW5 docs; if still
  unsure, make it a profile/request flag and say so in the report when it mattered.
- Add a Monte Carlo mode: `runs: N` with `seed` runs concrete random values N times and reports a
  distribution (min/median/max of the watched results and of the time), often more useful than intervals.

## Three levels (all in this crate)

1. `constants(ws, def)`: constant propagation over one function, no execution. For each assignment to a local
   (and each `level.x`/`self.x` field write), the value when it is known: literals, arithmetic of known values,
   locals set before. Loops: a local written inside a loop is reported as "varies (in loop at line N)". Also
   reports loop timing (`wait` inside loops with known durations) like the bot's current note.
2. `simulate(ws, req)`: runs one entry function with given arguments and inputs, a virtual clock, bounded fuel,
   threads, notify/waittill/endon, and returns a trace and final state.
3. Calls: script calls are resolved through the gruff `Workspace` (same resolution as go-to-definition) and run;
   function pointers `[[ f ]]()` and `&name`; method calls `ent f()`; builtins from a stub table; any other
   builtin returns `Unknown("builtin <name>")`.

## Value model (`value.rs`)

```
Value = Undefined | Bool(bool)? -- GSC has no bool type: true/false are Int 1/0
      | Int(i64) | Float(f64) | Str(Rc<str>) | IStr(Rc<str>) | Hash(u64)
      | Vector([f64; 3])
      | Array(Rc<RefCell<GscArray>>)      -- ordered map, int and string keys, insertion order kept
      | Struct(Rc<RefCell<Fields>>)       -- struct, level, game, anim, entity stub: fields by lowercase name
      | Entity(Rc<RefCell<Fields>>, EntityKind)  -- player, actor, script_model...; `.size` etc. via fields
      | Func(FuncRef)                     -- &name, &ns::name, builtin pointer
      | Range { lo: f64, hi: f64, int: bool }  -- abstract: randomint(10) = Range{0,9,int}
      | Unknown(Rc<Unknown>)              -- { why: String } e.g. "builtin getdvarint", "level.foo not set"
```

Semantics to match (engine behaviour, verify each against the research notes before coding):
- Int op Int -> Int, int division truncates toward zero (`5 / 2 == 2`), any Float -> Float; `%` on ints.
- `+` with a string on either side concatenates (numbers formatted like the engine: floats without trailing zeros).
- Comparison results are Int 0/1. `==` between different types: false except int/float numeric compare;
  `undefined == undefined` true. `!` gives 0/1.
- Truthiness: 0, 0.0, undefined, "" are false; everything else true (arrays/structs/entities true).
  `truth(v) -> Truth { True, False, Unknown }` (Range and Unknown -> Unknown unless the range excludes 0).
- Vectors: componentwise + and -, scalar * and /, `v[0]`.
- `isdefined(x)`: Undefined -> 0; Unknown -> Unknown.
- Any op with Unknown -> Unknown (why: joined). Range op number -> Range (interval arithmetic); Range op Range ->
  Range. Comparisons that an interval decides (Range{0,9} < 10) are decided, else Unknown.
- Array `.size`, string `.size`, struct/entity missing field -> Undefined (engine), not Unknown. BUT a field
  read on the inputs' "open" objects (level, self, players) that was never set and not given as input is Unknown
  ("level.zombie_vars not set by the simulated code nor given as input"): the simulator must not pretend a game
  value is undefined. Objects created by the simulated code (`spawnstruct()`, `{}`, `[]`) are closed.

## IR (`ir.rs`) and lowering (`lower.rs`)

Each script function is lowered once (cached per DefId) from the gsc_syntax AST to a flat, stack-based
instruction list, so threads can be suspended anywhere (a `wait` inside a call inside an expression) and the VM
is a simple loop. Every instruction carries its source line (1-based) for traces.

```
Function { def: DefId, name, params: Vec<Param{ name, default: Option<CodeRange> }>, vararg: bool,
           locals: Vec<String>, code: Vec<Instr>, lines: Vec<u32> }
Instr:
  Const(Value) | LoadLocal(u16) | StoreLocal(u16) | Pop | Dup | Swap
  LoadGlobal(Global{Level,Game,Anim,SelfObj}) 
  LoadField(Rc<str>) | StoreField(Rc<str>)           -- stack: obj [value]
  LoadIndex | StoreIndex                              -- stack: obj key [value]
  Size                                                -- x.size
  Bin(BinOp) | Un(UnOp)                               -- BinOp incl. And/Or are lowered to jumps (short-circuit)
  Jump(u32) | JumpIfFalse(u32) | JumpIfTrue(u32)      -- on Unknown truth: see "unknown branches"
  MakeArray(u16) | MakeStruct(Vec<Rc<str>>) | MakeVector
  Call { target: Callee, argc: u8, mode: CallMode, has_self: bool }
       Callee = Named { ns: Option<Rc<str>>, name: Rc<str>, file: FileId } | Pointer   -- pointer: on stack
       CallMode = Normal | Thread | ChildThread
  Return | ReturnValue
  Wait | WaitFrame | WaitRealTime | WaittillFrameEnd
  Notify(u8 /*argc incl. event*/) | Waittill(u8) | WaittillMatch(u8) | Endon(u8)   -- with self
  IterKeys   -- foreach: replaces an array by a snapshot of its keys (getarraykeys order)
  Unsupported(Rc<str>)  -- goto, profiler, anything not lowered: running it stops the thread with a reason
```
Lowering covers all `Stmt`/`Expr` kinds of gsc_syntax: if/else, while, do-while, for, foreach (key, value),
switch (with fallthrough and default), break/continue, return, wait*, waittill*, notify, endon, assignments
(incl. compound `+=` and `++`/`--`, field and index targets), ternary, `is`, paren, vector, array/struct
literals, `&f` and `&ns::f` refs, calls/method calls/pointer calls with thread/childthread, `self`/`level`/`game`
/`anim`, `[[ ]]`, dev blocks skipped (they are dev-only), `const` (local constant), macros already expanded by
the parser if available else Unsupported.

## VM (`vm.rs`)

- Threads: each GSC thread = a stack of frames (function, pc, locals, operand stack, self). A scheduler runs the
  ready thread with the smallest wake time; ties in spawn order (FIFO), matching the engine's run order closely
  enough. `wait t` puts the thread to sleep until clock + t. `waitframe`/`wait 0.05` = one server frame; the frame
  length comes from the game profile (input, default 0.05 s older titles; check research for T7+/T9/T11).
- Events: `ent notify(name, args...)` wakes threads in `waittill` on (ent, name) and kills threads that did
  `endon(name)` on that ent (and on `death` for entity "deletion"). Waittill with no wake -> the thread waits
  forever; the report lists threads still waiting and on what.
- Fuel: max instructions (default 2_000_000) and max virtual time (default 3600 s); max call depth 64; max
  threads 512. Hitting a limit ends the run with that reason.
- Unknown branches: when a JumpIf* condition is Unknown, default policy `Stop`: the thread stops, and the report
  says "stopped at line L: condition unknown because <why>". The request can give `assume` entries keyed by
  "file:line" -> true/false to continue. (No path forking in v1.) Defaults mode (`"defaults": true`,
  the MCP default) guesses instead of stopping: unset game fields read undefined, an unknown condition
  takes the false branch, a callee that stops is abandoned (Unknown to its caller); each guess is an
  assumption in the report, with the most useful input to give next. See docs/eval.md.
- Trace: every write to a watched variable (all locals of the entry function, all `level.*`/`self.*` fields)
  is recorded as (time, thread, line, target, value), deduplicated for loops: after N (default 3) identical-line
  writes, it records only the first, last and count ("line 10379: total += ... x400 (0.1 .. 50)").

## Builtins (`builtins.rs`)

A table of stubs by lowercase name (all games; a profile may restrict later): math (`abs int float floor ceil
round min max sqrt pow sin cos tan clamp`, `distance distance2d distancesquared length vectornormalize
vectordot`), random (`randomint randomintrange randomfloat randomfloatrange` -> Range; `request.seed` switches
to concrete values with a deterministic PRNG), types (`isdefined isint isfloat isstring isarray isstruct
isvec isfunctionptr`), arrays (`getarraykeys array arraycombine isinarray arrayremovevalue`...), strings
(`tolower toupper getsubstr strtok issubstr`), `gettime` (virtual clock in ms), `spawnstruct`, `getdvar*`
(input `dvars` else Unknown), `getentarray/getent/getstructarray` (input else Unknown), `getplayers` /
`level.players` (input players), entity method stubs (`ent.origin`, `isalive`, `istouching` -> Unknown unless
input). Script functions with a body always win over stubs: utility helpers (`array::add`, `flag::set`,
`math::clamp`, `util::wait_network_frame`) run as script when their file is in the workspace.

## Linking (`link.rs`)

`Linker { ws: &Workspace, cache: HashMap<DefId, Rc<Function>> }`: resolve a call by (ns, name, calling file)
with the same rules as gruff's resolver (`gsc_sema::resolve`), falling back to `Workspace::callables_named`
(first definition, preferring the calling file's namespace). Hashed names (`function_1a2b3c`) resolve like any
other name. Not found and not a builtin stub -> Unknown("unresolved call <name>").

## Requests and reports (`api.rs`)

```
SimRequest {
  entry: DefId, self_obj: Option<Inputs>, args: Vec<Value>,
  inputs: Inputs,        -- "level.x" / "self.x" / "game.x" paths -> values; "players": N or list of player objects
  dvars: Map<String, Value>, assume: Map<String /*file:line*/, bool>,
  frame_s: f64, max_time_s: f64, max_steps: u64, seed: Option<u64>, watch: Vec<String>, notify_at: Vec<(time, ent path, event)>
}
SimReport { outcome: Returned(Value) | Stopped{reason, line} | Limit{which} | Waiting{threads},
            time_s, steps, trace: Vec<TraceLine>, final_locals, writes_to_level, unknowns: Vec<String>, notes }
```
Inputs come from JSON (MCP): numbers, strings, `true/false` (Int 1/0), arrays, objects -> structs.
`report.to_text()` renders a compact, line-numbered summary for an LLM (under ~4 KB).

## Exposure

- MCP (gsc_mcp): `gsc_constants { name, file? }` and `gsc_simulate { name, args?, self?, inputs?, dvars?,
  assume?, players?, max_time_s?, seed? }`, both returning `to_text()`.
- CLI: `gruff eval constants <name>` and `gruff eval simulate <name> --inputs '<json>'`.
- docs/eval.md: what it does, the inputs, the limits (no engine: unknowns), examples written by us.

## Tests

Hand-written fixtures only (CONTRIBUTING: never game scripts). Unit tests per module, snapshot tests (insta) for
reports, and a fixture per semantics rule (int division, string concat, truthiness, foreach order, notify/endon,
waittill wake order, wait accumulation, unknown branch stop, range arithmetic). `cargo fmt`, `cargo clippy
--workspace --all-targets -- -D warnings`, `cargo test --workspace` must pass.
