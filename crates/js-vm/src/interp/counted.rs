//! Checks for non-reentrant counted loops. Only numeric snapshots survive
//! until the result is committed to the two guarded destinations.
use super::*;
use js_bytecode::region::{Callee, Destination, Input, Region, RegionInputs};
// Bound functions and proxies may share their target's code identity.
pub(crate) fn ordinary_target(
    caller: &CallFrame,
    f: &JsFunction,
    realm: js_runtime::code::RealmId,
) -> bool {
    f.code == caller.code_id() && f.module_instance == caller.module_instance && unwrapped(f, realm)
}

pub(super) fn unwrapped(f: &JsFunction, realm: js_runtime::code::RealmId) -> bool {
    if f.native.is_some()
        || f.bound_target.is_some()
        || f.bound_this.is_some()
        || !f.bound_args.is_empty()
    {
        return false;
    }
    let obj = f.object.borrow();
    obj.proxy().is_none() && obj.function_realm().is_none_or(|id| *id == realm)
}

impl Interpreter {
    // A dynamic or lexical declaration hides even a non-configurable
    // global property. Accessors and inherited values need the full VM.
    pub(crate) fn global_data(&self, name: &str) -> Option<Value> {
        if self.dynamic_binding_cell(name).is_some() {
            return None;
        }
        let realm = self.ctx.realm.borrow();
        if realm.global_lexical.borrow().get(name).is_some() {
            return None;
        }
        let global = realm.global_object.borrow();
        match global.properties.get(name)? {
            PropertyDescriptor::Data { value, .. } => Some(value.clone()),
            _ => None,
        }
    }
}
fn number(v: &Value) -> Option<f64> {
    match v.data() {
        ValueData::Integer(i) => Some(f64::from(*i)),
        ValueData::Number(n) => Some(*n),
        _ => None,
    }
}

fn name(module: &BytecodeModule, key: u16) -> Option<&str> {
    match module.constants.get(key).data() {
        ValueData::String(s) => Some(s.as_str()),
        _ => None,
    }
}

// A real own data property takes precedence over every prototype lookup.
// Reject accessors and exotic objects even when a previous probe succeeded.
fn data(value: &Value, key: &str, inherited: bool, writable: bool) -> Option<Value> {
    let ValueData::Object(handle) = value.data() else {
        return None;
    };
    let object = handle.borrow();
    if !object.plain_for_ic() {
        return None;
    }
    match object.properties.get(key) {
        Some(PropertyDescriptor::Data { value, attr }) if !writable || attr.writable => {
            Some(value.clone())
        }
        None if inherited => data(object.proto.as_ref()?, key, false, false),
        _ => None,
    }
}

// Verify the actual function, not the spelling of the method or the name
// of its class. Arrow functions may have an unrelated lexical receiver.
fn method(
    frame: &CallFrame,
    module: &BytecodeModule,
    realm: js_runtime::code::RealmId,
    receiver: &Value,
    key: &str,
) -> Option<(usize, f64)> {
    let value = data(receiver, key, true, false)?;
    let f = value.as_function()?;
    if f.this_cell.is_some() || !ordinary_target(frame, &f, realm) {
        return None;
    }
    let index = f.id as usize;
    let func = module.functions.get(index.checked_sub(1)?)?;
    if func.is_arrow
        || func.is_generator
        || func.is_async
        || func.is_class_constructor
        || !func.is_simple_params
        || func.param_count != 0
        || func.arguments_object_slot.is_some()
        || func.function_name_slot.is_some()
        || !func.handlers.is_empty()
        || !func.eval_environments.is_empty()
    {
        return None;
    }
    let [this, get, ret, ..] = &func.code[..] else {
        return None;
    };
    if this.op != Opcode::LdaThis
        || get.op != Opcode::GetNamedProp
        || get.b != this.a
        || ret.op != Opcode::Return
        || ret.a != get.a
    {
        return None;
    }
    Some((
        index,
        number(&data(receiver, name(module, get.c)?, false, false)?)?,
    ))
}

pub(super) struct Bounds {
    pub start: i32,
    pub end: i32,
    pub cost: u64,
}

