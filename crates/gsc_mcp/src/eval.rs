//! `gsc_constants` and `gsc_simulate`: the partial evaluator (`gsc_eval`) as tools.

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
and report: how it ended (returned value, stopped, limit, threads still waiting), the virtual \
time, the writes to its locals and to level./self. fields (loops folded as `xN (first .. \
last)`), and the unknowns. Use it for numeric questions (\"how long does this take\", \"what does \
this return with 3 players\") instead of doing the arithmetic by reading. There is no engine: \
what the game would provide (dvars, entities, players, level fields set elsewhere, engine \
builtins) is either given as input or is `unknown (why)`, and the report says which unknown \
reached the result. A branch on an unknown condition stops the run at file:line; give the \
missing value as input or pass `assume` {\"file:line\": true|false} to continue (no path \
forking). Random builtins give ranges (randomint(10) = 0 .. 9) unless `seed` is set; `runs` > \
1 repeats with seeds and reports min/median/max.";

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
    let req: Map<String, Value> = args
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !matches!(k.as_str(), "name" | "file"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let req = SimRequest::from_json(ws, def, &Value::Object(req))?;
    let mut out = gsc_eval::simulate(ws, &req).to_text_in(ws);
    out.extend(note);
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
}
