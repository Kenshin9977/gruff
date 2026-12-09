//! `SimRequest::from_json`: the JSON arguments of `gsc_simulate` / `gruff eval simulate`.

use std::cell::RefCell;
use std::rc::Rc;

use gsc_sema::{DefId, Workspace};
use serde_json::{Map, Value as J};

use super::{Inputs, Players, ScheduledNotify, SimRequest};
use crate::builtins::players_from_inputs;
use crate::value::{from_json, EntityKind, Fields, IntDivision, Value};

/// The keys a request may hold.
pub const KEYS: &[&str] = &[
    "args",
    "self",
    "inputs",
    "players",
    "ents",
    "dvars",
    "assume",
    "frame_s",
    "max_time_s",
    "max_steps",
    "max_depth",
    "max_threads",
    "seed",
    "runs",
    "watch",
    "notify_at",
    "trace_repeat",
    "int_division",
    "skip",
    "defaults",
];

/// The objects an input path may start with.
const ROOTS: &[&str] = &["level", "self", "game", "anim", "world"];

/// Most Monte Carlo runs one request may ask for.
pub const MAX_RUNS: u32 = 10_000;

pub fn parse(ws: &Workspace, entry: DefId, j: &J) -> Result<SimRequest, String> {
    let mut req = SimRequest::new(entry);
    let m = match j {
        J::Null => return Ok(req),
        J::Object(m) => m,
        _ => return Err("the request must be a JSON object".to_owned()),
    };
    if let Some(k) = m.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(format!(
            "unknown request key `{k}`; expected one of: {}",
            KEYS.join(", ")
        ));
    }
    if let Some(a) = m.get("args") {
        let J::Array(a) = a else {
            return Err("`args` must be an array of the entry function's arguments".to_owned());
        };
        req.args = a.iter().map(from_json).collect();
    }
    if let Some(p) = m.get("players") {
        req.inputs.players = Some(players(p)?);
    }
    if let Some(i) = m.get("inputs") {
        req.inputs.paths = paths(i)?;
    }
    if let Some(e) = m.get("ents") {
        req.inputs.ents = ents(e)?;
    }
    if let Some(s) = m.get("self") {
        req.self_obj = Some(self_obj(s, &mut req.inputs)?);
    }
    if let Some(d) = m.get("dvars") {
        let J::Object(d) = d else {
            return Err("`dvars` must be an object {\"name\": value}".to_owned());
        };
        req.dvars = d
            .iter()
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), from_json(v)))
            .collect();
    }
    if let Some(a) = m.get("assume") {
        let rel = &ws.file(entry.file).meta.rel;
        req.assume = assume(a, rel)?;
    }
    if let Some(x) = positive(m, "frame_s")? {
        req.frame_s = x;
    }
    if let Some(x) = positive(m, "max_time_s")? {
        req.max_time_s = x;
    }
    if let Some(x) = count(m, "max_steps", u64::MAX)? {
        req.max_steps = x;
    }
    if let Some(x) = count(m, "max_depth", 10_000)? {
        req.max_depth = x as u32;
    }
    if let Some(x) = count(m, "max_threads", 100_000)? {
        req.max_threads = x as u32;
    }
    if let Some(x) = count(m, "trace_repeat", 1_000)? {
        req.trace_repeat = x as u32;
    }
    if let Some(s) = m.get("seed") {
        req.seed = Some(s.as_u64().ok_or("`seed` must be a non-negative integer")?);
    }
    if let Some(x) = count(m, "runs", MAX_RUNS as u64)? {
        req.runs = x as u32;
        if req.runs > 1 && req.seed.is_none() {
            req.seed = Some(0);
        }
    }
    if let Some(w) = m.get("watch") {
        req.watch = strings(w, "watch")?
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
    }
    if let Some(s) = m.get("skip") {
        let name = |s: &str| s.trim().trim_end_matches("()").trim().to_ascii_lowercase();
        req.skip = match s {
            J::Object(o) => o
                .iter()
                .map(|(k, v)| (name(k), Some(from_json(v))))
                .collect(),
            _ => strings(s, "skip")
                .map_err(|_| {
                    "`skip` must be a list of function names, or an object {\"name\": value \
                     returned}"
                        .to_owned()
                })?
                .iter()
                .map(|s| (name(s), None))
                .collect(),
        };
        req.skip.retain(|(n, _)| !n.is_empty());
    }
    if let Some(n) = m.get("notify_at") {
        req.notify_at = notify_at(n)?;
    }
    if let Some(d) = m.get("defaults") {
        let on = match d {
            J::Bool(b) => *b,
            J::Null => false,
            _ => return Err("`defaults` must be true or false".to_owned()),
        };
        req = req.with_defaults(on);
    }
    if let Some(d) = m.get("int_division") {
        req.semantics.int_division = match d.as_str() {
            Some("truncate") => IntDivision::Truncate,
            Some("float") => IntDivision::Float,
            _ => return Err("`int_division` must be \"truncate\" or \"float\"".to_owned()),
        };
    }
    Ok(req)
}

