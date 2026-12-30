//! A compact execution path for pure numeric self calls. Both arms must be
//! straight-line, all calls must still resolve to the very same function,
//! and every recursive argument must move closer to the base case.
//! Count bytecodes before doing any work. The count table holds no JS
//! results: both operands and all ordered floating point operations run.
use super::*;
use js_bytecode::fusion;

// Keep even the binary Rust recursion shallow. The JS depth limit is
// checked separately, including the frames already present on entry.
const MAX_DISTANCE: usize = 96;

#[derive(Clone, Copy)]
enum Operand {
    Parameter,
    Constant(f64),
    Child(u8),
}

#[derive(Clone, Copy)]
enum Term {
    Unknown,
    Callee,
    Value(Operand),
    Offset(i64),
    Binary(Opcode, Operand, Operand),
}

#[derive(Default, Clone, Copy)]
struct Cost {
    calls: u64,
    steps: u64,
}

struct Arm {
    result: Term,
    steps: u64,
    shifts: [i64; 2],
    calls: usize,
}

impl Arm {
    fn read(
        vm: &Interpreter,
        module: &BytecodeModule,
        body: &BytecodeFunction,
        callee: &Value,
        mut pc: usize,
    ) -> Option<Self> {
        use Opcode::*;
        use Operand::*;
        let mut arm = Arm {
            result: Term::Unknown,
            steps: 4, // the parameter/constant comparison and branch
            shifts: [0; 2],
            calls: 0,
        };
        let mut regs = [Term::Unknown; 12];
        loop {
            let ins = body.code.get(pc)?;
            pc += 1;
            arm.steps += 1;
            let (a, b, c) = (ins.a as usize, ins.b as usize, ins.c as usize);
            regs[a] = match ins.op {
                LdaLocal if b == 0 => Term::Value(Parameter),
                LdaConst => {
                    let value = module.constants.get(ins.b);
                    if !fusion::is_number(value) {
                        return None;
                    }
                    Term::Value(Constant(num_f64(value)))
                }
                GetGlobal => {
                    let ValueData::String(name) = module.constants.get(ins.b).data() else {
                        return None;
                    };
                    if !eq_strict(vm.global_data(name.as_str())?, callee.clone()) {
                        return None;
                    }
                    Term::Callee
                }
                Mov => regs[b],
                Add | Sub | Mul | Div => {
                    let (Term::Value(left), Term::Value(right)) = (regs[b], regs[c]) else {
                        return None;
                    };
                    match (ins.op, left, right) {
                        (Add | Sub, Parameter, Constant(n)) if n == f64::from(n as i32) => {
                            Term::Offset(if ins.op == Add { n as i64 } else { -(n as i64) })
                        }
                        _ => Term::Binary(ins.op, left, right),
                    }
                }
                Call if c == 1 && arm.calls < 2 && matches!(regs[b], Term::Callee) => {
                    let Term::Offset(shift) = regs[b + 1] else {
                        return None;
                    };
                    arm.shifts[arm.calls] = shift;
                    arm.calls += 1;
                    Term::Value(Child(arm.calls as u8 - 1))
                }
                Jump if a >= pc => {
                    pc = a;
                    continue;
                }
                Return => {
                    arm.result = regs[a];
                    return Some(arm);
                }
                _ => return None,
            };
        }
    }
}

struct Recurrence {
    // Distance zero is the nearest integer satisfying the base predicate.
    origin: i64,
    direction: i64,
    constant: Option<f64>,
    steps: [u64; 2],
    strides: [usize; 2],
    calls: usize,
    result: Term,
}

impl Recurrence {
    fn analyze(
        vm: &Interpreter,
        module: &BytecodeModule,
        body: &BytecodeFunction,
        callee: &Value,
    ) -> Option<Self> {
        use Opcode::*;
        let code = &body.code;
        if body.param_count != 1
            || !body.is_simple_params
            || body.is_async
            || body.is_generator
            || body.is_class_constructor
            || body.is_arrow
            || body.arguments_object_slot.is_some()
            || !body.eval_environments.is_empty()
            || !body.handlers.is_empty()
            || body.register_count > 12
            || !(10..=48).contains(&code.len())
            || !js_bytecode::fusion::local_branch(code)
            || code[0].b != 0
            || code[1].op != LdaConst
            || body.locals.kinds().first() != Some(&BindingKind::Parameter)
        {
            return None;
        }
        let ValueData::Integer(k) = module.constants.get(code[1].b).data() else {
            return None;
        };
        let k = i64::from(*k);
        let jump = code[3].a as usize;
        if jump <= 4 {
            return None;
        }
        let (yes, no) = if code[3].op == JumpIfTrue {
            (jump, 4)
        } else {
            (4, jump)
        };
        let a = Arm::read(vm, module, body, callee, yes)?;
        let b = Arm::read(vm, module, body, callee, no)?;
        let (base, next, is_base) = if a.calls == 0 {
            (a, b, true)
        } else {
            (b, a, false)
        };
        if base.calls != 0 || next.calls == 0 {
            return None;
        }
        let constant = match base.result {
            Term::Value(Operand::Parameter) => None,
            Term::Value(Operand::Constant(n)) => Some(n),
            _ => return None,
        };
        // Require each child to be consumed once, in evaluation order.
        use Operand::*;
        match (next.calls, next.result) {
            (1, Term::Value(Child(0)))
            | (1, Term::Binary(_, Child(0), Parameter | Constant(_)))
            | (1, Term::Binary(_, Parameter | Constant(_), Child(0)))
            | (2, Term::Binary(_, Child(0), Child(1))) => (),
            _ => return None,
        }
        let (origin, direction) = match (code[2].op, is_base) {
            (Lt, true) | (Ge, false) => (k - 1, 1),
            (Le, true) | (Gt, false) => (k, 1),
            (Gt, true) | (Le, false) => (k + 1, -1),
            (Ge, true) | (Lt, false) => (k, -1),
            _ => return None,
        };
        let mut strides = [0; 2];
        for (i, step) in strides.iter_mut().enumerate().take(next.calls) {
            let diff = -direction * next.shifts[i];
            if diff <= 0 {
                return None;
            }
            *step = usize::try_from(diff).ok()?;
        }
        Some(Self {
            origin,
            direction,
            constant,
            steps: [base.steps, next.steps],
            strides,
            calls: next.calls,
            result: next.result,
        })
    }