pub(super) fn bounds(vm: &Interpreter, plan: &Region) -> Option<Bounds> {
    let frame = vm.frames.last()?;
    let module = frame.stored_module()?;
    let code = &func_ref(module, frame.func_index).code[plan.head..=plan.back];
    let local = |slot: u16| frame.locals[slot as usize].get_inline();
    let counter = frame.locals[code[0].b as usize].get_inline_mutable()?;
    let bound = if code[1].op == Opcode::LdaConst {
        module.constants.get(code[1].b).clone()
    } else {
        local(code[1].b)?
    };
    let (ValueData::Integer(start), ValueData::Integer(limit)) = (counter.data(), bound.data())
    else {
        return None;
    };
    let (end, forward) = match code[2].op {
        Opcode::Lt => (*limit, true),
        Opcode::Le => (limit.checked_add(1)?, true),
        Opcode::Gt => (*limit, false),
        Opcode::Ge => (limit.checked_sub(1)?, false),
        _ => return None,
    };
    let left = start.abs_diff(end);
    // Leave the final trip to normal lowering so every temporary is
    // restored, including the last arguments and property keys.
    // Tiny tails do not amortize the snapshot and commit callbacks.
    if left < 16 || (*start < end) != forward {
        return None;
    }
    let mut cost = code.len() as u64;
    if let Some((_, call)) = plan.call {
        if vm.frames.len() >= MAX_FRAMES {
            return None;
        }
        cost += match call {
            Callee::Global { steps, .. } => u64::from(steps),
            Callee::Method => 3,
        };
    }
    Some(Bounds {
        start: *start,
        end,
        cost,
    })
}

pub(super) fn snapshot(
    vm: &Interpreter,
    plan: &Region,
    start: i32,
    stop: i32,
) -> Option<(RegionInputs, Option<(u32, usize)>)> {
    let frame = vm.frames.last()?;
    let module = frame.stored_module()?;
    let local = |slot: u16| frame.locals[slot as usize].get_inline();
    let mut input = RegionInputs::default();
    input.bounds.start = start;
    input.bounds.stop = stop;
    input.bounds.accumulator = match plan.destination {
        Destination::Local(dst) => number(&frame.locals[dst as usize].get_inline_mutable()?)?,
        Destination::Field { receiver, key } => {
            number(&data(&local(receiver)?, name(module, key)?, false, true)?)?
        }
    };
    let mut method_id = None;
    let mut slots = &mut input.values[..];
    for &source in &plan.inputs {
        let (dst, tail) = slots.split_at_mut_checked(source.width())?;
        slots = tail;
        dst[0] = match source {
            Input::Local(slot) => number(&local(slot)?)?,
            Input::Field { receiver, key } => {
                number(&data(&local(receiver)?, name(module, key)?, false, false)?)?
            }
            Input::Method { receiver, key } => {
                let (index, value) = method(
                    frame,
                    module,
                    vm.realm_id,
                    &local(receiver)?,
                    name(module, key)?,
                )?;
                method_id = Some(index);
                value
            }
            Input::Dense { receiver, mask } => {
                let value = local(receiver)?;
                let ValueData::Object(handle) = value.data() else {
                    return None;
                };
                let object = handle.borrow();
                if !object.dense_for_ic() {
                    return None;
                }
                let elements = object.elements.as_ref()?.get(..=usize::from(mask))?;
                for (out, v) in dst.iter_mut().zip(elements) {
                    *out = number(v)?;
                }
                continue;
            }
        };
    }
    let target = match plan.call {
        Some((site, Callee::Global { key, index, .. })) => {
            let value = vm.global_data(name(module, key)?)?;
            let f = value.as_function()?;
            if f.id != index || !ordinary_target(frame, &f, vm.realm_id) {
                return None;
            }
            Some((site, index as usize))
        }
        Some((site, Callee::Method)) => Some((site, method_id?)),
        None => None,
    };
    Some((input, target))
}

pub(super) fn finish(frame: &CallFrame, plan: &Region, stop: i32, sum: f64) -> Option<()> {
    let module = frame.stored_module()?;
    let index = func_ref(module, frame.func_index).code[plan.head].b;
    let v = Value::number(sum);
    let value = as_int(&v).map_or(v, Value::integer);
    match plan.destination {
        Destination::Local(dst) => frame.locals[dst as usize]
            .set_inline_mutable(value)
            .then_some(())?,
        Destination::Field { receiver, key } => {
            let obj = frame.locals[receiver as usize].get_inline()?;
            let ValueData::Object(handle) = obj.data() else {
                return None;
            };
            let mut object = handle.borrow_mut();
            let PropertyDescriptor::Data { value: dst, .. } =
                object.properties.get_mut(name(module, key)?)?
            else {
                return None;
            };
            *dst = value;
        }
    }
    frame.locals[index as usize]
        .set_inline_mutable(Value::integer(stop))
        .then_some(())
}

