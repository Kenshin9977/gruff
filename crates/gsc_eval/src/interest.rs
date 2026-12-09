//! [`sim_interest`]: a cheap static score of how much a function is worth simulating, to pick
//! one among candidates before running anything.

use std::collections::BTreeMap;

use gsc_sema::{DefId, Workspace};

use crate::ir::{Callee, Instr};
use crate::lower::lower;
use crate::value::{BinOp, Value};

/// What [`sim_interest`] counted in a function.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interest {
    /// `4 * wait_loops + 3 * randoms + 2 * arith_assigns + numeric_compares`.
    pub score: u32,
    /// Loops with a wait (`wait`, `waitframe`, `waitrealtime`) in their body.
    pub wait_loops: u32,
    /// Calls whose name contains `random`.
    pub randoms: u32,
    /// Assignments of arithmetic results (`x += 0.025 * n`), increments by one excluded.
    pub arith_assigns: u32,
    /// Comparisons against a number literal (`total >= 50`).
    pub numeric_compares: u32,
}

impl Interest {
    /// One line: what was counted, or why there is nothing to simulate.
    pub fn reason(&self) -> String {
        let parts: Vec<String> = [
            (self.wait_loops, "loop with wait", "loops with wait"),
            (self.randoms, "random call", "random calls"),
            (
                self.arith_assigns,
                "arithmetic assignment",
                "arithmetic assignments",
            ),
            (
                self.numeric_compares,
                "comparison with a number",
                "comparisons with numbers",
            ),
        ]
        .iter()
        .filter(|(n, ..)| *n > 0)
        .map(|&(n, one, many)| format!("{n} {}", if n == 1 { one } else { many }))
        .collect();
        if parts.is_empty() {
            "no loop with wait, random call, arithmetic or numeric comparison".to_owned()
        } else {
            parts.join(", ")
        }
    }
}

/// Score `def` for simulation from its lowered code: loops containing a wait, random calls,
/// arithmetic assignments and comparisons against numbers. No execution; a function that
/// cannot be lowered scores 0.
pub fn sim_interest(ws: &Workspace, def: DefId) -> Interest {
    match lower(ws, def) {
        Ok(f) => interest_of(&f.code),
        Err(_) => Interest::default(),
    }
}

fn interest_of(code: &[Instr]) -> Interest {
    let mut it = Interest::default();
    // Loops: the targets of backward jumps (`continue` jumps to the same top), with the last
    // instruction jumping back to each.
    let mut loops: BTreeMap<usize, usize> = BTreeMap::new();
    for (pc, ins) in code.iter().enumerate() {
        if let Instr::Jump(t) | Instr::JumpIfTrue(t) = ins {
            let t = *t as usize;
            if t <= pc {
                let end = loops.entry(t).or_insert(pc);
                *end = (*end).max(pc);
            }
        }
    }
    let is_wait = |i: &Instr| matches!(i, Instr::Wait | Instr::WaitFrame | Instr::WaitRealTime);
    it.wait_loops = loops
        .iter()
        .filter(|(&t, &end)| code[t..=end].iter().any(is_wait))
        .count() as u32;
    for (pc, ins) in code.iter().enumerate() {
        match ins {
            Instr::Call {
                target: Callee::Named { name, .. },
                ..
            } if name.to_ascii_lowercase().contains("random") => it.randoms += 1,
            Instr::Bin(op @ (BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod)) => {
                let stored = matches!(
                    code.get(pc + 1),
                    Some(Instr::StoreLocal(_) | Instr::StoreField(_) | Instr::StoreIndex)
                );
                let by_one = matches!(op, BinOp::Add | BinOp::Sub)
                    && matches!(
                        code.get(pc.wrapping_sub(1)),
                        Some(Instr::Const(Value::Int(1)))
                    );
                if stored && !by_one {
                    it.arith_assigns += 1;
                }
            }
            Instr::Bin(BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne)
                if matches!(
                    code.get(pc.wrapping_sub(1)),
                    Some(Instr::Const(Value::Int(_) | Value::Float(_)))
                ) =>
            {
                it.numeric_compares += 1
            }
            _ => {}
        }
    }
    it.score = 4 * it.wait_loops + 3 * it.randoms + 2 * it.arith_assigns + it.numeric_compares;
    it
}
