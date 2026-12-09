//! `gsc_constants`, `gsc_simulate` and `gsc_sim_rank`: the partial evaluator (`gsc_eval`) as
//! tools.

use gsc_eval::link::function_candidates;
use gsc_eval::{find_function, SimRequest};
use gsc_sema::{DefId, Workspace};
use serde_json::{json, Map, Value};

pub const CONSTANTS_DESCRIPTION: &str =
    "Constant propagation over one function, without running it: \
for each assignment to a local, `level.x` or `self.x`, the value when the code alone decides it \
(literals, arithmetic, locals set before), `varies (in loop at line N)` inside loops, or \
`unknown (why)`; and the timing of loops whose waits are known (`wait 0.05 per iteration`). \
Use it first for questions such as \"what is this constant\" or \"how often does this loop run\"; \
use gsc_simulate when the answer needs the code to run (loops, calls, threads).";

pub const SIMULATE_DESCRIPTION: &str = "Run one GSC function outside the game, on a virtual clock \
(waits advance it; frame 0.05 s by default), with its calls, threads, notify/waittill/endon, \
and report: how it ended (returned value, limit, threads still waiting), the virtual time, the \
writes to its locals and to level./self. fields (loops folded as `xN (first .. last)`: \
`t=0..49.9 s line 10379: level.x written 500 times, 0.1 first, 50 last (at t=49.9 s)` means 50 was reached after 49.9 s of game time, in 500 passes), and the \
unknowns. Use it for numeric questions (\"how long does this take\", \"what does this return with \
3 players\") instead of doing the arithmetic by reading. There is no engine: what the game \
would provide (players, dvars, entities, level fields set elsewhere) is given as input or \
guessed. Defaults mode is on: a game field nobody set reads as undefined, an unknown condition \
takes the false branch, a call that fails inside is abandoned (returns unknown) and the caller \
goes on; the run does not stop for them. Each guess is listed under `assumptions`, most \
influential first, and the `hint` line names the single most useful input to give next. Read \
the assumptions before trusting a number: when one matters to the question, override it with \
`inputs`/`players`/`dvars` (the value), `assume` {\"file:line\": true} (the branch) or `skip` \
{\"ns::f\": value} (the call), and run again. Usually give `players` with the fields the code \
reads on them. Pass `defaults: false` for strict runs that stop at the first unknown. Random \
builtins give ranges (randomint(10) = 0 .. 9) unless `seed` is set; `runs` > 1 repeats with \
seeds and reports min/median/max. To choose among several candidate functions first, use \
gsc_sim_rank.";

pub const SIM_RANK_DESCRIPTION: &str = "Rank functions by how much they are worth simulating with \
gsc_simulate, without running them: a cheap static score from loops containing a wait, random \
calls, arithmetic assignments and comparisons against numbers. Returns one line per function, \
best first: score, name, file:line, and what was counted.";

/// The properties of both tools; `sim`: those of gsc_simulate too.
pub fn eval_props(sim: bool) -> Value {
    let mut p = json!({
        "name": { "type": "string",
                  "description": "The function: `name` or `ns::name` (any case)." },
        "file": { "type": "string",
                  "description": "When several files define it: the file path or its end (`zm/zm_perks.gsc`)." },
    });
    if !sim {
        if let Value::Object(m) = &mut p {
            m.insert(
                "frame_s".to_owned(),
                json!({ "type": "number", "exclusiveMinimum": 0,
                        "description": "Server frame length in seconds for rounding waits and waitframe (default 0.05)." }),
            );
        }
        return p;
    }
    let extra = json!({
        "args": { "type": "array",
                  "description": "The function's arguments in order: numbers, strings, true/false (1/0), null (undefined), arrays, objects (structs)." },
        "self": { "description": "`self` of the function: an object of its known fields (`{\"health\": 100, \"classname\": \"player\"}`), or \"players[N]\" for one of `players`. Default: an object whose fields are all unknown.",
                  "anyOf": [{ "type": "object" }, { "type": "string" }] },
        "inputs": { "type": "object",
                    "description": "Game state the code reads, by path: `{\"level.round_number\": 5, \"self.score\": 500}` or grouped `{\"level\": {\"round_number\": 5}}`. Roots: level, self, game, anim, world. A field neither given nor set by the simulated code reads as unknown, not undefined." },
        "players": { "description": "The players `getplayers()` / `level.players` returns: a count (fields unknown) or a list of objects with their fields (`[{\"health\": 100, \"team\": \"allies\"}]`).",
                     "anyOf": [{ "type": "integer", "minimum": 0, "maximum": 64 }, { "type": "array", "items": { "type": "object" } }] },
        "ents": { "type": "object",
                  "description": "Entities and structs for getent/getentarray/getstruct/getstructarray, keyed \"<key>=<value>\" as the call names them: `{\"targetname=door\": [{\"origin\": ...}]}`." },
        "dvars": { "type": "object", "description": "Dvar values by name: `{\"scr_zombie_speed\": 2}`. A dvar not given is unknown." },
        "assume": { "type": "object",
                    "description": "Branch conditions to take as true/false where the value is unknown, by \"file:line\" as the report prints it (a bare line number means the function's file): `{\"scripts/zm/x.gsc:120\": true}`.",
                    "additionalProperties": { "type": "boolean" } },
        "defaults": { "type": "boolean",
                      "description": "Defaults mode, on unless false: unset game fields read undefined, unknown conditions take the false branch, failing calls are abandoned; each guess is listed under `assumptions`. false: stop at the first unknown instead." },
        "frame_s": { "type": "number", "exclusiveMinimum": 0, "description": "Server frame length in seconds (default 0.05)." },
        "skip": { "anyOf": [{ "type": "array", "items": { "type": "string" } }, { "type": "object" }],
                  "description": "Calls not to run, by `name` or `ns::name` (script functions or builtins): a list (each call gives `unknown (skipped call ...)`) or an object of the values they return (`{\"zm_round::is_special_round\": 0}`). For side calls (UI, sound, dialogue) and predicates that stop the run on game state the question does not need; the report names the call when a run stops inside one." },
        "max_time_s": { "type": "number", "exclusiveMinimum": 0, "description": "Stop after this much virtual time (default 3600)." },
        "max_steps": { "type": "integer", "minimum": 1, "description": "Stop after this many instructions (default 2000000)." },
        "seed": { "type": "integer", "minimum": 0, "description": "Concrete random values from this seed instead of ranges." },
        "runs": { "type": "integer", "minimum": 1, "maximum": 10000,
                  "description": "Monte Carlo: run this many times with seeds seed, seed+1... and report min/median/max of the time and of the watched values." },
        "watch": { "type": "array", "items": { "type": "string" },
                   "description": "More targets to trace besides the function's locals and level./self. fields: `level.zombie_vars.x`." },
        "notify_at": { "type": "array", "items": { "type": "object" },
                       "description": "Events to send at a virtual time: `[{\"at\": 2.5, \"target\": \"level\", \"event\": \"start_of_round\", \"args\": []}]` (target: level, self, players[N], level.x)." },
    });
    if let (Value::Object(p), Value::Object(e)) = (&mut p, extra) {
        p.extend(e);
    }
    p
}