/// Count consecutive back edges in this frame. The heat is a hint
/// only. Always read the actual PC and verify the complete instruction span.
#[inline]
pub(super) fn heat(frame: &mut CallFrame, back: usize) -> u16 {
    let tag = (back as u32) << 16;
    let hits = if frame.loop_heat & 0xffff0000 == tag {
        (frame.loop_heat as u16).saturating_add(1)
    } else {
        1
    };
    frame.loop_heat = tag | u32::from(hits);
    hits
}

// Interpreter-local plans contain no GC references. Code ids are unique
// within the owning VM, and cached misses avoid rescanning unsupported loops.
enum Batch {
    Counted(js_bytecode::region::Plan, Region),
    Numeric(numeric::Loop),
    Fold(fold::Plan),
}

#[derive(Default)]
pub(super) struct Cache {
    warm: u64,
    sites:
        rustc_hash::FxHashMap<(js_runtime::code::CodeId, usize, usize, usize), Option<Rc<Batch>>>,
}

impl Cache {
    /// Retry a proven batch on the first back edge of the next invocation.
    /// Collisions in this hint only cause an early lookup. The cache still
    /// checks the full code identity and revalidates every dynamic input.
    #[inline]
    pub fn ready(&self, frame: &mut CallFrame, back: usize) -> bool {
        match heat(frame, back) {
            4 => true,
            1 => self.warm & (1 << (back & 63)) != 0,
            _ => false,
        }
    }

    fn get(&mut self, frame: &CallFrame, back: usize) -> Option<Rc<Batch>> {
        let module = frame.stored_module()?;
        let head = frame.pc;
        let key = (frame.code_id(), frame.func_index, head, back);
        if let Some(cached) = self.sites.get(&key) {
            return cached.clone();
        }
        let code = &func_ref(module, frame.func_index).code[head..=back];
        let batch = js_bytecode::region::analyze(module, code, head, 0)
            .map(|(expr, guard)| Batch::Counted(expr, guard))
            .or_else(|| fold::Plan::new(code, head).map(Batch::Fold))
            .or_else(|| numeric::Loop::new(frame, back).map(Batch::Numeric))
            .map(Rc::new);
        // Bound persistent cost even for programs generating code in a loop.
        if self.sites.len() == 128 {
            self.sites.clear();
            self.warm = 0;
        }
        self.sites.insert(key, batch.clone());
        batch
    }
}

impl Interpreter {
    /// Execute a guarded superinstruction in Rust. Native frames have their
    /// own OSR thresholds, feedback, budgets and code paths.
    #[inline(never)]
    pub(super) fn interpret_loop(&mut self, back: usize) {
        #[cfg(any(feature = "jit", feature = "aot"))]
        if self.native_budget() {
            return;
        }
        let Some(batch) = self.loop_cache.get(self.frames.last().unwrap(), back) else {
            return;
        };
        if self.dispatch_depth == 1 && js_runtime::gc::heap::poll_pending() {
            return;
        }
        let steps = match batch.as_ref() {
            Batch::Counted(expr, plan) => self.counted_steps(expr, plan),
            Batch::Fold(plan) => plan
                .run(self, self.max_steps.saturating_sub(self.steps))
                .map(|done| {
                    done.commit(self);
                    done.steps
                }),
            Batch::Numeric(plan) => {
                let budget = self.max_steps.saturating_sub(self.steps);
                plan.run(self.frames.last_mut().unwrap(), budget)
            }
        };
        if let Some(steps) = steps {
            self.loop_cache.warm |= 1 << (back & 63);
            self.steps += steps;
            if self.dispatch_depth == 1 {
                // No allocation, callbacks or pending work in the batch.
                // Poll at the next bytecode boundary with live registers.
                self.poll_countdown = 1;
            }
        }
    }

    fn counted_steps(&self, expr: &js_bytecode::region::Plan, plan: &Region) -> Option<u64> {
        let frame = self.frames.last()?;
        let module = frame.stored_module()?;
        let Bounds { start, end, cost } = bounds(self, plan)?;
        // Run one final trip through normal dispatch to restore every
        // register. Avoid crossing a budget boundary, even in a callee.
        let trips = u64::from(start.abs_diff(end)) - 1;
        if self.max_steps.saturating_sub(self.steps) < cost * (trips + 1) + 4 {
            return None;
        }
        let stop = if start < end { end - 1 } else { end + 1 };
        let (inputs, _) = snapshot(self, plan, start, stop)?;
        let sum = evaluate(module, expr, inputs)?;
        finish(frame, plan, stop, sum)?;
        Some(cost * trips)
    }
}

