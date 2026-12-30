//! Bounded evaluation of read-only method bodies. No calls to user code,
//! writes or object allocations are allowed before committing the result.
//! A failed guard restarts with the ordinary call machinery at the same PC.
use super::*;
use js_bytecode::{fusion::is_number, Instruction};
use js_runtime::code::CodeId;

pub(super) const REGISTERS: usize = 5;
const DEPTH: usize = 4;
const SITES: usize = 256;

#[derive(Default)]
pub(super) struct Cache {
    // Eligibility depends on the immutable bytecode, never the closure.
    bodies: Vec<(CodeId, usize, bool)>,
    fields: fields::Cache,
}

pub(super) struct Done {
    pub value: Value,
    pub steps: u64,
}

#[cfg(any(feature = "jit", feature = "aot"))]
pub(crate) fn compact_method(body: &BytecodeFunction) -> bool {
    eligible(body) && body.code.iter().enumerate().all(|(pc, call)| {
        call.op != Opcode::CallMethod
            || body.code.get(pc + 1).is_some_and(|ret| {
                ret.op == Opcode::Return && ret.a == call.a
            })
    })
}

/// Only the original, unwrapped native operation can bypass ToNumber.
pub(super) fn numeric_builtin(vm: &Interpreter, f: &JsFunction, args: &[Value]) -> Option<Value> {
    let op = crate::builtins::unary_math(f.native?)?;
    let [x] = args else { return None };
    if !is_number(x) || f.bound_target.is_some() || f.bound_this.is_some() || !f.bound_args.is_empty() {
        return None;
    }
    let data = f.object.borrow();
    if data.proxy().is_some() || data.function_realm().is_some_and(|id| *id != vm.realm_id) {
        return None;
    }
    Some(op(num_f64(x)))
}
fn eligible(body: &BytecodeFunction) -> bool {
    use Opcode::*;
    if body.is_arrow
        || body.is_async
        || body.is_generator
        || body.is_class_constructor
        || !body.is_simple_params
        || body.arguments_object_slot.is_some()
        || body.register_count as usize > REGISTERS
        || body.code.len() > 40
    {
        return false;
    }
    body.code.iter().enumerate().all(|(pc, i)| match i.op {
        LdaLocal => body.locals.kinds().get(i.b as usize) == Some(&BindingKind::Parameter),
        Jump | JumpIfTrue | JumpIfFalse | JumpIfNullish => i.a as usize > pc,
        LdaThis | LdaUpvalue | LdaConst | LdaNull | LdaFalse | LdaTrue | LdaUndefined
        | GetGlobal | GetNamedProp | GetProp | CallMethod | Mov | Add | Sub | Mul | Div
        | BitAnd | BitOr | BitXor | Not | Eq | StrictEq | Return => true,
        _ => false,
    })
}

impl Cache {
    #[inline]
    fn accepts(&mut self, id: CodeId, index: usize, body: &BytecodeFunction) -> bool {
        let slot = index % SITES;
        if let Some(&(code, key, yes)) = self.bodies.get(slot) {
            if code == id && key == index {
                return yes;
            }
        }
        let yes = eligible(body);
        if self.bodies.len() <= slot {
            self.bodies
                .resize((slot + 1).next_power_of_two(), (CodeId::NULL, 0, false));
        }
        self.bodies[slot] = (id, index, yes);
        yes
    }