fn positive(m: &Map<String, J>, k: &str) -> Result<Option<f64>, String> {
    match m.get(k) {
        None => Ok(None),
        Some(v) => match v.as_f64() {
            Some(x) if x > 0.0 && x.is_finite() => Ok(Some(x)),
            _ => Err(format!("`{k}` must be a positive number of seconds")),
        },
    }
}

fn count(m: &Map<String, J>, k: &str, max: u64) -> Result<Option<u64>, String> {
    match m.get(k) {
        None => Ok(None),
        Some(v) => match v.as_u64() {
            Some(x) if x >= 1 && x <= max => Ok(Some(x)),
            _ => Err(format!("`{k}` must be an integer from 1 to {max}")),
        },
    }
}

fn strings(v: &J, k: &str) -> Result<Vec<String>, String> {
    match v {
        J::String(s) => Ok(vec![s.trim().to_owned()]),
        J::Array(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(|s| s.trim().to_owned())
                    .ok_or_else(|| format!("`{k}` must be a list of strings"))
            })
            .collect(),
        _ => Err(format!("`{k}` must be a list of strings")),
    }
}

/// An open object (a game object given in part) from a JSON object: fields by lower-case
/// name; an entity of `kind` when given.
pub fn open_object(j: &Map<String, J>, label: &str, kind: Option<EntityKind>) -> Value {
    let mut f = Fields::open(label);
    for (k, v) in j {
        f.set(k.trim().to_ascii_lowercase().into(), from_json(v));
    }
    let f = Rc::new(RefCell::new(f));
    match kind {
        Some(k) => Value::Entity(f, k),
        None => Value::Struct(f),
    }
}

/// The entity kind a `classname` field names.
fn kind_of(j: &Map<String, J>) -> Option<EntityKind> {
    let c = j.get("classname")?.as_str()?.trim().to_ascii_lowercase();
    Some(match c.as_str() {
        "player" => EntityKind::Player,
        "actor" => EntityKind::Actor,
        "script_model" => EntityKind::ScriptModel,
        "script_origin" => EntityKind::ScriptOrigin,
        "vehicle" | "script_vehicle" => EntityKind::Vehicle,
        t if t.starts_with("trigger") => EntityKind::Trigger,
        _ => EntityKind::Other(c.as_str().into()),
    })
}

