//! `SimReport::to_text`: a compact, line-numbered summary for an LLM, under [`TEXT_BUDGET`].

use std::fmt::Write as _;

use gsc_sema::Workspace;

use super::{Outcome, SimReport, Stats, TraceLine};
use crate::value::{display, Value};

/// The size the rendering aims under, in bytes: the trace is cut (head and tail kept) to fit.
pub const TEXT_BUDGET: usize = 4000;
/// Longest rendering of one value.
const VALUE_CHARS: usize = 120;
/// Most lines of the lists other than the trace.
const LIST_LINES: usize = 20;
/// Most assumptions listed (defaults mode).
const ASSUMPTION_LINES: usize = 10;

/// A number without trailing zeros (`0.05`, `12`, `3.333`).
pub fn num(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return format!("{}", x as i64);
    }
    let s = format!("{x:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

/// `display(v)` cut to [`VALUE_CHARS`].
pub fn short(v: &Value) -> String {
    cut(&display(v), VALUE_CHARS)
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// The reasons an unknown value carries (one level into arrays and structs).
fn whys(v: &Value, out: &mut Vec<String>) {
    let mut add = |w: &str| {
        for part in w.split("; ") {
            let part = part.trim();
            if !part.is_empty() && !out.iter().any(|o| o == part) {
                out.push(part.to_owned());
            }
        }
    };
    match v {
        Value::Unknown(u) => add(&u.why),
        Value::Array(a) => {
            for x in a.borrow().entries.values() {
                if let Some(w) = x.why() {
                    add(w);
                }
            }
        }
        Value::Struct(f) | Value::Entity(f, _) => {
            for x in f.borrow().map.values() {
                if let Some(w) = x.why() {
                    add(w);
                }
            }
        }
        _ => {}
    }
}

/// The request key that would supply the first game value `reason` says is missing
/// (`"... X not set by the simulated code nor given as input"`): `"inputs": {"level.x": ...}`,
/// `"players": [{"x": ...}]`, `"dvars": {...}`.
fn input_hint(reason: &str) -> Option<String> {
    const MISSING: &str = " not set by the simulated code nor given as input";
    if let Some(at) = reason.find("\"): dvar not given") {
        let name = reason[..at].rsplit('"').next()?;
        return Some(format!("dvar {name} (\"dvars\": {{\"{name}\": ...}})"));
    }
    let at = reason.find(MISSING)?;
    let head = &reason[..at];
    let path = head
        .rsplit([' ', '(', ';'])
        .next()
        .filter(|p| !p.is_empty())?;
    if let Some(rest) = path.strip_prefix("players[") {
        let (i, field) = rest.split_once("].")?;
        return Some(format!(
            "players[{i}].{field} (\"players\": [{{\"{field}\": ...}}, ...], entry {i})"
        ));
    }
    let root = path.split('.').next()?;
    ["level", "self", "game", "anim", "world"]
        .contains(&root)
        .then(|| format!("{path} (\"inputs\": {{\"{path}\": ...}})"))
}

/// An unknowns entry without its count suffix (" (x12)").
fn strip_count(u: &str) -> &str {
    match u.rfind(" (x") {
        Some(i)
            if u.ends_with(')') && u[i + 3..u.len() - 1].bytes().all(|b| b.is_ascii_digit()) =>
        {
            &u[..i]
        }
        _ => u,
    }
}

fn trace_line(t: &TraceLine, files: Option<&dyn Fn(&TraceLine) -> String>, max: usize) -> String {
    let short = |v: &Value| cut(&display(v), max);
    let mut s = String::new();
    if t.thread != 0 {
        let _ = write!(s, "[thread {}] ", t.thread);
    }
    let at = match files.map(|f| f(t)).filter(|f| !f.is_empty()) {
        Some(f) => format!("{f}:{}", t.line),
        None => format!("line {}", t.line),
    };
    match &t.repeat {
        None => {
            let _ = write!(
                s,
                "t={} {at}: {} = {}",
                num(t.time_s),
                t.target,
                short(&t.value)
            );
        }
        Some(r) => {
            let _ = write!(
                s,
                "t={}..{} s {at}: {} written {} times, {} first, {} last (at t={} s)",
                num(t.time_s),
                num(r.last_time_s),
                t.target,
                r.count,
                short(&t.value),
                short(&r.last),
                num(r.last_time_s)
            );
        }
    }
    s
}

fn stats(s: &Stats, runs: u32) -> String {
    let mut t = format!(
        "min {} / median {} / max {}",
        num(s.min),
        num(s.median),
        num(s.max)
    );
    if s.n > 0 && s.n < runs {
        let _ = write!(t, " (set in {} of {runs} runs)", s.n);
    }
    t
}

/// Push up to [`LIST_LINES`] items under `title`, with the count of the rest.
fn list(out: &mut String, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(out, "{title}:");
    for i in items.iter().take(LIST_LINES) {
        let _ = writeln!(out, "  {}", cut(i, 240));
    }
    if items.len() > LIST_LINES {
        let _ = writeln!(out, "  … {} more", items.len() - LIST_LINES);
    }
}

pub fn sim_text(r: &SimReport, ws: Option<&Workspace>) -> String {
    let mut head = format!("simulate {}\n", r.entry);
    let mut influence: Vec<String> = Vec::new();
    let mut hint = None;
    match &r.outcome {
        Outcome::Returned(v) => {
            let _ = writeln!(head, "outcome: returned {}", short(v));
            whys(v, &mut influence);
        }
        Outcome::Stopped { reason, file, line } => {
            let at = match (file.is_empty(), *line) {
                (_, 0) => String::new(),
                (true, l) => format!(" at line {l}"),
                (false, l) => format!(" at {file}:{l}"),
            };
            let _ = writeln!(head, "outcome: stopped{at}: {reason}");
            if let Some((_, why)) = reason.split_once("because ") {
                influence.push(why.trim().to_owned());
            }
            if reason.contains("unknown") && *line > 0 {
                let give = input_hint(reason).unwrap_or_else(|| "the missing value".to_owned());
                hint = Some(format!(
                    "hint: give {give} as input, or continue with \"assume\": \
                     {{\"{file}:{line}\": true}} (or false)"
                ));
            }
        }
        Outcome::Limit { which } => {
            let _ = writeln!(head, "outcome: limit reached: {}", which.name());
            hint = Some(format!(
                "hint: raise {} if the run needs longer; a loop that never ends hits it too",
                which.name()
            ));
        }
        Outcome::Waiting { threads } => {
            let _ = writeln!(
                head,
                "outcome: no thread can run; {} waiting (an event nobody sends: give it with notify_at)",
                threads.len()
            );
        }
    }
    let _ = writeln!(
        head,
        "game time simulated: {} s (all t= values are seconds of game time; a count of writes is not a time), {} steps",
        num(r.time_s),
        r.steps
    );

    let mut tail = String::new();
    if let Outcome::Waiting { threads } = &r.outcome {
        let items: Vec<String> = threads
            .iter()
            .map(|t| {
                format!(
                    "thread {} in {} line {}: {}",
                    t.thread, t.function, t.line, t.on
                )
            })
            .collect();
        list(&mut tail, "waiting threads", &items);
    }
    let locals: Vec<String> = r
        .final_locals
        .iter()
        .map(|(n, v)| {
            whys(v, &mut influence);
            format!("{n} = {}", short(v))
        })
        .collect();
    list(&mut tail, "final locals", &locals);
    let level: Vec<String> = r
        .writes_to_level
        .iter()
        .map(|(n, v)| {
            whys(v, &mut influence);
            format!("{n} = {}", short(v))
        })
        .collect();
    list(&mut tail, "level writes", &level);

    // Unknowns that reach the result first, then the others met on the way.
    let mut reached: Vec<String> = Vec::new();
    let mut other: Vec<String> = Vec::new();
    for u in &r.unknowns {
        let bare = strip_count(u);
        if influence
            .iter()
            .any(|i| i.contains(bare) || bare.contains(i.as_str()))
        {
            reached.push(u.clone());
        } else {
            other.push(u.clone());
        }
    }
    for i in &influence {
        if !reached
            .iter()
            .any(|u| strip_count(u).contains(i.as_str()) || i.contains(strip_count(u)))
        {
            reached.push(i.clone());
        }
    }
    if !r.assumptions.is_empty() {
        let _ = writeln!(tail, "assumptions (change with inputs / assume / skip):");
        // The entry function's in full, then a few of the callees', shorter.
        let entry = r.assumptions.iter().filter(|a| a.in_entry).count();
        let shown = entry.max(ASSUMPTION_LINES / 2 + entry.min(ASSUMPTION_LINES / 2));
        let shown = shown.min(ASSUMPTION_LINES).min(r.assumptions.len());
        for a in &r.assumptions[..shown] {
            let uses = if a.uses > 1 {
                format!(" (x{})", a.uses)
            } else {
                String::new()
            };
            let text = cut(&a.text, if a.in_entry { 200 } else { 110 });
            let _ = writeln!(tail, "  {}: {text}{uses}", a.at);
        }
        if r.assumptions.len() > shown {
            let _ = writeln!(tail, "  … {} more", r.assumptions.len() - shown);
        }
        // The single most useful input next, unless the run stopped on something else.
        if !matches!(r.outcome, Outcome::Stopped { .. }) || hint.is_none() {
            let top = &r.assumptions[0];
            hint = Some(format!(
                "hint: most useful input to give next: {} (the first assumption, {})",
                top.fix, top.at
            ));
        }
    }
    list(&mut tail, "unknowns that influenced the result", &reached);
    list(
        &mut tail,
        "other unknowns met (did not reach the result)",
        &other,
    );

    if let Some(mc) = &r.monte_carlo {
        let _ = writeln!(tail, "monte carlo: {} runs", mc.runs);
        let _ = writeln!(tail, "  time (s): {}", stats(&mc.time_s, mc.runs));
        for (n, s) in mc.watched.iter().take(LIST_LINES) {
            let _ = writeln!(tail, "  {n}: {}", stats(s, mc.runs));
        }
        if !mc.outcomes.is_empty() {
            let o: Vec<String> = mc
                .outcomes
                .iter()
                .map(|(k, n)| format!("{k}: {n}"))
                .collect();
            let _ = writeln!(tail, "  outcomes: {}", o.join(", "));
        }
    }
    list(&mut tail, "notes", &r.notes);
    if let Some(h) = hint {
        let _ = writeln!(tail, "{h}");
    }

    // The trace takes what the budget leaves (at least a few lines).
    // Lines in the first line's file (the entry's, as a rule) say `line N`; others name theirs.
    let first = r.trace.first().map(|t| t.file);
    let name_files = ws.filter(|_| r.trace.iter().any(|t| Some(t.file) != first));
    let file_of = |t: &TraceLine| match name_files {
        Some(ws) if Some(t.file) != first => ws.file(t.file).meta.rel.clone(),
        _ => String::new(),
    };
    let files: Option<&dyn Fn(&TraceLine) -> String> = name_files.map(|_| &file_of as _);
    let budget = TEXT_BUDGET.saturating_sub(head.len() + tail.len()).max(600);
    let mut lines: Vec<String> = Vec::new();
    // Shorter values first when the trace does not fit: fewer lines are left out.
    for max in [VALUE_CHARS, 40] {
        lines = r.trace.iter().map(|t| trace_line(t, files, max)).collect();
        if lines.iter().map(|l| l.len() + 3).sum::<usize>() <= budget {
            break;
        }
    }
    let trace = fit_trace(&lines, budget);

    let mut out = head;
    if !lines.is_empty() {
        let _ = writeln!(out, "trace ({} writes to watched variables):", lines.len());
        out.push_str(&trace);
    }
    out.push_str(&tail);
    out
}

/// The trace lines within `budget` bytes: all of them, else the head (two thirds) and the
/// tail, with the count of the lines left out between.
fn fit_trace(lines: &[String], budget: usize) -> String {
    let fmt = |l: &String| format!("  {l}\n");
    let total: usize = lines.iter().map(|l| l.len() + 3).sum();
    if total <= budget {
        return lines.iter().map(fmt).collect();
    }
    let room = budget.saturating_sub(48);
    let mut head = Vec::new();
    let mut used = 0;
    for l in lines {
        if used + l.len() + 3 > room * 2 / 3 {
            break;
        }
        used += l.len() + 3;
        head.push(fmt(l));
    }
    let mut tail = Vec::new();
    for l in lines[head.len()..].iter().rev() {
        if used + l.len() + 3 > room {
            break;
        }
        used += l.len() + 3;
        tail.push(fmt(l));
    }
    tail.reverse();
    let skipped = lines.len() - head.len() - tail.len();
    let mut s: String = head.concat();
    let _ = writeln!(s, "  … {skipped} trace lines left out …");
    s.push_str(&tail.concat());
    s
}
