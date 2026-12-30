//! Inline simple constructors without exposing a partially initialized instance.
//! Cache bytecode positions only. Each invocation checks the actual callee,
//! prototype, property descriptors and arguments before it allocates an object.
use super::*;
use js_bytecode::{Instruction, Opcode::*};
use js_runtime::code::CodeId;
use js_runtime::object::ObjectData;

const MAX_FIELDS: usize = 8;
const CACHE_SIZE: usize = 128;

#[derive(Default)]
pub(super) struct Cache {
    entries: Vec<(CodeId, usize, Option<Plan>)>,
}

enum Plan {
    Assign(Assignments),
    Forward(Forward),
}

struct Assignments {
    // if (!arg) arg = constant
    defaults: Vec<(u16, u16)>,
    fields: Vec<(u16, Source)>,
}

enum Source {
    Argument(u16),
    Constant(u16),
    // this.key = arg ? arg : constant
    Or(u16, u16),
}

impl Cache {
    fn plan(&mut self, code: CodeId, index: usize, module: &BytecodeModule) -> Option<&Plan> {
        if code == CodeId::NULL || index == 0 {
            return None;
        }
        let slot = index % CACHE_SIZE;
        if self.entries.len() <= slot {
            self.entries
                .resize_with((slot + 1).next_power_of_two(), || (CodeId::NULL, 0, None));
        }
        let entry = &mut self.entries[slot];
        if entry.0 != code || entry.1 != index {
            let body = module.functions.get(index - 1)?;
            let plan = Forward::plan(module, body)
                .map(Plan::Forward)
                .or_else(|| Assignments::parse(body).map(Plan::Assign));
            *entry = (code, index, plan);
        }
        entry.2.as_ref()
    }
}

impl Assignments {
    fn parse(body: &BytecodeFunction) -> Option<Self> {
        if !body.is_simple_params
            || body.is_class_constructor
            || body.is_arrow
            || body.is_async
            || body.is_generator
            || !body.handlers.is_empty()
            || !body.eval_environments.is_empty()
            || body.arguments_object_slot.is_some()
            || body.param_count as usize > MAX_FIELDS
        {
            return None;
        }
        let is_arg = |i: &Instruction| {
            i.op == LdaLocal
                && i.b < body.param_count
                && body.locals.kinds().get(i.b as usize) == Some(&BindingKind::Parameter)
        };
        let mut init = Self {
            defaults: Vec::new(),
            fields: Vec::new(),
        };
        let mut pc = 0;
        let code = &body.code;
        while let [arg, not, test, value, set, ..] = &code[pc..] {
            if !is_arg(arg)
                || not.op != Not
                || not.b != arg.a
                || test.op != JumpIfFalse
                || test.b != not.a
                || test.a as usize != pc + 5
                || value.op != LdaConst
                || set.op != StaLocal
                || set.a != arg.b
                || set.b != value.a
            {
                break;
            }
            if init.defaults.len() == MAX_FIELDS {
                return None;
            }
            init.defaults.push((arg.b, value.b));
            pc += 5;
        }
        while let [this, key, rhs, ..] = &code[pc..] {
            if this.op != LdaThis || key.op != LdaConst {
                break;
            }
            if init.fields.len() == MAX_FIELDS
                || this.a == key.a
                || rhs.a == this.a
                || rhs.a == key.a
            {
                return None;
            }
            pc += 3;
            let source = if is_arg(rhs) {
                if let [test, again, skip, default, ..] = &code[pc..] {
                    if test.op == JumpIfFalse
                        && test.b == rhs.a
                        && test.a as usize == pc + 3
                        && *again == *rhs
                        && skip.op == Jump
                        && skip.a as usize == pc + 4
                        && default.op == LdaConst
                        && default.a == rhs.a
                    {
                        pc += 4;
                        Source::Or(rhs.b, default.b)
                    } else {
                        Source::Argument(rhs.b)
                    }
                } else {
                    Source::Argument(rhs.b)
                }
            } else if rhs.op == LdaConst {
                Source::Constant(rhs.b)
            } else {
                return None;
            };
            let write = code.get(pc)?;
            if !matches!(write.op, SetProp | SetPropStrict)
                || (write.a, write.b, write.c) != (this.a, key.a, rhs.a)
            {
                return None;
            }
            init.fields.push((key.b, source));
            pc += 1;
        }
        let [undefined, ret, ..] = &code[pc..] else {
            return None;
        };
        if init.fields.is_empty()
            || undefined.op != LdaUndefined
            || ret.op != Return
            || ret.a != undefined.a
        {
            return None;
        }
        Some(init)
    }

