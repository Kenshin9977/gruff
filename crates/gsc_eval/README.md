# gsc_eval

Partial evaluation and simulation of GSC functions outside the engine. The design is
[DESIGN.md](DESIGN.md); this file says who owns which module while the crate is being built, and
the contracts between modules.

## Ownership (follow-up tasks)

| Task | Modules | Scope |
|------|---------|-------|
| A | `value.rs`, `consts.rs` | Value semantics (`binary_in`, `unary`, `truth`, `display`, `from_json`, `to_json`), constant propagation, `ConstReport::to_text` |
| B | `lower.rs` | AST to IR for every `Stmt`/`Expr` kind |
| C | `vm.rs` (and the Monte Carlo loop in `lib.rs::simulate`) | Threads, scheduler, events, fuel, trace, filling `SimReport` |
| D | `builtins.rs`, `link.rs`, `api.rs` (JSON, `SimReport::to_text`) | Stub table, call resolution, `find_function`, request parsing, report rendering, MCP tools (`gsc_mcp`), CLI (`gruff eval`), `docs/eval.md` |

`ir.rs` and the types of `api.rs` are shared: nobody owns them alone.

## Rules

- Edit only your modules. If you must change a public type or signature of another module (or
  of `ir.rs` / the types in `api.rs`), keep the change minimal, say so in your commit message
  under a `Contract change:` line, and update this README's contracts below.
- Fixtures are hand-written, never game scripts (CONTRIBUTING.md). Use `tests/common/mod.rs`:
  `fixture(&[(rel_path, text)], game)` and `def(&ws, "name")`.
- Commits signed off (`git commit -s`); `cargo fmt --all`,
  `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass.
- Placeholders return Unknown / empty / `Err("... not implemented yet")`, never panic: keep the
  crate building at every commit.

## Contracts

- **IR (B produces, C consumes).** The stack effects documented on each `ir::Instr` are
  normative. In particular: `Call` stack is `[self?] [fnptr?] arg0 .. argN-1` (source order,
  evaluated left to right); `StoreIndex` pushes the container back (a new array when it was
  Undefined) and the lowerer stores it back; `Waittill*` push `result` then the bindings;
  parameter defaults are a lowered prologue using `JumpIfDefined`; `lines.len() == code.len()`;
  locals: params first, then `vararg`, then locals, then `$`-prefixed temporaries. Field names in
  `LoadField`/`StoreField`/`MakeStruct` are lower-case. `BinOp::And`/`Or` are never emitted.
- **Values (A provides, everyone uses).** Operators only through `value::binary_in(sem, ...)`
  (or `binary` for the default semantics), `unary`, `truth`. Unknown is contagious and carries a
  reason; a missing field reads Undefined on closed objects and Unknown on open ones
  (`Fields::get`). Object identity for events and `==` is `Value::object_id`. `Debug` never
  recurses into containers. What the engine would stop the thread on (`"a" + undefined`,
  `1 / 0`, `"a" < "b"`, `~1.5`) comes back as an Unknown whose reason starts with
  `"script error: "` (`value::script_error`): the VM may turn it into a `Stopped` outcome.
- **Linking (D provides, C uses).** `Linker::function(def)` lowers once and caches (errors too).
  `Linker::resolve_call(from_def, ns, name)` returns a script `DefId` or `None`; on `None` the VM
  calls `builtins::call_builtin`, and on `NotABuiltin` pushes
  `Unknown("unresolved call <name>")`. Script functions always win over stubs. `ns` =
  `Some("")` is `::name`. `Instr::FuncRef` -> `Linker::func_ref(from, ns, name)` (Script,
  Builtin or Unresolved); calling a pointer -> `Linker::resolve_func_ref(from, &FuncRef)`
  (Unresolved is retried from the caller), `None` -> builtin with `FuncRef::name()`.
  `Linker::insert(f)` registers an already lowered function under `f.def` (tests, embedders).
  The lowerer emits `Callee::Named`/`FuncRef` `ns` as written: `None` for `f`, `Some("")` for
  `::f`, `Some("util")` / `Some("maps\mp\_utility")` for qualified names.
- **Script errors (A produces, C acts).** An operator or builtin on known operands that gives a
  `"script error: "` Unknown stops the thread (`Stopped` with that reason and line).
- **Runs.** Each run (each Monte Carlo seed) starts from a deep copy of the request's objects
  (`value::deep_copy`, sharing kept): a run never sees a previous run's writes.
- **Builtins (D provides, C uses).** `call_builtin` never suspends and never touches the VM;
  it reads/writes only `BuiltinCtx` (clock `now_ms`, `rng`, `dvars`, `inputs`, `players`,
  `unknowns`). Build it with `BuiltinCtx::for_request(ws, req)`: it fills `frame_s`, `rng`
  (`req.seed`; reseed per Monte Carlo run), dvars, inputs, `players` (via
  `builtins::players_from_inputs`, open entities, kind Player: use the same objects for
  `level.players`) and `engine` (the catalogue: a known engine builtin without a stub gives
  `Unknown("builtin <name>")`, else `NotABuiltin`). `call_builtin` logs its Unknowns itself
  (`ctx.note_unknown`, deduplicated and counted); fill `SimReport::unknowns` from
  `ctx.unknowns_with_counts()` plus the VM's own reasons. The VM keeps `ctx.now_ms` as the clock.
- **Requests (D).** `SimRequest::from_json` turns `"self": "players[N]"` into that player (the
  `players` input becomes a `List` of the same objects). `assume` keys are normalised to
  `"<rel>:<line>"` (a bare line is in the entry's file).
- **Defaults mode (C).** `SimRequest::defaults` (set with `with_defaults`, which also sets
  `on_unknown_branch: TakeFalse`): an unset field of an open object reads Undefined, a field
  or index of Undefined reads Undefined, `StoreField` on an Undefined read from an open path
  creates an open struct there (`Frame::origins` tracks where such Undefined values came
  from), `stop` inside a callee frame abandons that frame and gives the caller Unknown. Each
  guess goes to `SimReport::assumptions` (deduplicated by key, counted, ranked).
- **Reports (C fills, D renders).** `SimReport`/`ConstReport` field meanings are documented in
  `api.rs`; file labels are `FileMeta::rel`; `assume` keys are `"<rel>:<line>"`.

## Open questions

- Argument evaluation order (left to right here; the engine may evaluate right to left).
- `int / int`: truncation by default, `Semantics::int_division` switches it; report it when it
  mattered. Not settled by the sources (checked 2026-12-09): the IW5 docs
  (`gsc/variables.html`, `gsc/math_operators.html`) list `/` and `%` without saying what
  `5 / 2` gives, and gscvm's `docs/opcodes.md` marks `OP_Divide`/`OP_Modulus` "implemented"
  with no semantics note.
- Equality: gscvm's opcodes notes say `==` compares int and float numerically and
  string/istring/hash by their text, and `===` requires the same type; implemented so. A hash
  against a string is Unknown here (the hash has no text).
- Floats as text (`"" + 0.1`): C `%g` assumed (6 significant digits, `1.0` -> "1",
  `1234567.0` -> "1.23457e+06"); not confirmed by a source. `value::format_float`.
- Ints are kept as i64 with wrapping arithmetic; the engine's are 32-bit in older titles.
- Array iteration order (`foreach`, `getarraykeys`): insertion order here; check the research.
