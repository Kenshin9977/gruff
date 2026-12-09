//! VM tests on hand-built IR (lowering is task B): the functions are registered in the linker
//! under the definitions of a small hand-written fixture.

use super::*;
use crate::api::{Players, ScheduledNotify};
use crate::ir::Function;
use crate::ir::Instr::{
    Call, Const, Endon, Jump, JumpIfDefined, JumpIfFalse, LoadField, LoadGlobal, LoadIndex,
    LoadLocal, Notify, Pop, Return, ReturnValue, Size, StoreField, StoreLocal, Wait, WaitFrame,
    Waittill, WaittillFrameEnd,
};
use gsc_sema::{Profile, Root};
use gsc_syntax::Dialect;

const SRC: &str = "function main() {}\nfunction a() {}\nfunction b() {}\nfunction c() {}\n";
const REL: &str = "scripts/vm.gsc";

fn ws() -> Workspace {
    let mut ws = Workspace::new(Profile::new(Dialect::superset(), None, None)).with_jobs(1);
    let root = ws.add_root(Root::new("fixture"));
    ws.add_file(root, "fixture/scripts/vm.gsc".into(), REL, SRC);
    ws
}

fn def(ws: &Workspace, name: &str) -> DefId {
    ws.callables_named(name)[0]
}

/// A code builder: instructions get the current line.
#[derive(Default)]
struct C {
    code: Vec<Instr>,
    lines: Vec<u32>,
    line: u32,
}

impl C {
    fn at(mut self, line: u32) -> C {
        self.line = line;
        self
    }
    fn op(mut self, i: Instr) -> C {
        self.code.push(i);
        self.lines.push(self.line);
        self
    }
    fn ops(self, is: impl IntoIterator<Item = Instr>) -> C {
        is.into_iter().fold(self, C::op)
    }
    fn pc(&self) -> u32 {
        self.code.len() as u32
    }
    /// `level.<field> = <v>`
    fn set_level(self, field: &str, v: Instr) -> C {
        self.ops([LoadGlobal(Global::Level), v, StoreField(field.into())])
    }
    fn wait(self, s: f64) -> C {
        self.ops([Const(Value::Float(s)), Wait])
    }
    /// `[thread] f(args)` through a function pointer.
    fn call(self, f: (DefId, &str), args: Vec<Instr>, mode: CallMode) -> C {
        let argc = args.len() as u8;
        self.op(fptr(f)).ops(args).op(Call {
            target: Callee::Pointer,
            argc,
            mode,
            has_self: false,
        })
    }
    fn thread(self, f: (DefId, &str)) -> C {
        self.call(f, Vec::new(), CallMode::Thread).op(Pop)
    }
    /// `level notify(ev, args)`
    fn notify_level(self, ev: &str, args: Vec<Instr>) -> C {
        let n = args.len() as u8 + 1;
        self.ops([LoadGlobal(Global::Level), s(ev)])
            .ops(args)
            .op(Notify(n))
    }
}

fn s(x: &str) -> Instr {
    Const(Value::str(x))
}

fn int(i: i64) -> Instr {
    Const(Value::Int(i))
}

fn fptr((def, name): (DefId, &str)) -> Instr {
    Const(Value::Func(FuncRef::Script {
        def,
        name: name.into(),
    }))
}

fn func(ws: &Workspace, name: &str, params: &[&str], locals: &[&str], c: C) -> Function {
    let d = def(ws, name);
    Function {
        def: d,
        file: d.file,
        name: name.into(),
        ns: "".into(),
        params: params
            .iter()
            .map(|p| ir::Param {
                name: (*p).into(),
                by_ref: false,
                has_default: false,
            })
            .collect(),
        vararg: false,
        locals: params.iter().chain(locals).map(|l| (*l).into()).collect(),
        code: c.code,
        lines: c.lines,
        line: 1,
    }
}

fn run(ws: &Workspace, funcs: Vec<Function>, req: &SimRequest) -> SimReport {
    let mut vm = Vm::new(ws);
    for f in funcs {
        vm.linker.insert(f);
    }
    vm.simulate(req)
}