    fn cost(&self, distance: usize, remaining: u64) -> Option<Cost> {
        let mut costs = [Cost::default(); MAX_DISTANCE + 1];
        costs[0] = Cost {
            calls: 1,
            steps: self.steps[0],
        };
        for d in 1..=distance {
            let mut node = Cost {
                calls: 1,
                steps: self.steps[1],
            };
            for stride in &self.strides[..self.calls] {
                let child = &costs[d.saturating_sub(*stride)];
                node.calls = node.calls.checked_add(child.calls)?;
                node.steps = node.steps.checked_add(child.steps)?;
            }
            if node.steps > remaining {
                return None;
            }
            costs[d] = node;
        }
        Some(costs[distance])
    }

    #[inline]
    fn parameter(&self, distance: i64) -> f64 {
        (self.origin + self.direction * distance) as f64
    }

    #[inline]
    fn base(&self, distance: i64) -> f64 {
        self.constant.unwrap_or_else(|| self.parameter(distance))
    }

    // Two child calls keep two live numeric results. The operator is
    // selected outside the recursive path, so no opcode switch per node.
    #[inline(never)]
    fn split<F: Fn(f64, f64) -> f64 + Copy>(&self, distance: i64, op: F) -> f64 {
        if distance <= 0 {
            return self.base(distance);
        }
        let x = self.split(distance - self.strides[0] as i64, op);
        let y = self.split(distance - self.strides[1] as i64, op);
        op(x, y)
    }

    fn evaluate(&self, distance: i64) -> f64 {
        use Opcode::*;
        if self.calls == 2 {
            let Term::Binary(op, _, _) = self.result else {
                unreachable!()
            };
            return match op {
                Add => self.split(distance, |x, y| x + y),
                Sub => self.split(distance, |x, y| x - y),
                Mul => self.split(distance, |x, y| x * y),
                Div => self.split(distance, |x, y| x / y),
                _ => unreachable!(),
            };
        }
        // Unary recursion can unwind directly by reversing the stride.
        let step = self.strides[0] as i64;
        let mut d = distance - ((distance - 1) / step + 1) * step;
        let mut x = self.base(d);
        if let Term::Binary(op, a, b) = self.result {
            while d < distance {
                d += step;
                let read = |v| match v {
                    Operand::Parameter => self.parameter(d),
                    Operand::Constant(c) => c,
                    Operand::Child(_) => x,
                };
                let (left, right) = (read(a), read(b));
                x = match op {
                    Add => left + right,
                    Sub => left - right,
                    Mul => left * right,
                    Div => left / right,
                    _ => unreachable!(),
                };
            }
        }
        x
    }
}

pub(super) struct Completed {
    cost: Cost,
    result: f64,
}

impl Completed {
    pub(super) fn commit(self, vm: &mut Interpreter, dst: u16) -> u64 {
        vm.steps += self.cost.steps;
        vm.top().registers[dst as usize] = crate::trace::boxed(self.result);
        self.cost.calls
    }
}

impl Interpreter {
    /// The caller has charged Call and saved its continuation. A failed
    /// guard leaves both the step counter and all frames untouched.
    #[inline(never)]
    pub(super) fn recursive_call(&self, ins: js_bytecode::Instruction) -> Option<Completed> {
        let caller = self.frames.last()?;
        let base = ins.b as usize;
        let ValueData::Integer(argument) = caller.registers[base + 1].data() else {
            return None;
        };
        let target = &caller.registers[base];
        let f = target.as_function()?;
        if f.id as usize != caller.func_index
            || self.dispatch_depth != 1
            || !ordinary_target(caller, &f, self.realm_id)
            || !f.with_environments.is_empty()
            || f.dynamic_environments
                .iter()
                .any(|env| !env.borrow().is_empty())
            || js_runtime::gc::heap::poll_pending()
        {
            return None;
        }
        let module = caller.stored_module()?;
        let body = func_ref(module, caller.func_index);
        let plan = Recurrence::analyze(self, module, body, target)?;
        let d = (i64::from(*argument) - plan.origin) * plan.direction;
        if !(1..=MAX_DISTANCE as i64).contains(&d) {
            return None;
        }
        let stride = *plan.strides[..plan.calls].iter().min()?;
        let depth = (d as usize - 1) / stride + 2;
        if self.frames.len() + depth > MAX_FRAMES {
            return None;
        }
        let cost = plan.cost(d as usize, self.max_steps.saturating_sub(self.steps))?;
        if cost.calls < 8 {
            return None;
        }
        let result = plan.evaluate(d);
        Some(Completed { cost, result })
    }
}