    fn stage(
        &self,
        module: &BytecodeModule,
        prototype: Value,
        args: &[Value],
        mut steps: u64,
        remaining: u64,
    ) -> Option<(ObjectData, u64)> {
        let undefined = Value::undefined();
        let mut parameters = [&undefined; MAX_FIELDS];
        let n = args.len().min(MAX_FIELDS);
        for i in 0..n {
            parameters[i] = &args[i];
        }
        for &(slot, key) in &self.defaults {
            let arg = &mut parameters[slot as usize];
            steps += 3;
            if is_falsy(arg) {
                *arg = module.constants.get(key);
                steps += 2;
            }
        }
        let mut fields = [("", &undefined); MAX_FIELDS];
        for (i, &(key, ref source)) in self.fields.iter().enumerate() {
            let ValueData::String(name) = module.constants.get(key).data() else {
                return None;
            };
            let name = name.as_str();
            // Duplicate stores are observable if a prior write failed.
            if fields[..i].iter().any(|&(seen, _)| seen == name) {
                return None;
            }
            fields::plain_store(&prototype, name)?;
            steps += 4;
            let value = match *source {
                Source::Argument(a) => parameters[a as usize],
                Source::Constant(k) => module.constants.get(k),
                Source::Or(a, k) => {
                    let v = parameters[a as usize];
                    if is_falsy(v) {
                        steps += 2;
                        module.constants.get(k)
                    } else {
                        steps += 3;
                        v
                    }
                }
            };
            fields[i] = (name, value);
        }
        steps += 2; // LdaUndefined, Return
        if steps > remaining {
            return None;
        }
        let mut object = ObjectData::new().with_proto(Some(prototype));
        object
            .properties
            .install_initial_fields(&fields[..self.fields.len()])
            .then_some((object, steps))
    }
}

pub(super) struct Done {
    pub(super) result: Value,
    pub(super) steps: u64,
    pub(super) cost: u32,
    #[cfg(any(feature = "jit", feature = "aot"))]
    pub(super) targets: (CodeId, usize, Option<usize>),
}

impl Interpreter {
    pub(super) fn inline_new(
        &self,
        ins: Instruction,
        remaining: u64,
        native: bool,
        accept: impl FnOnce(CodeId, usize, Option<usize>) -> bool,
    ) -> Option<Done> {
        let caller = self.frames.last()?;
        let module = caller.stored_module()?;
        let base = ins.b as usize;
        let f = caller.registers[base].as_function()?;
        if !ordinary_target(caller, &f, self.realm_id)
            || !f.is_constructor
            || f.this_cell.is_some()
            || f.superclass.is_some()
        {
            return None;
        }
        let code = f.code;
        let index = f.id as usize;
        let mut cache = self.initializers.borrow_mut();
        let plan = cache.plan(code, index, module)?;
        let prototype = {
            let object = f.object.borrow();
            let PropertyDescriptor::Data { value, .. } = object.properties.get("prototype")? else {
                return None;
            };
            if !matches!(value.data(), ValueData::Object(_)) {
                return None;
            }
            value.clone()
        };
        let mut nested = None;
        let mut overhead = 0;
        let init = match plan {
            Plan::Assign(init) => init,
            Plan::Forward(forward) => {
                // The fresh receiver has no own fields yet. A data method on
                // its prototype and the unmodified apply intrinsic cannot
                // publish it before the initializer runs.
                let ValueData::String(key) = module.constants.get(forward.key).data() else {
                    return None;
                };
                let method = self.named_data(&prototype, key.as_str())?;
                if !self.is_direct_apply(&self.named_data(&method, "apply")?) {
                    return None;
                }
                let target = method.as_function()?;
                if !ordinary_target(caller, &target, self.realm_id) || target.this_cell.is_some() {
                    return None;
                }
                let callee = target.id as usize;
                overhead = forward.steps;
                nested = Some(callee);
                let Plan::Assign(init) = cache.plan(code, callee, module)? else {
                    return None;
                };
                init
            }
        };
        let calls = 1 + usize::from(nested.is_some());
        if self.frames.len() + calls > MAX_FRAMES || !accept(code, index, nested) {
            return None;
        }
        let ticks = 2 * calls as u32;
        let limit = if self.dispatch_depth == 1 {
            let until_poll = self.poll_countdown.saturating_sub(1);
            if native {
                if until_poll < ticks {
                    return None;
                }
                remaining
            } else {
                remaining.min(u64::from(until_poll))
            }
        } else {
            remaining
        };
        let args = &caller.registers[base + 1..base + 1 + ins.c as usize];
        let (object, steps) = init.stage(module, prototype, args, overhead, limit)?;
        Some(Done {
            result: Value::object(Gc::new(object)),
            steps,
            #[cfg(any(feature = "jit", feature = "aot"))]
            targets: (code, index, nested),
            cost: if native { ticks } else { steps as u32 },
        })
    }
}