fn req(ws: &Workspace) -> SimRequest {
    SimRequest::new(def(ws, "main"))
}

/// `(target, value)` of the trace, strings unquoted.
fn trace(rep: &SimReport) -> Vec<(String, String)> {
    rep.trace
        .iter()
        .map(|t| (t.target.clone(), plain(&t.value)))
        .collect()
}

fn plain(v: &Value) -> String {
    match v {
        Value::Str(s) => s.to_string(),
        v => value::display(v),
    }
}

fn local<'a>(rep: &'a SimReport, name: &str) -> &'a Value {
    &rep.final_locals
        .iter()
        .find(|(n, _)| &**n == name)
        .unwrap_or_else(|| panic!("no local {name}"))
        .1
}

#[test]
fn wait_rounds_up_to_frames_and_accumulates() {
    let ws = ws();
    let main = |_: ()| {
        C::default()
            .at(10)
            .wait(0.01)
            .wait(0.07)
            .ops([int(2), WaitFrame, WaittillFrameEnd])
            .wait(0.05)
            .op(Return)
    };
    let rep = run(&ws, vec![func(&ws, "main", &[], &[], main(()))], &req(&ws));
    assert!(matches!(rep.outcome, Outcome::Returned(Value::Undefined)));
    assert_eq!(rep.time_s, 0.3);
    let mut r = req(&ws);
    r.frame_s = 0.1;
    let rep = run(&ws, vec![func(&ws, "main", &[], &[], main(()))], &r);
    assert_eq!(rep.time_s, 0.5);
}

#[test]
fn thread_runs_until_its_first_suspension_then_the_caller_continues() {
    let ws = ws();
    let a = C::default()
        .at(20)
        .set_level("x", s("a1"))
        .wait(0.05)
        .at(22)
        .set_level("x", s("a2"));
    let main = C::default()
        .at(10)
        .thread((def(&ws, "a"), "a"))
        .at(11)
        .set_level("x", s("m1"))
        .wait(0.05)
        .at(13)
        .set_level("x", s("m2"))
        .op(Return);
    let fs = vec![
        func(&ws, "main", &[], &[], main),
        func(&ws, "a", &[], &[], a),
    ];
    let rep = run(&ws, fs, &req(&ws));
    let vals: Vec<String> = trace(&rep).into_iter().map(|(_, v)| v).collect();
    assert_eq!(vals, ["a1", "m1", "a2", "m2"]);
    let threads: Vec<u32> = rep.trace.iter().map(|t| t.thread).collect();
    assert_eq!(threads, [1, 0, 1, 0]);
    assert_eq!(rep.time_s, 0.05);
    assert_eq!(rep.writes_to_level.len(), 1);
}

#[test]
fn notify_wakes_waiters_in_order_with_args() {
    let ws = ws();
    let waiter = |field: &str| {
        C::default()
            .at(20)
            .ops([LoadGlobal(Global::Level), s("go")])
            .op(Waittill {
                events: 1,
                binds: 2,
            })
            .ops([StoreLocal(1), StoreLocal(0), Pop])
            .set_level(field, LoadLocal(0))
            .set_level(&format!("{field}2"), LoadLocal(1))
            .op(Return)
    };
    let main = C::default()
        .at(10)
        .thread((def(&ws, "a"), "a"))
        .thread((def(&ws, "b"), "b"))
        .set_level("x", s("before"))
        .notify_level("go", vec![int(42), s("z")])
        .set_level("x", s("after"))
        .op(Return);
    let fs = vec![
        func(&ws, "main", &[], &[], main),
        func(&ws, "a", &[], &["p", "q"], waiter("wa")),
        func(&ws, "b", &[], &["p", "q"], waiter("wb")),
    ];
    let rep = run(&ws, fs, &req(&ws));
    let t = trace(&rep);
    let expect = [
        ("level.x", "before"),
        ("level.wa", "42"),
        ("level.wa2", "z"),
        ("level.wb", "42"),
        ("level.wb2", "z"),
        ("level.x", "after"),
    ];
    let got: Vec<(&str, &str)> = t.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    assert_eq!(got, expect);
    assert!(matches!(rep.outcome, Outcome::Returned(_)));
}

