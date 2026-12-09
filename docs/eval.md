# The evaluator: constants and simulation

Questions about game scripts are often numeric: how long a meter takes to fill, what a perk
costs with three perks owned, how many zombies a round spawns. Reading the code and doing the
arithmetic goes wrong easily (a gain per server frame read as a gain per second). The
evaluator (`crates/gsc_eval`) answers by running the slice of script instead, outside the
game.

There is no engine. What the game would provide (players, entities, dvars, `level` fields set
by other scripts, engine builtins such as traces) is either **given as input** or stays
**unknown**, and every report says which unknown reached the result. Nothing but GSC semantics
on values runs: no file, process or network access, so the tools are safe to give to an agent.

Two levels:

- **constants**: constant propagation over one function, without running it. Each assignment
  to a local, `level.x` or `self.x` gets its value when the code alone decides it, `varies (in
  loop at line N)` inside a loop, or `unknown (why)`; loops whose waits are known get their
  timing (`one pass lasts 0.1 s ... so 10 passes per second`). Waits round up to whole server
  frames of `frame_s` (default 0.05 s).
- **simulate**: runs one entry function on a virtual clock, with the functions it calls,
  threads, `wait`, `notify` / `waittill` / `endon`, and bounded fuel.

## Running it

From an agent, through [the MCP server](mcp.md): `gsc_constants {name, file?, frame_s?}` and
`gsc_simulate {name, file?, args?, self?, inputs?, players?, ents?, dvars?, assume?, skip?, frame_s?,
max_time_s?, max_steps?, seed?, runs?, watch?, notify_at?}`.

From the command line, on a workspace loaded like `gruff mcp` loads it (the folders default to
the working directory; `--game`, `--data-dir`, `--library`, `--mode`, `--hash-package` as for
`gruff mcp`):

```sh
gruff eval constants zm_meter::fill_meter
gruff eval constants zm_meter::fill_meter --frame-s 0.1
gruff eval simulate zm_meter::fill_meter --inputs '{"args": [100], "players": 2}'
gruff eval simulate fill_meter --file zm/zm_meter.gsc --inputs @request.json
```

## The request

Every key is optional; an unknown key is an error, so a typo is never silently ignored.

