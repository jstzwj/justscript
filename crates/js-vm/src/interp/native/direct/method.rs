//! Call a verified native method with an initialized, stack-local register
//! bank. Only read-only bytecodes can enter this adapter. An unsupported
//! input discards the bank and replays the call with a normal VM frame.
use super::*;
use crate::interp::short_call::{compare, REGISTERS};

struct Method<'a> {
    vm: &'a Interpreter,
    module: &'a BytecodeModule,
    target: &'a JsFunction,
    receiver: &'a Value,
    args: &'a [Value],
    registers: [Value; REGISTERS],
}

impl Method<'_> {
    fn read(&self, pc: u32) -> Option<Value> {
        use Opcode::*;
        let ins = func_ref(self.module, self.target.id as usize).code[pc as usize];
        let (b, c) = (ins.b as usize, ins.c as usize);
        let r = &self.registers;
        Some(match ins.op {
            LdaThis => self.receiver.clone(),
            LdaLocal => self.args.get(b).cloned().unwrap_or_else(Value::undefined),
            LdaUpvalue => self.target.upvalues.get(b)?.get().ok()?,
            LdaConst => self.module.constants.get(ins.b).clone(),
            LdaNull => Value::null(),
            LdaUndefined => Value::undefined(),
            LdaTrue | LdaFalse => Value::boolean(ins.op == LdaTrue),
            Mov => r[b].clone(),
            Not => Value::boolean(!r[b].to_boolean()),
            GetGlobal => {
                let ValueData::String(key) = self.module.constants.get(ins.b).data() else {
                    return None;
                };
                self.vm.global_data(key.as_str())?
            }
            GetNamedProp => {
                let ValueData::String(key) = self.module.constants.get(ins.c).data() else {
                    return None;
                };
                self.vm.named_data(&r[b], key.as_str())?
            }
            GetProp => fields::load(&r[b], &r[c])?,
            Eq | StrictEq => compare(ins.op, &r[b], &r[c])?,
            _ => return None,
        })
    }
}

impl Host for Method<'_> {
    fn registers(&mut self) -> &mut [Value] {
        &mut self.registers
    }

    fn try_load_local(&mut self, dst: usize, slot: usize) -> bool {
        self.registers[dst] = self
            .args
            .get(slot)
            .cloned()
            .unwrap_or_else(Value::undefined);
        true
    }

    fn try_receiver(&mut self, kind: u32, dst: usize, slot: usize) -> bool {
        match kind {
            0 => {
                self.registers[dst] = self.receiver.clone();
                true
            }
            1 => self.try_load_local(dst, slot),
            _ => false,
        }
    }

    fn execute(&mut self, pc: u32, _: &mut u64) -> Status {
        if let Some(value) = self.read(pc) {
            let dst = func_ref(self.module, self.target.id as usize).code[pc as usize].a;
            self.registers[dst as usize] = value;
            Status::Ok
        } else {
            Status::Fault
        }
    }
}

pub(super) fn execute(
    vm: &Interpreter,
    module: &BytecodeModule,
    target: &JsFunction,
    receiver: &Value,
    args: &[Value],
    entry: Entry,
    action: Option<&NativeAction>,
    remaining: &mut u64,
) -> Option<(Value, Option<usize>)> {
    let mut host = Method {
        vm,
        module,
        target,
        receiver,
        args,
        registers: std::array::from_fn(|_| Value::undefined()),
    };
    let mut scratch = Scratch::default();
    scratch.remaining = *remaining;
    let _scope = js_runtime::gc::heap::NativeScope::enter();
    // SAFETY: the selected action owns the matching entry, the compact
    // admission check bounded the registers, and all callbacks are pure.
    let status = unsafe { abi::invoke(entry, &mut host, &mut scratch) };
    if status == Status::Call {
        let action = action?;
        if vm.frames.len() + 2 > MAX_FRAMES || (vm.dispatch_depth == 1 && vm.poll_countdown <= 4) {
            return None;
        }
        let pc = scratch.pc;
        let ins = func_ref(module, target.id as usize).code.get(pc as usize)?;
        if ins.op != Opcode::CallMethod {
            return None;
        }
        let base = ins.b as usize;
        let call = host.registers.get(base..base + 2 + ins.c as usize)?;
        let receiver = &call[0];
        let callee = call[1].as_function()?;
        if callee.native.is_some() {
            let result = crate::interp::short_call::numeric_builtin(vm, &callee, &call[2..])?;
            *remaining = scratch.remaining.checked_sub(1)?;
            return Some((result, None));
        }
        if !receiver.is_object()
            || receiver.is_function()
            || !ordinary_target(vm.frames.last()?, &callee, vm.realm_id)
            || callee.this_cell.is_some()
            || !callee.with_environments.is_empty()
            || callee
                .dynamic_environments
                .iter()
                .any(|env| !env.borrow().is_empty())
        {
            return None;
        }
        let index = callee.id as usize;
        let (slot, result) = match action {
            #[cfg(feature = "jit")]
            NativeAction::ResumeJit(caller, _) => {
                let (slot, code) =
                    vm.persistent
                        .borrow()
                        .jit
                        .compact_target(*caller, pc, callee.code, index)?;
                let entry = code.entry(index).ok()?;
                let (result, _) = execute(
                    vm,
                    module,
                    &callee,
                    receiver,
                    &call[2..],
                    entry,
                    None,
                    &mut scratch.remaining,
                )?;
                (slot, result)
            }
            #[cfg(feature = "jit")]
            NativeAction::SelectJit => return None,
            #[cfg(feature = "aot")]
            NativeAction::Linked { slot: caller, .. } => {
                let linked = vm.linked.as_ref()?;
                let slot = linked.sites[*caller].compact_slot(pc, callee.code, index)?;
                if linked.counts[slot] < 64 {
                    return None;
                }
                let (result, _) = execute(
                    vm,
                    module,
                    &callee,
                    receiver,
                    &call[2..],
                    linked.entries[slot],
                    None,
                    &mut scratch.remaining,
                )?;
                (slot, result)
            }
        };
        // Eligibility guarantees an immediate Return of the call's
        // destination. Charge it once and forward the value directly.
        *remaining = scratch.remaining.checked_sub(1)?;
        return Some((result, Some(slot)));
    }
    if status != Status::Ok {
        return None;
    }
    let value = host.registers.get(scratch.result as usize)?.clone();
    *remaining = scratch.remaining;
    Some((value, None))
}