#[test]
fn endon_kills_the_thread() {
    let ws = ws();
    let a = {
        let c = C::default()
            .at(20)
            .ops([LoadGlobal(Global::Level), s("stop"), Endon(1)]);
        let top = c.pc();
        c.at(21).wait(0.05).op(Jump(top))
    };
    let main = C::default()
        .at(10)
        .thread((def(&ws, "a"), "a"))
        .wait(0.2)
        .notify_level("stop", vec![])
        .ops([int(1), ReturnValue]);
    let fs = vec![
        func(&ws, "main", &[], &[], main),
        func(&ws, "a", &[], &[], a),
    ];
    let rep = run(&ws, fs, &req(&ws));
    assert!(matches!(rep.outcome, Outcome::Returned(Value::Int(1))));
    assert_eq!(rep.time_s, 0.2);
    assert!(
        rep.notes.iter().all(|n| !n.contains("still alive")),
        "{:?}",
        rep.notes
    );
}

#[test]
fn deleting_an_entity_kills_its_endon_death_threads() {
    let ws = ws();
    let ent = || [LoadGlobal(Global::Level), LoadField("ent".into())];
    let a = {
        let c = C::default()
            .at(20)
            .ops([LoadGlobal(Global::SelfObj), s("death"), Endon(1)]);
        let top = c.pc();
        c.wait(0.05).op(Jump(top))
    };
    let main = C::default()
        .at(10)
        .ops(ent())
        .op(fptr((def(&ws, "a"), "a")))
        .op(Call {
            target: Callee::Pointer,
            argc: 0,
            mode: CallMode::Thread,
            has_self: true,
        })
        .op(Pop)
        .wait(1.0)
        .ops(ent())
        .op(Call {
            target: Callee::Named {
                ns: None,
                name: "delete".into(),
            },
            argc: 0,
            mode: CallMode::Normal,
            has_self: true,
        })
        .ops([Pop, Return]);
    let mut r = req(&ws);
    r.inputs
        .paths
        .insert("level.ent".into(), Value::new_struct("ent"));
    let fs = vec![
        func(&ws, "main", &[], &[], main),
        func(&ws, "a", &[], &[], a),
    ];
    let rep = run(&ws, fs, &r);
    assert!(matches!(rep.outcome, Outcome::Returned(_)));
    assert!(rep.notes.iter().all(|n| !n.contains("still alive")));
    assert_eq!(rep.time_s, 1.0);
}

#[test]
fn waittill_forever_ends_waiting() {
    let ws = ws();
    let main = C::default()
        .at(10)
        .ops([LoadGlobal(Global::Level), s("never")])
        .op(Waittill {
            events: 1,
            binds: 0,
        })
        .ops([Pop, Return]);
    let rep = run(&ws, vec![func(&ws, "main", &[], &[], main)], &req(&ws));
    let Outcome::Waiting { threads } = &rep.outcome else {
        panic!("{:?}", rep.outcome);
    };
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].line, 10);
    assert_eq!(threads[0].on, "waittill level \"never\"");
}

#[test]
fn notify_at_fires_scheduled_events() {
    let ws = ws();
    let main = C::default()
        .at(10)
        .ops([LoadGlobal(Global::Level), s("go")])
        .op(Waittill {
            events: 1,
            binds: 1,
        })
        .ops([StoreLocal(0), Pop, LoadLocal(0), ReturnValue]);
    let mut r = req(&ws);
    r.notify_at.push(ScheduledNotify {
        at_s: 1.5,
        target: "level".into(),
        event: "go".into(),
        args: vec![Value::Int(7)],
    });
    let rep = run(&ws, vec![func(&ws, "main", &[], &["x"], main)], &r);
    assert!(matches!(rep.outcome, Outcome::Returned(Value::Int(7))));
    assert_eq!(rep.time_s, 1.5);
}

