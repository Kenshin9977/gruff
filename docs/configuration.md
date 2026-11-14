# Configuration

`gruff` reads the nearest `gruff.toml` at or above the first path given (or the working directory).
`.gruff.toml` and a `pyproject.toml` with a `[tool.gruff]` table work too. `--config <file>` picks a
file and `--isolated` ignores every configuration file.

The older names are still read: `gsc.toml`, `.gsc.toml` and `[tool.gsc]` in a `pyproject.toml`.
In one directory the order is `gruff.toml`, `.gruff.toml`, `gsc.toml`, `.gsc.toml`,
`pyproject.toml`, so `gruff.toml` wins when both exist (and `[tool.gruff]` over `[tool.gsc]`).
Likewise the data directory comes from `$GRUFF_DATA`, else `$GSC_DATA`, and discovery finds a
`gruff-data` folder as well as a `gsc-data` one.

## Reference

```toml
# Top level
game = "t7"            # game id or alias: t7, bo3, t6, bo2, iw5, mw3...
library = ["../share/raw"]   # library roots: read for name resolution, never reported on
hash_packages = ["../names"] # hash packages: names for hashed identifiers (BO3, BO4 and later)
mode = "retail"        # language server: "retail" (the game's compiler) or "community"
game-mode = "zm"       # the game mode of the project's files: sp, mp, zm or any
data-dir = "../gruff-data"     # language server: the gruff-data directory

[check]
select = ["E", "D", "B", "L"]
extend-select = ["B003"]
ignore = ["D004"]
preview = false

[check.per-file-ignores]
"*_debug.gsc" = ["B003"]
"scripts/zm/**" = ["F001"]

[game-modes]           # glob = game mode, first match wins, before game-mode
"maps/mp/gametypes/**" = "mp"

[format]
game = "t7"            # optional; wins over the top-level key for the style
style = "full"         # or "minimal" (whitespace only, every line break kept)
max_width = 100        # 20 to 1000
tab_width = 4          # the width of a tab when measuring a line
indent = "tabs"        # or "spaces"
indent_width = 4       # 1 to 16, with indent = "spaces"
brace_style = "next_line"    # or "same_line"
paren_spacing = "padded"     # "compact", "preserve"; the default follows the engine family
bracket_spacing = "compact"  # index brackets: "padded", "compact", "preserve"; per family
keyword_space = "space"      # between `if`... and `(`: "none", "preserve"; per family
wrap = "fill"          # or "one_per_line"
max_blank_lines = 1    # 0 to 10

[[registry]]           # a callback registry: see "Callback registries" below
register = "callbacks::register"   # or a list; `ns::name`, or `name` in any namespace
call = "callbacks::invoke"         # or a list
key_args = [0, 1]      # the key arguments (0-based), same positions in both
fn_arg = 2             # the `&f` argument of the registering function
```

| Key | Type | Meaning |
|---|---|---|
| `game` | string | The dialect. Without it the CLI uses `t7`; the language server guesses from the folder name, `#using` versus `#include` and client scripts. |
| `library` | list of paths | Library roots, relative to the file. Adds to `--library`. |
| `hash_packages` | list of paths | Hash packages (files or directories), relative to the file: names for the hashed identifiers of BO3, BO4 to BO7 and MWIII, shown in hover, completion and messages. Adds to `--hash-package`, the `gruff.hashPackages` editor setting and `$GSC_HASH_PACKAGES`. See [Hash packages](hash-packages.md). |
| `mode` | string | `retail` or `community`. Community compilers (gsc-tool, Plutonium) accept more, such as the Black Ops II preprocessor. `gruff parse --mode` on the command line. |
| `game-mode` | string | The game mode (`sp`, `mp`, `zm`, or `any` for none) of every file of the project, in the games with one executable per mode: only that mode's builtins are callable. Default: from each file's path. See [Game modes](modes.md). |
| `game-modes` | table | Glob to game mode, matched like `per-file-ignores`; the first match wins over `game-mode`. Library roots keep the path conventions. |
| `data-dir` | path | The gruff-data directory, for the language server. The CLI takes `--data-dir` or `GRUFF_DATA`. |
| `check.select` | list | Replaces the default selection. Codes (`B001`), prefixes (`B`, `E02`), names (`unknown-builtin`) or `ALL`. |
| `check.extend-select` | list | Adds to the selection. |
| `check.ignore` | list | Removes from the selection. |
| `check.preview` | bool | Enables the preview rules. |
| `check.per-file-ignores` | table | Glob to codes. `*` and `?` stay in one path component, `**` spans several, a pattern without `/` matches the file name anywhere. |
| `registry` | list of tables | Callback registries (`[[registry]]`): calls by literal keys linked to the functions registered under them. See [Callback registries](#callback-registries). |
| `format.*` | | The formatter's style; see [The formatter](formatter.md) for every key and its per-game default. Unknown keys under `[format]` are errors. |

The `[check]` keys may also sit at the top level.

## Selection

Stable rules are on by default; preview rules need `--preview` or `preview = true`. The file is
one layer and the command line another, applied in that order. In a layer, `select` replaces what
the layers below enabled, `extend-select` adds and `ignore` removes. When several selectors match
a code, the most specific wins (`ALL` < `B` < `B0` < `B001`); on a tie, `ignore` wins.

A preview rule reports a **hint**: shown and counted apart (`Found 3 errors and 12 hints.`), SARIF
level `note`, a hint in an editor, and never on its own a reason for a non-zero exit code. Only
the stable rules fail a run, so `preview = true` is safe to leave on in a build. What a rule has
to measure before it leaves preview is in `docs/rules/precision.toml`, checked by a test, and
`tools/precision.py` says when a record stops matching what the rule reports.

## Callback registries

Some scripts keep functions in a table keyed by literals and call them later through a
dispatcher: the call names only the dispatcher, never the function it ends up running.

```gsc
// scripts/doors.gsc
callbacks::register( #"doors", #"open", &on_open );
// scripts/player.gsc
level callbacks::invoke( #"doors", #"open", door );   // runs doors::on_open
```

A `[[registry]]` table declares such a registry: which functions register into it (`register`),
which ones call through it (`call`), which arguments are the keys (`key_args`, the same positions
in both) and which argument of a registering function is the function (`fn_arg`). Each one is
`ns::name`, or `name` alone for any namespace; a bare call in that namespace counts, and in the
games that hash identifiers a name and its hash (`namespace_1a2b::function_3c4d`) are the same.

```toml
[[registry]]
register = "callbacks::register"
call = ["callbacks::invoke", "callbacks::invoke_threaded"]
key_args = [0, 1]
fn_arg = 2
```

A call whose keys are all literals (`#"..."` hashes, which match their `#"hash_..."` spelling,
`"strings"`, `%"..."` and `@"..."` strings, integers) then also reaches every function registered
under the same keys anywhere in the workspace:

- `gruff index` writes one extra `CALLS.tsv` row per such function, right after the call's own
  row, with resolution `registry` (same caller, kind, receiver and `at`). The columns do not
  change; without a `[[registry]]` the index is byte for byte what it was. `gruff index` reads
  only the `[[registry]]` tables of the nearest `gruff.toml` (`--config <file>`, `--isolated`).
- The language server's go to definition on the call goes to the dispatcher and to the
  registered functions; the call hierarchy lists the call among the function's incoming calls
  and the function among the caller's outgoing calls.
- The MCP server: `gsc_callers` marks such callers `(registry)`, `gsc_callees` lists the
  functions as `registry ns::f`, `gsc_definition` at the call's position adds a `registry ->` line
  per function, and `gsc_workspace` counts registrations and linked calls.

Nothing is guessed: a registration or a call with a key that is not a literal (a variable, a
field, a concatenation, a call) is left out, and so is a registration whose function does not
resolve. The edges say what a call may reach, not what is registered at a given moment: an
unregistration is not followed, and a call reaches every function ever registered under its
keys. References and rename are unchanged (the call's text names the dispatcher).

The registry functions are matched by the name written at the call, not by their definition,
which a decompiled corpus often lacks. Registries belong to the scripts, not to the engine, which
is why they are declared in `gruff.toml` and not in a gruff-data profile. For Black Ops 7
(`t11`, scripts decompiled by acts), the main one is:

```toml
[[registry]]
register = "namespace_60b3bdcc70f79fc6::function_de57f49b8df192cc"
call = "namespace_60b3bdcc70f79fc6::function_81557bcd4ddf6a05"
key_args = [0, 1]
fn_arg = 2
```

## Suppression comments

- `// gsc: ignore[B001, L001]` suppresses those codes on its line; alone on its line, it also
  covers the next line.
- `// gsc: ignore-file[B001]` anywhere in a file suppresses them in the whole file.
- `// gsc: ignore` without a list suppresses every code.
- `// gruff: ignore[...]` and `// gruff: ignore-file[...]` are the same comments under the tool's
  name.
- Unused suppressions are reported as [S100](rules/S100.md).