/// The function a request names, with a note when other definitions share the name.
fn entry(ws: &Workspace, args: &Value) -> Result<(DefId, Option<String>), String> {
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("`name` is required")?;
    let file = args.get("file").and_then(Value::as_str);
    let def = find_function(ws, name, file)?;
    let all = function_candidates(ws, name);
    let note = (all.len() > 1 && file.is_none_or(|f| f.trim().is_empty())).then(|| {
        let others: Vec<String> = all
            .iter()
            .filter(|&&d| d != def)
            .take(8)
            .map(|&d| format!("{} ({})", ws.def(d).qualified(), ws.file(d.file).meta.rel))
            .collect();
        format!(
            "note: {} definitions match `{name}`; this is {} ({}). Others (pass `file`): {}\n",
            all.len(),
            ws.def(def).qualified(),
            ws.file(def.file).meta.rel,
            others.join(", ")
        )
    });
    Ok((def, note))
}

pub fn constants(ws: &Workspace, args: &Value) -> Result<String, String> {
    let (def, note) = entry(ws, args)?;
    let frame_s = match args.get("frame_s") {
        None | Some(Value::Null) => gsc_eval::consts::FRAME_S,
        Some(v) => v
            .as_f64()
            .filter(|f| f.is_finite() && *f > 0.0)
            .ok_or("`frame_s` must be a positive number of seconds")?,
    };
    let mut out = gsc_eval::constants_with_frame(ws, def, frame_s).to_text();
    out.extend(note);
    Ok(out)
}

pub fn simulate(ws: &Workspace, args: &Value) -> Result<String, String> {
    let (def, note) = entry(ws, args)?;
    let mut req: Map<String, Value> = args
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !matches!(k.as_str(), "name" | "file"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    // Defaults mode unless the caller turns it off.
    req.entry("defaults".to_owned())
        .or_insert(Value::Bool(true));
    let req = SimRequest::from_json(ws, def, &Value::Object(req))?;
    let mut out = gsc_eval::simulate(ws, &req).to_text_in(ws);
    out.extend(note);
    Ok(out)
}

/// The properties of gsc_sim_rank.
pub fn rank_props() -> Value {
    json!({
        "names": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 50,
                   "description": "The candidate functions: `name` or `ns::name`." },
        "file": { "type": "string",
                  "description": "When several files define a name: the file path or its end." },
    })
}