#[test]
fn waittillframeend_runs_after_the_frame() {
    let ws = ws();
    let a = C::default()
        .at(20)
        .op(WaittillFrameEnd)
        .set_level("x", s("a"));
    let main = C::default()
        .at(10)
        .thread((def(&ws, "a"), "a"))
        .set_level("x", s("m"))
        .op(Return);
    let fs = vec![
        func(&ws, "main", &[], &[], main),
        func(&ws, "a", &[], &[], a),
    ];
    let rep = run(&ws, fs, &req(&ws));
    let vals: Vec<String> = trace(&rep).into_iter().map(|(_, v)| v).collect();
    assert_eq!(vals, ["m", "a"]);
    assert_eq!(rep.time_s, 0.0);
}

#[test]
fn childthread_dies_with_its_parent() {
    let ws = ws();
    let a = {
        let c = C::default().at(20);
        let top = c.pc();
        c.wait(0.05).op(Jump(top))
    };
    let b = C::default()
        .at(30)
        .call((def(&ws, "a"), "a"), vec![], CallMode::ChildThread)
        .op(Pop)
        .wait(0.1)
        .op(Return);
    let main = C::default()
        .at(10)
        .thread((def(&ws, "b"), "b"))
        .wait(1.0)
        .op(Return);
    let fs = vec![
        func(&ws, "main", &[], &[], main),
        func(&ws, "a", &[], &[], a),
        func(&ws, "b", &[], &[], b),
    ];
    let rep = run(&ws, fs, &req(&ws));
    assert!(matches!(rep.outcome, Outcome::Returned(_)));
    assert!(rep.notes.iter().all(|n| !n.contains("still alive")));
}

#[test]
fn fuel_limits() {
    let ws = ws();
    let main = |c: C| func(&ws, "main", &[], &[], c);

    let mut r = req(&ws);
    r.max_steps = 1000;
    let rep = run(&ws, vec![main(C::default().at(10).op(Jump(0)))], &r);
    assert!(matches!(
        rep.outcome,
        Outcome::Limit {
            which: Limit::Steps
        }
    ));
    assert_eq!(rep.steps, 1001);

    let mut r = req(&ws);
    r.max_time_s = 10.0;
    let rep = run(
        &ws,
        vec![main(C::default().at(10).wait(1.0).op(Jump(0)))],
        &r,
    );
    assert!(matches!(rep.outcome, Outcome::Limit { which: Limit::Time }));
    assert_eq!(rep.time_s, 10.0);

    let mut r = req(&ws);
    r.max_threads = 8;
    let forever = C::default()
        .at(20)
        .ops([LoadGlobal(Global::Level), s("x")])
        .op(Waittill {
            events: 1,
            binds: 0,
        });
    let spawner = C::default().at(10).thread((def(&ws, "a"), "a")).op(Jump(0));
    let fs = vec![main(spawner), func(&ws, "a", &[], &[], forever)];
    let rep = run(&ws, fs, &r);
    assert!(matches!(
        rep.outcome,
        Outcome::Limit {
            which: Limit::Threads
        }
    ));

    let recurse = C::default()
        .at(20)
        .call((def(&ws, "a"), "a"), vec![], CallMode::Normal)
        .op(Return);
    let caller = C::default()
        .at(10)
        .call((def(&ws, "a"), "a"), vec![], CallMode::Normal)
        .op(Return);
    let fs = vec![main(caller), func(&ws, "a", &[], &[], recurse)];
    let rep = run(&ws, fs, &req(&ws));
    assert!(matches!(
        rep.outcome,
        Outcome::Limit {
            which: Limit::Depth
        }
    ));
}

