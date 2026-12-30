//! Resolve forward edges in a numeric loop before running it. Each join
//! gets private slots for the definitions that differ between predecessors.
//! Copies can run before a conditional jump even on the other path: the
//! destination is fresh and can only be read after this join.
use super::{Input, Op, Opcode, Plan, BOOLEAN, NUMBER, SLOTS, TEMPS};

type Locals = [u8; SLOTS];
type Regs = [Input; TEMPS];

struct Edge {
    pc: usize,
    locals: Locals,
    regs: Regs,
}

#[derive(Default)]
struct Step {
    incoming: Vec<Edge>,
    copies: Vec<Op>,
    start: usize,
}

// A dead temporary may have different types on different arms. It must
// be overwritten before use or before materializing the final frame.
const CONFLICT: u32 = u32::MAX;

pub(super) struct Flow {
    steps: Vec<Step>,
    next_slot: usize,
    fallthrough: bool,
}

impl Flow {
    pub fn new(plan: &Plan) -> Option<Self> {
        let body = &plan.code[plan.test + 1..plan.code.len() - 1];
        body.iter().any(|step| branch(step.ins.op)).then(|| Self {
            steps: (0..plan.code.len()).map(|_| Step::default()).collect(),
            next_slot: SLOTS + plan.code.len(),
            fallthrough: true,
        })
    }

    pub fn edge(
        &mut self,
        pc: usize,
        op: Opcode,
        target: usize,
        condition: Input,
        locals: Locals,
        regs: &Regs,
    ) -> Option<Op> {
        if target <= pc {
            return None;
        }
        let b = match op {
            Opcode::Jump => 0,
            _ if matches!(condition.kind, BOOLEAN | NUMBER) => condition.slot,
            _ => return None,
        };
        self.steps.get_mut(target)?.incoming.push(Edge {
            pc,
            locals,
            regs: *regs,
        });
        self.fallthrough = op != Opcode::Jump;
        Some(Op {
            op,
            a: u8::try_from(target).ok()?,
            b,
            c: u8::try_from(target - pc - 1).ok()?,
        })
    }

    pub fn enter(
        &mut self,
        pc: usize,
        start: usize,
        locals: &mut Locals,
        regs: &mut Regs,
    ) -> Option<bool> {
        self.steps[pc].start = start;
        let mut edges = std::mem::take(&mut self.steps[pc].incoming);
        if edges.is_empty() {
            return Some(self.fallthrough);
        }
        if self.fallthrough {
            edges.push(Edge {
                pc: pc - 1,
                locals: *locals,
                regs: *regs,
            });
        }
        self.fallthrough = true;
        for (i, local) in locals.iter_mut().enumerate() {
            *local = self.merge(&edges, |edge| edge.locals[i])?;
        }
        for (i, reg) in regs.iter_mut().enumerate() {
            let kind = edges[0].regs[i].kind;
            *reg = if edges.iter().all(|e| e.regs[i].kind == kind) {
                Input {
                    kind,
                    slot: self.merge(&edges, |edge| edge.regs[i].slot)?,
                }
            } else {
                Input {
                    kind: CONFLICT,
                    slot: 0,
                }
            };
        }
        Some(true)
    }

    fn merge(&mut self, edges: &[Edge], slot: impl Fn(&Edge) -> u8) -> Option<u8> {
        let first = slot(&edges[0]);
        if edges.iter().all(|edge| slot(edge) == first) {
            return Some(first);
        }
        let dest = u8::try_from(self.next_slot).ok()?;
        self.next_slot += 1;
        for edge in edges {
            self.steps[edge.pc].copies.push(Op {
                op: Opcode::Mov,
                a: dest,
                b: slot(edge),
                c: 0,
            });
        }
        Some(dest)
    }

    pub fn finish(mut self, regs: &Regs, ops: &mut Vec<Op>) -> Option<()> {
        if regs.iter().any(|input| input.kind == CONFLICT) {
            return None;
        }
        let mut code = Vec::with_capacity(ops.len());
        for i in 0..self.steps.len() {
            let end = self.steps.get(i + 1).map_or(ops.len(), |s| s.start);
            let step = &mut self.steps[i];
            let start = std::mem::replace(&mut step.start, code.len());
            if start < end && branch(ops[start].op) {
                code.append(&mut step.copies);
                code.push(ops[start]);
            } else {
                code.extend_from_slice(&ops[start..end]);
                code.append(&mut step.copies);
            }
        }
        for op in &mut code {
            if branch(op.op) {
                op.a = u8::try_from(self.steps[op.a as usize].start).ok()?;
            }
        }
        *ops = code;
        Some(())
    }
}

fn branch(op: Opcode) -> bool {
    matches!(op, Opcode::Jump | Opcode::JumpIfTrue | Opcode::JumpIfFalse)
}