/// gsc_sim_rank: each named function's [`gsc_eval::sim_interest`], best first.
pub fn sim_rank(ws: &Workspace, args: &Value) -> Result<String, String> {
    let names: Vec<&str> = args
        .get("names")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::trim).collect())
        .unwrap_or_default();
    let names: Vec<&str> = names.into_iter().filter(|n| !n.is_empty()).collect();
    if names.is_empty() {
        return Err("`names` must list at least one function".to_owned());
    }
    let file = args.get("file").and_then(Value::as_str);
    let mut rows: Vec<(u32, String)> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for n in names.iter().take(50) {
        match find_function(ws, n, file) {
            Ok(def) => {
                let i = gsc_eval::sim_interest(ws, def);
                let d = ws.def(def);
                let data = ws.file(def.file);
                let text = data.text();
                let o = usize::from(d.range.start()).min(text.len());
                let line = text[..o].matches('\n').count() + 1;
                rows.push((
                    i.score,
                    format!(
                        "{:>3}  {} ({}:{line}): {}",
                        i.score,
                        d.qualified(),
                        data.meta.rel,
                        i.reason()
                    ),
                ));
            }
            Err(e) => missing.push(format!("  {n}: {e}")),
        }
    }
    rows.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out = String::from("score  function (file:line): what was counted\n");
    for (_, r) in rows {
        out.push_str(&r);
        out.push('\n');
    }
    if !missing.is_empty() {
        out.push_str("not found:\n");
        out.push_str(&missing.join("\n"));
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gsc_sema::{Profile, Root};
    use gsc_syntax::Dialect;

    fn ws() -> Workspace {
        let mut ws = Workspace::new(Profile::new(Dialect::superset(), None, None)).with_jobs(1);
        let root = ws.add_root(Root::new("fixture"));
        for (rel, text) in [
            (
                "scripts/a.gsc",
                "#namespace a;\nfunction f( n )\n{\n    x = 2;\n    return n + x;\n}\n",
            ),
            ("scripts/b.gsc", "#namespace b;\nfunction f()\n{\n}\n"),
            (
                "scripts/c.gsc",
                "#namespace c;\nfunction g()\n{\n    if ( level.on )\n    {\n        return 1;\n    }\n    return 2;\n}\n\
                 function h()\n{\n    t = 0;\n    while ( t < 5 )\n    {\n        t += 0.5;\n        wait 0.1;\n    }\n    return t;\n}\n",
            ),
        ] {
            ws.add_file(root, std::path::Path::new("fixture").join(rel), rel, text);
        }
        ws
    }

    #[test]
    fn schemas_list_the_arguments() {
        let p = eval_props(false);
        assert_eq!(p.as_object().unwrap().len(), 3);
        assert!(p.get("frame_s").is_some());
        let p = eval_props(true);
        for k in [
            "name",
            "file",
            "args",
            "self",
            "inputs",
            "players",
            "dvars",
            "assume",
            "frame_s",
            "max_time_s",
            "seed",
            "runs",
        ] {
            assert!(p.get(k).is_some(), "{k}");
        }
    }

    #[test]
    fn ambiguous_names_get_a_note() {
        let ws = ws();
        let t = constants(&ws, &json!({ "name": "f" })).unwrap();
        assert!(
            t.contains("a::f") && t.contains("note: 2 definitions"),
            "{t}"
        );
        assert!(t.contains("b::f (scripts/b.gsc)"), "{t}");
        let t = constants(&ws, &json!({ "name": "f", "file": "b.gsc" })).unwrap();
        assert!(
            t.contains("b::f") && !t.contains("definitions match"),
            "{t}"
        );
        assert!(constants(&ws, &json!({})).is_err());
    }

    #[test]
    fn simulate_passes_the_request_on() {
        let ws = ws();
        let t = simulate(&ws, &json!({ "name": "a::f", "args": [3], "seed": 1 })).unwrap();
        assert!(t.starts_with("simulate a::f\n"), "{t}");
        let e = simulate(&ws, &json!({ "name": "a::f", "players": "lots" })).unwrap_err();
        assert!(e.contains("players"), "{e}");
    }

    #[test]
    fn simulate_is_in_defaults_mode_unless_told_otherwise() {
        let ws = ws();
        let t = simulate(&ws, &json!({ "name": "c::g" })).unwrap();
        assert!(t.contains("outcome: returned 2"), "{t}");
        assert!(
            t.contains("line 4: level.on assumed undefined") && t.contains("\"level.on\""),
            "{t}"
        );
        let t = simulate(&ws, &json!({ "name": "c::g", "defaults": false })).unwrap();
        assert!(t.contains("outcome: stopped at scripts/c.gsc:4"), "{t}");
        let t = simulate(&ws, &json!({ "name": "c::g", "inputs": { "level.on": 1 } })).unwrap();
        assert!(
            t.contains("outcome: returned 1") && !t.contains("assum"),
            "{t}"
        );
    }

    #[test]
    fn sim_rank_sorts_by_score() {
        let ws = ws();
        let t = sim_rank(&ws, &json!({ "names": ["c::g", "c::h", "nope"] })).unwrap();
        let lines: Vec<&str> = t.lines().collect();
        assert!(
            lines[1].contains("c::h (scripts/c.gsc:10): 1 loop with wait"),
            "{t}"
        );
        assert!(lines[2].contains("c::g (scripts/c.gsc:2)"), "{t}");
        assert!(t.contains("not found:\n  nope:"), "{t}");
        assert!(sim_rank(&ws, &json!({ "names": [] })).is_err());
        assert!(rank_props().get("names").is_some());
    }
}