    #[inline(never)]
    fn run(
        &mut self,
        vm: &Interpreter,
        caller: &CallFrame,
        module: &BytecodeModule,
        call: &[Value],
        depth: usize,
        remaining: &mut u64,
    ) -> Option<Value> {
        use Opcode::*;
        let receiver = &call[0];
        let target = call[1].as_function()?;
        if target.native.is_some() && vm.frames.len() + depth <= MAX_FRAMES {
            return numeric_builtin(vm, &target, &call[2..]);
        }
        let index = target.id as usize;
        if depth > DEPTH
            || vm.frames.len() + depth > MAX_FRAMES
            || index == 0
            || target.code.is_null()
            || target.code != caller.code_id()
        {
            return None;
        }
        let body = module.functions.get(index - 1)?;
        if !self.accepts(target.code, index, body)
            || !receiver.is_object()
            || receiver.is_function()
            || !ordinary_target(caller, &target, vm.realm_id)
            || target.this_cell.is_some()
            || !target.with_environments.is_empty()
            || target
                .dynamic_environments
                .iter()
                .any(|env| !env.borrow().is_empty())
        {
            return None;
        }

        let mut r: [Value; REGISTERS] = std::array::from_fn(|_| Value::undefined());
        let mut pc = 0;
        loop {
            let ins = *body.code.get(pc)?;
            *remaining = remaining.checked_sub(1)?;
            pc += 1;
            let (a, b, c) = (ins.a as usize, ins.b as usize, ins.c as usize);
            let result = match ins.op {
                LdaThis => receiver.clone(),
                LdaLocal => call.get(2 + b).cloned().unwrap_or_else(Value::undefined),
                LdaUpvalue => target.upvalues.get(b)?.get().ok()?,
                LdaConst => module.constants.get(ins.b).clone(),
                LdaUndefined => Value::undefined(),
                LdaNull => Value::null(),
                LdaTrue | LdaFalse => Value::boolean(ins.op == LdaTrue),
                Mov => r[b].clone(),
                GetGlobal => {
                    let ValueData::String(name) = module.constants.get(ins.b).data() else {
                        return None;
                    };
                    vm.global_data(name.as_str())?
                }
                GetNamedProp => {
                    let ValueData::String(name) = module.constants.get(ins.c).data() else {
                        return None;
                    };
                    self.fields
                        .read(target.code, &r[b], ins.c, name)
                        .or_else(|| {
                            if r[b].is_function() {
                                vm.named_data(&r[b], name.as_str())
                            } else {
                                None
                            }
                        })?
                }
                GetProp => fields::load(&r[b], &r[c])?,
                CallMethod => self.run(
                    vm,
                    caller,
                    module,
                    r.get(b..b + 2 + c)?,
                    depth + 1,
                    remaining,
                )?,
                Add | Sub | Mul | Div | BitAnd | BitOr | BitXor => {
                    let (x, y) = (&r[b], &r[c]);
                    if !is_number(x) || !is_number(y) {
                        return None;
                    }
                    match ins.op {
                        Add => add_numbers(x, y),
                        Sub => numeric_sub(x.clone(), y.clone()),
                        Mul => numeric_mul(x.clone(), y.clone()),
                        Div => Value::number(num_f64(x) / num_f64(y)),
                        BitAnd => Value::integer(to_int32(x) & to_int32(y)),
                        BitOr => Value::integer(to_int32(x) | to_int32(y)),
                        _ => Value::integer(to_int32(x) ^ to_int32(y)),
                    }
                }
                Not => Value::boolean(!r[b].to_boolean()),
                Eq | StrictEq => compare(ins.op, &r[b], &r[c])?,
                Jump | JumpIfFalse | JumpIfTrue | JumpIfNullish => {
                    if match ins.op {
                        Jump => true,
                        JumpIfNullish => r[b].is_nullish(),
                        _ => r[b].to_boolean() == (ins.op == JumpIfTrue),
                    } {
                        pc = a;
                    }
                    continue;
                }
                Return => return Some(std::mem::replace(&mut r[a], Value::undefined())),
                _ => return None,
            };
            r[a] = result;
        }
    }
}

impl Interpreter {
    pub(super) fn short_method(&self, ins: Instruction) -> Option<Done> {
        let caller = self.frames.last()?;
        let module = caller.stored_module()?;
        let start = ins.b as usize;
        let call = &caller.registers[start..start + 2 + ins.c as usize];
        let mut limit = self.max_steps.saturating_sub(self.steps).min(64);
        if self.dispatch_depth == 1 {
            limit = limit.min(u64::from(self.poll_countdown.saturating_sub(1)));
        }
        let mut remaining = limit;
        let value =
            self.short_calls
                .borrow_mut()
                .run(self, caller, module, call, 1, &mut remaining)?;
        Some(Done {
            value,
            steps: limit - remaining,
        })
    }
}

pub(super) fn compare(op: Opcode, x: &Value, y: &Value) -> Option<Value> {
    if op == Opcode::StrictEq || type_tag(x.data()) == type_tag(y.data()) {
        Some(Value::boolean(eq_strict_ref(x, y)))
    } else if x.is_nullish() || y.is_nullish() {
        Some(Value::boolean(
            (x.is_nullish() || x.is_html_dda()) && (y.is_nullish() || y.is_html_dda()),
        ))
    } else {
        None
    }
}
