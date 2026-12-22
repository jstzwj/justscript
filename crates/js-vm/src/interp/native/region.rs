//! Resolve a JIT region's dynamic guards once per run. The region may only
//! read numeric snapshots. No VM calls, heap pointers or GC polls inside.
use super::*;
use js_codegen::abi::RegionInputs;
use js_codegen::region::{Callee, Destination, Input, Region};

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
    if f.this_cell.is_some() || !direct::ordinary_target(frame, &f, realm) {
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

pub(super) fn prepare(
    vm: &mut Interpreter,
    slot: usize,
    plan: &Region,
    pc: u32,
    remaining: &mut u64,
) -> Option<RegionInputs> {
    if pc as usize != plan.head {
        return None;
    }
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
    let mut trips = left - 1;
    let mut cost = code.len() as u64;
    if let Some((_, call)) = plan.call {
        if vm.frames.len() >= MAX_FRAMES {
            return None;
        }
        cost += match call {
            Callee::Global { steps, .. } => u64::from(steps),
            Callee::Method => 3,
        };
        // A call and its return normally consume two GC ticks. Let the
        // next ordinary call reach the safe point with all registers live.
        if vm.dispatch_depth == 1 {
            trips = trips.min(vm.poll_countdown.saturating_sub(1) / 2);
            if trips < 2 {
                vm.top().retry_header = pc;
                return None;
            }
        }
    }
    // Reserve the final ordinary trip and four header PCs, less the
    // load already charged. A shorter budget retains the exact failure PC.
    if *remaining < cost * (u64::from(trips) + 1) + 3 {
        return None;
    }
    let mut input = RegionInputs::default();
    input.bounds.start = *start;
    input.bounds.stop = if forward {
        start.checked_add_unsigned(trips)?
    } else {
        start.checked_sub_unsigned(trips)?
    };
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
            if f.id != index || !direct::ordinary_target(frame, &f, vm.realm_id) {
                return None;
            }
            Some((site, index as usize))
        }
        Some((site, Callee::Method)) => Some((site, method_id?)),
        None => None,
    };
    // The last fallible check requires an installed call target. Compilation
    // heat, activation counts and caller hits are committed together.
    let field_update = matches!(plan.destination, Destination::Field { .. });
    if vm
        .persistent
        .borrow_mut()
        .jit
        .enter_region(slot, target, u64::from(trips), field_update)
        .is_none()
    {
        vm.top().retry_header = pc;
        return None;
    }
    if target.is_some() && vm.dispatch_depth == 1 {
        vm.poll_countdown -= 2 * trips;
    }
    // The header's first instruction has already been charged.
    *remaining -= cost * u64::from(trips) - 1;
    Some(input)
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