#[derive(Clone, Copy)]
enum Operand {
    Accumulator,
    Counter,
    Constant(f64),
    Dense(usize, u8),
    Binary(Opcode, usize, usize),
}

// Reduce invariant expressions and the body of a short numeric leaf once.
// No reassociation, closed-form sum or conversion of -0 to an integer.
fn evaluate(
    module: &BytecodeModule,
    plan: &js_bytecode::region::Plan,
    input: RegionInputs,
) -> Option<f64> {
    use js_bytecode::region::Node;
    use Operand::*;
    let mut terms = [Constant(0.); 40];
    for (i, node) in plan.nodes.iter().enumerate() {
        let term = match *node {
            Node::Index => Counter,
            Node::Accumulator => Accumulator,
            Node::Constant(k) => Constant(k),
            Node::Input(slot) => Constant(input.values[slot]),
            Node::Dense(slot, mask) => Dense(slot, mask),
            Node::Arithmetic(op, x, y) => match (terms[x], terms[y]) {
                (Constant(a), Constant(b)) => Constant(match op {
                    Opcode::Add => a + b,
                    Opcode::Sub => a - b,
                    Opcode::Mul => a * b,
                    Opcode::Div => a / b,
                    _ => return None,
                }),
                _ => Binary(op, x, y),
            },
            Node::Leaf(index, _, ref args) => {
                let body = &module.functions[index as usize - 1].code;
                let [left, right, op, ret, ..] = body.as_slice() else {
                    return None;
                };
                if left.op != Opcode::LdaLocal
                    || right.op != Opcode::LdaLocal
                    || left.a == right.a
                    || op.b != left.a
                    || op.c != right.a
                    || ret.op != Opcode::Return
                    || ret.a != op.a
                {
                    return None;
                }
                Binary(op.op, args[left.b as usize], args[right.b as usize])
            }
        };
        *terms.get_mut(i)? = term;
    }
    let Binary(op, lhs, rhs) = terms[plan.result] else {
        return None;
    };
    if !matches!(terms[lhs], Accumulator) {
        return None;
    }
    let start = input.bounds.start;
    let stop = input.bounds.stop;
    let mut sum = input.bounds.accumulator;
    macro_rules! fold {
        ($op:tt, $index:ident, $value:expr) => {{
            let mut $index = start;
            let delta = if start < stop { 1 } else { -1 };
            while $index != stop {
                sum = sum $op $value;
                $index += delta;
            }
        }};
    }
    macro_rules! run {
        ($index:ident, $value:expr) => {
            match op {
                Opcode::Add => fold!(+, $index, $value),
                Opcode::Sub => fold!(-, $index, $value),
                Opcode::Mul => fold!(*, $index, $value),
                Opcode::Div => fold!(/, $index, $value),
                _ => return None,
            }
        };
    }
    match terms[rhs] {
        Counter => run!(i, f64::from(i)),
        Constant(k) => run!(i, k),
        Dense(base, mask) => run!(i, input.values[base + (i as usize & mask as usize)]),
        _ => return None,
    }
    Some(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_batches_charge_only_executed_opcodes() {
        for source in [
            r#"(function(){
                var a=new Array(192).fill(0), x=0, sum=0;
                for (var i=0; i<192; i++) {
                    x=i-10;
                    if (x<5) x=5; else if (x>160) x=160;
                    sum+=x;
                    a[i]=sum;
                }
                return a[191]+a[93]+x;
            })()"#,
            r#"(function(){
                var i=100, s=0;
                while (--i>=0) {
                    if (i&1) s+=i;
                    else s-=i;
                }
                return s;
            })()"#,
        ] {
            let program = js_parser::parse_script(source).unwrap();
            let module = Rc::new(js_bytecode::compile_program(&program).unwrap());
            let mut vm = Interpreter::fresh();
            let id = vm
                .persistent
                .borrow_mut()
                .register_code(module.clone())
                .unwrap();
            let run = |vm: &mut Interpreter| {
                let locals = build_locals(&module.main, &[]);
                let result = vm.run_module_in_graph(&[&module], 0, locals, id).unwrap();
                (to_string(&result), vm.steps)
            };
            let first = run(&mut vm);
            assert!(
                vm.loop_cache
                    .sites
                    .values()
                    .flatten()
                    .any(|batch| matches!(batch.as_ref(), Batch::Numeric(_))),
                "{source}"
            );
            let warm = run(&mut vm);
            for entry in vm.loop_cache.sites.values_mut() {
                *entry = None;
            }
            let scalar = run(&mut vm);
            assert_eq!(first, scalar);
            assert_eq!(warm, scalar);
        }
    }
}