fn players(p: &J) -> Result<Players, String> {
    let err = || "`players` must be a count (0 to 64) or a list of player objects".to_owned();
    match p {
        J::Number(_) => match p.as_u64() {
            Some(n) if n <= 64 => Ok(Players::Count(n as u32)),
            _ => Err(err()),
        },
        J::Array(a) if a.len() <= 64 => a
            .iter()
            .enumerate()
            .map(|(i, x)| match x {
                J::Object(o) => Ok(open_object(
                    o,
                    &format!("players[{i}]"),
                    Some(EntityKind::Player),
                )),
                J::Null => Ok(open_object(
                    &Map::new(),
                    &format!("players[{i}]"),
                    Some(EntityKind::Player),
                )),
                _ => Err(err()),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Players::List),
        _ => Err(err()),
    }
}

/// `inputs`: `{"level.x": 1, "self.a.b": 2}` or grouped `{"level": {"x": 1}}`.
fn paths(i: &J) -> Result<std::collections::BTreeMap<String, Value>, String> {
    let J::Object(m) = i else {
        return Err("`inputs` must be an object {\"level.x\": value, ...}".to_owned());
    };
    let mut out = std::collections::BTreeMap::new();
    for (k, v) in m {
        let k = k.trim().to_ascii_lowercase();
        let root = k.split('.').next().unwrap_or("");
        if !ROOTS.contains(&root) {
            return Err(format!(
                "input `{k}`: a path must start with one of {} (players, ents and dvars are \
                 keys of their own)",
                ROOTS.join(", ")
            ));
        }
        match v {
            J::Object(o) if k == root => {
                for (sub, x) in o {
                    out.insert(
                        format!("{root}.{}", sub.trim().to_ascii_lowercase()),
                        from_json(x),
                    );
                }
            }
            _ if k == root => {
                return Err(format!("input `{k}` must be an object of fields"));
            }
            _ => {
                out.insert(k, from_json(v));
            }
        }
    }
    Ok(out)
}

/// `ents`: `{"targetname=door": [ {...}, ... ]}` (one object is a list of one).
fn ents(e: &J) -> Result<std::collections::BTreeMap<String, Vec<Value>>, String> {
    let err = |k: &str| {
        format!(
            "`ents` key `{k}` must be \"<key>=<value>\" (e.g. \"targetname=door\") or \"*\", \
             mapped to an object or a list of objects"
        )
    };
    let J::Object(m) = e else {
        return Err(err("?"));
    };
    let mut out = std::collections::BTreeMap::new();
    for (k, v) in m {
        let k = k.trim();
        let (field, value) = match k.split_once('=') {
            Some((f, v)) if !f.trim().is_empty() => (f.trim().to_ascii_lowercase(), v.trim()),
            _ if k == "*" => (String::new(), ""),
            _ => return Err(err(k)),
        };
        let key = if field.is_empty() {
            "*".to_owned()
        } else {
            format!("{field}={value}")
        };
        let items: Vec<&J> = match v {
            J::Array(a) => a.iter().collect(),
            J::Object(_) => vec![v],
            _ => return Err(err(k)),
        };
        let mut list = Vec::new();
        for (i, x) in items.into_iter().enumerate() {
            let J::Object(o) = x else {
                return Err(err(k));
            };
            let kind = kind_of(o).unwrap_or_else(|| EntityKind::Other("entity".into()));
            let ent = open_object(o, &format!("ents[{key}][{i}]"), Some(kind));
            if !field.is_empty() {
                if let Some(f) = ent.fields() {
                    let mut f = f.borrow_mut();
                    if !f.map.contains_key(field.as_str()) {
                        f.set(field.as_str().into(), Value::str(value));
                    }
                }
            }
            list.push(ent);
        }
        out.insert(key, list);
    }
    Ok(out)
}

/// `self`: an object (open; an entity when it has a `classname`), or `"players[N]"` (that
/// player, the same object `getplayers()` returns).
fn self_obj(s: &J, inputs: &mut Inputs) -> Result<Value, String> {
    match s {
        J::Object(o) => Ok(open_object(o, "self", kind_of(o))),
        J::String(t) => {
            let t = t.trim().to_ascii_lowercase();
            let i: usize = t
                .strip_prefix("players[")
                .and_then(|r| r.strip_suffix(']'))
                .and_then(|n| n.parse().ok())
                .ok_or("`self` must be an object of fields or \"players[N]\"")?;
            let list = match inputs.players.take() {
                Some(p) => players_from_inputs(&p),
                None => return Err("`self`: \"players[N]\" needs `players`".to_owned()),
            };
            let pick = list.get(i).cloned();
            inputs.players = Some(Players::List(list));
            pick.ok_or_else(|| format!("`self`: there is no players[{i}]"))
        }
        _ => Err("`self` must be an object of fields or \"players[N]\"".to_owned()),
    }
}

/// `assume`: `{"path/file.gsc:12": true, "12": false}` (a bare line is in the entry's file).
fn assume(a: &J, entry_rel: &str) -> Result<std::collections::BTreeMap<String, bool>, String> {
    let J::Object(m) = a else {
        return Err("`assume` must be an object {\"file:line\": true|false}".to_owned());
    };
    let mut out = std::collections::BTreeMap::new();
    for (k, v) in m {
        let b = match v {
            J::Bool(b) => *b,
            J::Number(n) if n.as_i64() == Some(0) || n.as_i64() == Some(1) => n.as_i64() == Some(1),
            _ => return Err(format!("`assume` value of `{k}` must be true or false")),
        };
        let k = k.trim();
        let (file, line) = match k.rsplit_once(':') {
            Some((f, l)) => (f.trim().replace('\\', "/"), l.trim()),
            None => (entry_rel.to_owned(), k.trim_start_matches("line").trim()),
        };
        let line: u32 =
            line.parse().ok().filter(|&l| l > 0).ok_or_else(|| {
                format!("`assume` key `{k}` must be \"file:line\" or a line number")
            })?;
        let file = if file.is_empty() {
            entry_rel.to_owned()
        } else {
            file
        };
        out.insert(format!("{file}:{line}"), b);
    }
    Ok(out)
}

fn notify_at(n: &J) -> Result<Vec<ScheduledNotify>, String> {
    let err = || {
        "`notify_at` must be a list of {\"at\": seconds, \"target\": \"level\", \"event\": \
         \"name\", \"args\": [...]}"
            .to_owned()
    };
    let J::Array(a) = n else {
        return Err(err());
    };
    a.iter()
        .map(|x| {
            let J::Object(o) = x else {
                return Err(err());
            };
            if let Some(k) = o
                .keys()
                .find(|k| !["at", "at_s", "target", "event", "args"].contains(&k.as_str()))
            {
                return Err(format!("`notify_at`: unknown key `{k}`"));
            }
            let at_s = o
                .get("at")
                .or_else(|| o.get("at_s"))
                .and_then(J::as_f64)
                .filter(|t| *t >= 0.0 && t.is_finite())
                .ok_or_else(err)?;
            let event = o
                .get("event")
                .and_then(J::as_str)
                .filter(|e| !e.trim().is_empty())
                .ok_or_else(err)?;
            let target = o.get("target").and_then(J::as_str).unwrap_or("level");
            let args = match o.get("args") {
                None => Vec::new(),
                Some(J::Array(a)) => a.iter().map(from_json).collect(),
                Some(_) => return Err(err()),
            };
            Ok(ScheduledNotify {
                at_s,
                target: target.trim().to_ascii_lowercase(),
                event: event.to_owned(),
                args,
            })
        })
        .collect()
}