#[test]
fn unknown_branch_stops_unless_assumed() {
    let ws = ws();
    let main = || {
        let c = C::default()
            .at(10)
            .ops([LoadGlobal(Global::Level), LoadField("foo".into())]);
        let jump_at = c.pc();
        let c = c
            .op(JumpIfFalse(0))
            .at(11)
            .set_level("x", int(1))
            .at(12)
            .op(Return);
        let end = c.pc() - 1;
        let mut c = c;
        c.code[jump_at as usize] = JumpIfFalse(end);
        c
    };
    let rep = run(&ws, vec![func(&ws, "main", &[], &[], main())], &req(&ws));
    let Outcome::Stopped { reason, file, line } = &rep.outcome else {
        panic!("{:?}", rep.outcome);
    };
    assert_eq!((file.as_str(), *line), (REL, 10));
    assert!(
        reason.starts_with("condition unknown because level.foo not set"),
        "{reason}"
    );
    assert!(rep.unknowns.iter().any(|u| u.contains("level.foo")));

    let mut r = req(&ws);
    r.assume.insert(format!("{REL}:10"), true);
    let rep = run(&ws, vec![func(&ws, "main", &[], &[], main())], &r);
    assert!(matches!(rep.outcome, Outcome::Returned(_)));
    assert_eq!(rep.writes_to_level.len(), 1);
    r.assume.insert(format!("{REL}:10"), false);
    let rep = run(&ws, vec![func(&ws, "main", &[], &[], main())], &r);
    assert!(rep.writes_to_level.is_empty());
    assert!(rep.notes.iter().any(|n| n.contains("assumed false")));
}

#[test]
fn inputs_fill_open_globals_and_players() {
    let ws = ws();
    let main = C::default()
        .at(10)
        .ops([
            LoadGlobal(Global::Level),
            LoadField("a".into()),
            LoadField("b".into()),
            StoreLocal(0),
        ])
        .at(11)
        .ops([
            LoadGlobal(Global::Level),
            LoadField("players".into()),
            Size,
            StoreLocal(1),
        ])
        .at(12)
        .ops([
            LoadGlobal(Global::Level),
            LoadField("zzz".into()),
            StoreLocal(2),
        ])
        .ops([
            LoadGlobal(Global::Level),
            LoadField("players".into()),
            int(1),
            LoadIndex,
            StoreLocal(3),
            Return,
        ]);
    let mut r = req(&ws);
    r.inputs.paths.insert("level.a.b".into(), Value::Int(5));
    r.inputs.players = Some(Players::Count(3));
    let rep = run(
        &ws,
        vec![func(&ws, "main", &[], &["x", "n", "z", "p"], main)],
        &r,
    );
    assert!(matches!(local(&rep, "x"), Value::Int(5)));
    assert!(matches!(local(&rep, "n"), Value::Int(3)));
    assert!(local(&rep, "z").is_unknown());
    assert!(matches!(
        local(&rep, "p"),
        Value::Entity(_, EntityKind::Player)
    ));
    assert!(rep
        .unknowns
        .iter()
        .any(|u| u.starts_with("level.zzz not set")));
}

#[test]
fn argument_count_mismatch() {
    let ws = ws();
    let a = C::default().at(20).ops([LoadLocal(1), ReturnValue]);
    let main = C::default()
        .at(10)
        .call((def(&ws, "a"), "a"), vec![int(1)], CallMode::Normal)
        .op(StoreLocal(0))
        .call(
            (def(&ws, "a"), "a"),
            vec![int(1), int(2), int(3)],
            CallMode::Normal,
        )
        .op(StoreLocal(1))
        .op(Return);
    let fs = vec![
        func(&ws, "main", &[], &["x", "y"], main),
        func(&ws, "a", &["p", "q"], &[], a),
    ];
    let rep = run(&ws, fs, &req(&ws));
    assert!(matches!(local(&rep, "x"), Value::Undefined));
    assert!(matches!(local(&rep, "y"), Value::Int(2)));
}

#[test]
fn unresolved_call_gives_unknown() {
    let ws = ws();
    let main = C::default()
        .at(10)
        .op(Call {
            target: Callee::Named {
                ns: None,
                name: "NoSuch".into(),
            },
            argc: 0,
            mode: CallMode::Normal,
            has_self: false,
        })
        .ops([StoreLocal(0), Return]);
    let rep = run(&ws, vec![func(&ws, "main", &[], &["x"], main)], &req(&ws));
    assert_eq!(local(&rep, "x").why(), Some("unresolved call NoSuch"));
    assert_eq!(rep.unknowns, ["unresolved call NoSuch"]);
}