| Key | Value |
|---|---|
| `args` | The entry function's arguments, in order. JSON numbers (integral: int, else float), strings, `true`/`false` (1/0), `null` (undefined), arrays, objects (structs). |
| `self` | `self` of the entry: an object of its known fields (`{"health": 100, "classname": "player"}`; `classname` makes it an entity of that kind), or `"players[N]"` for one of `players` (the same object `getplayers()` returns). Default: an object whose fields are all unknown. |
| `inputs` | Game state by path: `{"level.round_number": 5, "self.score": 500, "level.zombie_vars.x": 2}`, or grouped `{"level": {"round_number": 5}}`. Roots: `level`, `self`, `game`, `anim`, `world`. |
| `players` | What `getplayers()` and `level.players` give: a count (`4`: four players, fields unknown) or a list of objects (`[{"health": 100, "team": "allies"}, {}]`). |
| `ents` | Entities and structs for `getent`, `getentarray`, `getstruct`, `getstructarray`, keyed `"<key>=<value>"` as the call names them: `{"targetname=door": [{"origin": ...}]}`; `"*"` for the calls without arguments. |
| `dvars` | Dvar values by name: `{"scr_zombie_speed": 2}`. |
| `assume` | Branch conditions to take as true or false where the value is unknown, by `"file:line"` as the report prints it (a bare line number is in the entry's file): `{"scripts/zm/zm_meter.gsc:41": true}`. |
| `frame_s` | Server frame length in seconds (default 0.05). Waits round up to whole frames. |
| `skip` | Calls not to run, by `name` or `ns::name` (script functions or builtins): a list (`["zm_quest::set_progress"]`: each call gives `unknown (skipped call ...)`) or an object giving the value each returns (`{"zm_round::is_special_round": 0, "show_ui": null}`). A thread call does nothing. For side calls (UI, sound, dialogue) and predicates that would stop the run on game state the question does not need. When the run stops inside a call made by the entry function, the report names that call. |
| `max_time_s`, `max_steps` | Limits: virtual time (default 3600 s) and instructions executed (default 2,000,000). Also `max_depth` (64) and `max_threads` (512). |
| `seed` | Concrete random values from this seed. Without it, random builtins give ranges: `randomint(10)` is `0 .. 9`. |
| `runs` | Monte Carlo: run this many times (seeds `seed`, `seed+1`...) and report min / median / max of the time and of the watched values; a target written in only some runs says in how many (`set in 93 of 300 runs`), e.g. which element of an input array a random pick changed. |
| `watch` | More targets to trace besides the entry's locals and the `level.*` / `self.*` fields: `["level.zombie_vars.x"]`. |
| `notify_at` | Events to send at a virtual time: `[{"at": 2.5, "target": "level", "event": "start_of_round", "args": []}]`. Targets: `level`, `self`, `players[N]`, `level.x`. |
| `int_division` | `"truncate"` (default) or `"float"`: how `int / int` behaves, an open question for some games. |

A field that was neither given nor written by the simulated code reads as **unknown** on the
game's objects (`level`, `self`, players, entities from `ents`), never as undefined: the
simulator must not pretend a game value is missing. Objects the simulated code creates
(`spawnstruct()`, `[]`, `{}`) behave as in the game: a missing field is undefined.

## Calls and builtins

Script calls resolve like go-to-definition: the namespace in effect, `#using` / `#include`,
`ns::name` and path qualifiers, hashed names, private functions only from their own file. A
name the resolver leaves unresolved falls back to any function of that name in the workspace
(same file, then same namespace, then same root). Function pointers (`&name`, `[[ f ]]()`)
resolve the same way.

A script function always wins over a builtin stub, so `array::add`, `math::clamp` or
`flag::set` run as script when their file is in the workspace (give the game's scripts with
`--library`). Engine builtins come from a stub table: math (vectors included; angles in
degrees), random, type checks, arrays, strings, `gettime` (the virtual clock), `spawnstruct`,
`getdvar*` / `setdvar` (from `dvars`), `getent*` / `getstruct*` (from `ents`), `getplayers`,
`isalive` (from `isalive` or `health`), and printing, sounds and effects (no effect). An entity
method reads the field of the same meaning when the object has it (`getorigin()` reads
`origin`, any other method a field named like it). Any other builtin the game's catalogue
knows gives `unknown (builtin <name>)`; a name that is neither a script function nor a
builtin gives `unknown (unresolved call <name>)`.

## The report

```text
simulate zm_meter::fill_meter
outcome: returned 100
virtual time: 2.5 s, 1312 steps
trace (4 writes to watched variables):
  t=0 line 12: meter = 0
  t=0..2.45 line 16: meter x50 (2 .. 100)
  t=2.5 line 19: level.meter_full = 1
  t=2.5 line 20: self.meter_time = 2500
final locals:
  meter = 100
  step = 2
level writes:
  level.meter_full = 1
```

A loop writing the same target from the same line is folded after three writes into `xN
(first .. last)` with the time span. Long traces keep their head and tail and say how many
lines were left out; the whole report stays under about 4 KB.

When a branch depends on something unknown, the run stops there (no path forking):

```text
simulate zm_meter::fill_meter
outcome: stopped at scripts/zm/zm_meter.gsc:14: condition unknown because builtin getdvarint("scr_meter_fast"): dvar not given
virtual time: 0 s, 9 steps
unknowns that influenced the result:
  builtin getdvarint("scr_meter_fast"): dvar not given
hint: give the missing value as input, or continue with "assume": {"scripts/zm/zm_meter.gsc:14": true} (or false)
```

Give the dvar (`"dvars": {"scr_meter_fast": 0}`) or the branch (`"assume": {"14": false}`) and
run again. Unknowns met on the way that did not reach the result are listed apart, with their
counts. Threads still waiting at the end are listed with what they wait for; an event nobody
sends can be given with `notify_at`.

With `runs`, the report adds the distributions:

```text
monte carlo: 200 runs
  time (s): min 12 / median 15.5 / max 21
  level.hits: min 1 / median 3 / max 7
  outcomes: returned: 200
```

## Limits

- No engine: entities do not move, traces and physics are unknown, nothing spawns unless the
  inputs give it. A question that depends on them needs those values as inputs.
- No path forking: an unknown condition stops the thread unless `assume` decides it.
- Ranges are intervals: arithmetic on them is sound but can be wide; `seed` and `runs` give
  concrete values and distributions instead.
- Frame and scheduling: waits round up to whole frames (`frame_s`); threads run in wake time
  order, ties in spawn order, which follows the engine closely but not exactly.
- `int / int` truncates by default; `int_division` switches it, and the report says when it
  mattered.