#[test]
fn trace_folds_repeated_writes() {
    let ws = ws();
    // node = level.n; while (isdefined(node)) { level.v = node.val; node = node.next; }
    let c = C::default()
        .at(10)
        .ops([
            LoadGlobal(Global::Level),
            LoadField("n".into()),
            StoreLocal(0),
        ])
        .at(11)
        .ops([LoadLocal(0), JumpIfDefined(6), Jump(14)])
        .at(12)
        .ops([
            LoadGlobal(Global::Level),
            LoadLocal(0),
            LoadField("val".into()),
        ])
        .op(StoreField("v".into()))
        .at(13)
        .ops([
            LoadLocal(0),
            LoadField("next".into()),
            StoreLocal(0),
            Jump(3),
        ])
        .at(14)
        .op(Return);
    assert_eq!(c.pc(), 15);

    let mut head = Value::Undefined;
    for i in (0..10).rev() {
        let n = Value::new_struct("node");
        let f = n.fields().unwrap();
        f.borrow_mut().set("val".into(), Value::Int(i));
        f.borrow_mut().set("next".into(), head);
        head = n;
    }
    let mut r = req(&ws);
    r.inputs.paths.insert("level.n".into(), head);
    let rep = run(&ws, vec![func(&ws, "main", &[], &["node"], c)], &r);
    assert!(
        matches!(rep.outcome, Outcome::Returned(_)),
        "{:?}",
        rep.outcome
    );
    let v: Vec<&TraceLine> = rep.trace.iter().filter(|t| t.target == "level.v").collect();
    assert_eq!(v.len(), 1);
    assert!(matches!(v[0].value, Value::Int(0)));
    let rp = v[0].repeat.as_ref().expect("folded");
    assert_eq!(rp.count, 10);
    assert!(matches!(rp.last, Value::Int(9)));
    // node: the first write (line 10) and the folded loop writes (line 13).
    let node: Vec<&TraceLine> = rep.trace.iter().filter(|t| t.target == "node").collect();
    assert_eq!(node.len(), 2);
    assert_eq!(node[1].repeat.as_ref().map(|r| r.count), Some(10));
    assert!(matches!(rep.writes_to_level[..], [(ref p, Value::Int(9))] if p == "level.v"));
}

#[test]
fn monte_carlo_gives_a_distribution() {
    let ws = ws();
    let main = C::default()
        .at(10)
        .ops([
            int(100),
            Call {
                target: Callee::Named {
                    ns: None,
                    name: "randomint".into(),
                },
                argc: 1,
                mode: CallMode::Normal,
                has_self: false,
            },
            StoreLocal(0),
        ])
        .at(11)
        .ops([LoadLocal(0), Wait, LoadLocal(0), ReturnValue]);
    let mut vm = Vm::new(&ws);
    vm.linker.insert(func(&ws, "main", &[], &["x"], main));
    vm.host = Some(Box::new(|name, _, args, ctx| match (name, &ctx.rng) {
        ("randomint", Some(_)) => {
            let n = args[0].as_f64().unwrap() as i64;
            BuiltinResult::Value(Value::Int(ctx.rng.as_mut().unwrap().below(n)))
        }
        _ => BuiltinResult::NotABuiltin,
    }));
    let mut r = req(&ws);
    r.runs = 40;
    r.seed = Some(7);
    let rep = vm.simulate(&r);
    let mc = rep.monte_carlo.as_ref().expect("monte carlo");
    assert_eq!(mc.runs, 40);
    assert_eq!(mc.outcomes, [("returned".to_owned(), 40)]);
    assert!(mc.time_s.min < mc.time_s.max);
    let (_, x) = mc.watched.iter().find(|(n, _)| n == "x").expect("x");
    assert!(x.min <= x.median && x.median <= x.max && x.max < 100.0 && x.min < x.max);
    let again = vm.simulate(&r);
    assert_eq!(again.monte_carlo.unwrap().time_s, mc.time_s);
}
