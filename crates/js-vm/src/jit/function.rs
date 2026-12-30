//! Hot ordinary calls and initialized frame entries share one compiled CFG.
//! Only code, property slot numbers and permanently rooted shape identities
//! survive a call. A miss discards the scratch results and starts at PC 0.
mod forward;
use super::*;
use crate::interp::{eq_strict, key_as_array_index, ordinary_target, typeof_};
use crate::{CallFrame, Interpreter};
use js_codegen::jit::function::{compile_with_feedback, Completed, Host, Kernel, Site};
use js_runtime::code::RealmId;
use js_runtime::object::{JsObject, PropertyDescriptor};
use js_runtime::value::{Cell, JsString, Value, ValueData};

pub(super) enum Tier {
    Cold,
    Rejected,
    Forward(forward::Forward),
    Ready(Box<Optimized>),
}

pub(super) struct Optimized {
    code: Kernel,
    guards: Vec<Guard>,
    failures: u8,
    uses_this: bool,
    nested: bool,
}

#[derive(Default)]
struct Guard {
    // A second layout can be learned after compilation. Identities are
    // equality tokens only. No object, descriptor or slot address is saved.
    layouts: [(usize, usize); 2],
    inherited: Vec<crate::property_ic::Prototype>,
}

impl Function {
    #[inline]
    pub(super) fn hot(&self) -> bool {
        self.stats.native_entries >= 320 && !matches!(self.tier, Tier::Rejected)
    }
}

pub(crate) struct Inputs<'a> {
    pub vm: &'a Interpreter,
    pub frame: &'a CallFrame,
    pub module: &'a BytecodeModule,
    pub realm: RealmId,
    pub this: &'a Value,
    pub args: &'a [Value],
    pub upvalues: &'a [Cell],
    pub direct: bool,
    pub allow_inline: bool,
    pub remaining: u64,
}

struct Write {
    key: JsString,
    value: Value,
}

#[derive(Default)]
struct Stores {
    receiver: Option<JsObject>,
    fields: [Option<Write>; 4],
    count: usize,
}

impl Stores {
    fn stage(&mut self, x: &Value, key: &Value, value: &Value) -> Option<()> {
        let (ValueData::Object(handle), ValueData::String(name)) = (x.data(), key.data()) else {
            return None;
        };
        if let Some(prev) = &self.receiver {
            if !JsObject::ptr_eq(prev, handle) {
                return None;
            }
        } else {
            self.receiver = Some(handle.clone());
        }
        *self.fields.get_mut(self.count)? = Some(Write {
            key: name.clone(),
            value: value.clone(),
        });
        self.count += 1;
        Some(())
    }

    fn commit(&self) -> Option<()> {
        let Some(handle) = &self.receiver else {
            return Some(());
        };
        let obj = handle.borrow();
        if !obj.plain_for_ic() {
            return None;
        }
        let first = self.fields[0].as_ref()?;
        if self.count == 1 {
            if let Some(slot) = obj.properties.shape_key_slot(first.key.as_str()) {
                // A shape slot always has default writable data attributes.
                drop(obj);
                return handle
                    .borrow_mut()
                    .properties
                    .shape_slot_store(slot, first.value.clone())
                    .then_some(());
            }
        }
        if !obj.properties.is_empty() {
            return None;
        }
        let mut fields = [("", &first.value); 4];
        for (i, w) in self.fields.iter().flatten().enumerate() {
            let key = w.key.as_str();
            crate::property_ic::allow_new_field(&obj, key)?;
            fields[i] = (key, &w.value);
        }
        drop(obj);
        handle
            .borrow_mut()
            .properties
            .install_initial_fields(&fields[..self.count])
            .then_some(())
    }
}

struct Invocation<'a, 'b> {
    input: &'a Inputs<'b>,
    guards: &'a mut [Guard],
    stores: Stores,
    captured: Option<(u16, Value)>,
    builtins: u32,
    hits: u64,
    inlines: [usize; 3],
    polymorphic: u64,
    count: usize,
}

fn string(v: &Value) -> Option<&str> {
    match v.data() {
        ValueData::String(s) => Some(s.as_str()),
        _ => None,
    }
}
fn data(d: &PropertyDescriptor) -> Option<Value> {
    match d {
        PropertyDescriptor::Data { value, .. } => Some(value.clone()),
        _ => None,
    }
}

impl Invocation<'_, '_> {
    fn commit(&self) -> Option<()> {
        if let Some((slot, value)) = &self.captured {
            // Strict validation also rejects silent writes to immutable
            // bindings. The normal path will apply the original strictness.
            if self.stores.count != 0 {
                return None;
            }
            self.input
                .upvalues
                .get(*slot as usize)?
                .set_mutable_with_strict(value.clone(), true)
                .ok()
        } else {
            self.stores.commit()
        }
    }

    fn load(&mut self, id: usize, receiver: &Value, key: &Value, named: bool) -> Option<Value> {
        if matches!(receiver.data(), ValueData::String(_))
            && string(key) == Some("charCodeAt")
            && self.stores.count == 0
        {
            let proto = self.input.vm.string_prototype()?;
            let ValueData::Object(handle) = proto.data() else {
                return None;
            };
            let object = handle.borrow();
            return data(object.properties.get("charCodeAt")?);
        }
        let ValueData::Object(obj) = receiver.data() else {
            return None;
        };
        if let Some(pending) = &self.stores.receiver {
            // Every other read may alias through a prototype. Only forward
            // an exact staged own property, validated on commit.
            if !JsObject::ptr_eq(obj, pending) {
                return None;
            }
            let key = string(key)?;
            return self
                .stores
                .fields
                .iter()
                .rev()
                .flatten()
                .find(|w| w.key.as_str() == key)
                .map(|w| w.value.clone());
        }
        let object = obj.borrow();
        if object.dense_for_ic() {
            if string(key) == Some("length") {
                return data(object.properties.get("length")?);
            }
            let v = object.elements.as_ref()?.get(key_as_array_index(key)?)?;
            return (!v.is_array_hole()).then(|| v.clone());
        }
        if !object.plain_for_ic() {
            return None;
        }
        if named {
            let guard = &mut self.guards[id];
            if let Some(shape) = object.shape_addr() {
                if let Some(&(_, slot)) = guard.layouts.iter().find(|&&(s, _)| s == shape) {
                    self.hits += 1;
                    return data(object.properties.shape_slot(slot)?);
                }
            }
            let name = string(key)?;
            if let Some(value) = guard.inherited.iter().find_map(|g| g.read(&object, name)) {
                self.hits += 1;
                return Some(value);
            }
            if let Some(shape) = object.shape_addr() {
                if let Some(slot) = object.properties.shape_key_slot(name) {
                    guard.layouts[1] = guard.layouts[0];
                    guard.layouts[0] = (shape, slot);
                    return data(object.properties.shape_slot(slot)?);
                }
            }
            if object.shape_addr().is_some() || object.properties.is_empty() {
                let (path, value) = crate::property_ic::Prototype::learn(&object, name)?;
                if guard.inherited.len() < guard.layouts.len() {
                    guard.inherited.push(path);
                }
                return Some(value);
            }
        }
        let name = string(key)?;
        if let Some(desc) = object.properties.get(name) {
            return data(desc);
        }
        let ValueData::Object(parent) = object.proto.as_ref()?.data() else {
            return None;
        };
        let proto = parent.borrow();
        if !proto.plain_for_ic() {
            return None;
        }
        data(proto.properties.get(name)?)
    }
}

impl Host for Invocation<'_, '_> {
    fn operation(
        &mut self,
        site: &Site,
        id: usize,
        x: &Value,
        y: &Value,
        z: &Value,
    ) -> Option<Value> {
        use Opcode::*;
        let i = site.ins;
        let module = self.input.module;
        let k = |j| module.constants.get(j);
        match i.op {
            LdaNull => Some(Value::null()),
            LdaTrue | LdaFalse => Some(Value::boolean(i.op == LdaTrue)),
            LdaConst => Some(k(i.b).clone()),
            StaUpvalue => {
                self.captured = Some((i.a, x.clone()));
                Some(Value::undefined())
            }
            LdaUpvalue if self.captured.is_some() => self.captured.as_ref().map(|(_, v)| v.clone()),
            LdaUpvalue if x.is_function() => {
                x.as_function()?.upvalues.get(i.b as usize)?.get().ok()
            }
            LdaUpvalue => self.input.upvalues.get(i.b as usize)?.get().ok(),
            GetGlobal if self.stores.count == 0 => self.input.vm.global_data(string(k(i.b))?),
            GetNamedProp => self.load(id, x, k(i.c), true),
            GetProp => self.load(id, x, y, false),
            SetProp | SetPropStrict | SetNamedProp | SetNamedPropStrict => {
                let key = if matches!(i.op, SetNamedProp | SetNamedPropStrict) {
                    k(i.b)
                } else {
                    y
                };
                self.stores.stage(x, key, z)?;
                Some(Value::undefined())
            }
            StrictEq | Eq => {
                if i.op == Eq {
                    if x.is_nullish() || y.is_nullish() {
                        let other = if x.is_nullish() { y } else { x };
                        return Some(Value::boolean(other.is_nullish() || other.is_html_dda()));
                    }
                    if std::mem::discriminant(x.data()) != std::mem::discriminant(y.data())
                        && !(js_bytecode::fusion::is_number(x) && js_bytecode::fusion::is_number(y))
                    {
                        return None;
                    }
                }
                Some(Value::boolean(eq_strict(x.clone(), y.clone())))
            }
            Typeof => Some(typeof_(x.clone())),
            CallMethod if site.intrinsic && self.stores.count == 0 => {
                let f = x.as_function()?;
                let ValueData::String(text) = y.data() else {
                    return None;
                };
                let ValueData::Integer(index) = z.data() else {
                    return None;
                };
                if f.native != Some(crate::builtins::id::STR_CHAR_CODE_AT)
                    || f.bound_target.is_some()
                    || f.bound_this.is_some()
                    || !f.bound_args.is_empty()
                    || f.object.borrow().proxy().is_some()
                    || f.object
                        .borrow()
                        .function_realm()
                        .is_some_and(|id| *id != self.input.realm)
                {
                    return None;
                }
                self.builtins += 1;
                Some(text.code_units().get(*index as usize).map_or_else(
                    || Value::number(f64::NAN),
                    |v| Value::integer(i32::from(*v)),
                ))
            }
            Call | CallMethod if self.stores.count == 0 => {
                let f = x.as_function()?;
                let index = f.id as usize;
                let second = site.alternate == Some(index);
                if (!second && index != site.target?)
                    || !ordinary_target(self.input.frame, &f, self.input.realm)
                    || (f.this_cell.is_some() && !module.functions[index - 1].is_arrow)
                    || f.dynamic_environments
                        .iter()
                        .any(|env| !env.borrow().is_empty())
                    || !f.with_environments.is_empty()
                    || y.is_function()
                {
                    return None;
                }
                let body = &module.functions[index - 1];
                if !body.is_strict
                    && !body.is_arrow
                    && !y.is_object()
                    && body.code.iter().any(|i| i.op == LdaThis)
                {
                    return None;
                }
                self.inlines[self.count] = index;
                self.count += 1;
                self.polymorphic += u64::from(site.alternate.is_some());
                Some(Value::boolean(second))
            }
            _ => None,
        }
    }
}

impl JitCache {
    pub(crate) fn resident_call(
        &mut self,
        caller: usize,
        pc: u32,
        index: usize,
        input: Inputs<'_>,
        construct: bool,
    ) -> Option<(Completed, u32)> {
        let code = input.frame.code_id();
        let slot = if construct {
            *self.indices.get(&(code, index))?
        } else {
            self.functions[caller].sites.installed(pc, code, index)?
        };
        if !matches!(self.functions[slot].tier, Tier::Ready(_) | Tier::Forward(_)) {
            return None;
        }
        let result = self.optimized_call(slot, input)?;
        if !construct {
            self.functions[caller].sites.stats.hits += 1;
        }
        let stats = &mut self.functions[slot].stats;
        stats.native_entries += 1;
        stats.calls += 1;
        stats.heat += 1;
        stats.resident_calls += 1;
        Some(result)
    }

    pub(crate) fn prepared_constructor(
        &mut self,
        code: CodeId,
        index: usize,
        input: Inputs<'_>,
    ) -> Option<(Completed, u32)> {
        let slot = *self.indices.get(&(code, index))?;
        if !matches!(self.functions[slot].tier, Tier::Ready(_) | Tier::Forward(_)) {
            return None;
        }
        let (done, ticks) = self.optimized_call(slot, input)?;
        let stats = &mut self.functions[slot].stats;
        stats.native_entries += 1;
        stats.calls += 1;
        stats.heat += 1;
        Some((done, ticks))
    }

    pub(crate) fn hot(&self, slot: usize) -> bool {
        self.functions[slot].hot()
    }

    #[cold]
    pub(super) fn promote(f: &mut Function, module: &BytecodeModule) {
        let index = f.stats.function_index;
        if let Some(plan) = forward::Forward::plan(module, &module.functions[index - 1]) {
            f.tier = Tier::Forward(plan);
            return;
        }
        // Numeric leaves already have compact frames and first-tier
        // inlining. Avoid compiling a second body on an occasional VM entry.
        if js_bytecode::fusion::numeric_leaf(module, &module.functions[index - 1]) != 0 {
            f.tier = Tier::Rejected;
            return;
        }
        let started = std::time::Instant::now();
        let result = compile_with_feedback(module, index, |pc| {
            f.sites.inline_targets(pc, f.stats.code_id)
        });
        f.stats.compilation_time += started.elapsed();
        f.tier = match result {
            Ok(Some(code)) => {
                f.stats.function_compilations += 1;
                let body = &module.functions[index - 1];
                let guards = (0..code.size()).map(|_| Guard::default()).collect();
                Tier::Ready(Box::new(Optimized {
                    code,
                    guards,
                    failures: 0,
                    uses_this: body.code.iter().any(|i| i.op == Opcode::LdaThis),
                    nested: body
                        .code
                        .iter()
                        .any(|i| matches!(i.op, Opcode::Call | Opcode::CallMethod)),
                }))
            }
            Ok(None) => Tier::Rejected,
            Err(_) => {
                f.stats.function_compile_failures += 1;
                Tier::Rejected
            }
        };
    }

    pub(crate) fn optimized_call(
        &mut self,
        slot: usize,
        input: Inputs<'_>,
    ) -> Option<(Completed, u32)> {
        let f = &mut self.functions[slot];
        if matches!(f.tier, Tier::Cold) {
            Self::promote(f, input.module)
        }
        if let Tier::Forward(plan) = f.tier {
            return plan.run(self, slot, input);
        }
        let Tier::Ready(tier) = &mut f.tier else {
            return None;
        };
        if tier.code.size() as u64 > input.remaining
            || (tier.nested && !input.allow_inline)
            || (tier.uses_this
                && input.this.is_nullish()
                && !input.module.functions[f.stats.function_index - 1].is_strict)
        {
            return None;
        }
        let mut invocation = Invocation {
            input: &input,
            guards: &mut tier.guards,
            stores: Stores::default(),
            captured: None,
            builtins: 0,
            hits: 0,
            inlines: [0; 3],
            polymorphic: 0,
            count: 0,
        };
        let _scope = js_runtime::gc::heap::NativeScope::enter();
        let result = tier.code.run(&mut invocation, input.this, input.args);
        let Some(done) = result.filter(|_| invocation.commit().is_some()) else {
            f.stats.function_bailouts += 1;
            tier.failures += 1;
            if tier.failures == 8 {
                f.tier = Tier::Rejected
            }
            return None;
        };
        tier.failures = 0;
        let builtin_ticks = invocation.builtins;
        let count = invocation.count;
        let code = f.stats.code_id;
        f.stats.function_entries += 1;
        f.stats.shape_hits += invocation.hits;
        f.stats.frame_elisions += u64::from(input.direct);
        f.stats.function_inlines += count as u64;
        f.stats.polymorphic_inlines += invocation.polymorphic;
        f.sites.stats.hits += count as u64;
        // Resolve by stable identity after compaction. The store retains
        // all functions of a live CodeId together.
        for &index in &invocation.inlines[..count] {
            let target = self.indices[&(code, index)];
            let stats = &mut self.functions[target].stats;
            stats.heat += 1;
            stats.calls += 1;
            stats.optimizations.inlined_calls += 1;
        }
        Some((done, 2 * count as u32 + builtin_ticks))
    }
}

/// A hot loop may contain calls whose bodies cannot be compiled (including
/// native methods). Keep the callee and its effects in the ordinary tier.
#[derive(Default)]
pub(super) struct Arguments {
    pc: u32,
    heat: u16,
    failures: u8,
    code: Option<js_codegen::jit::function::CallInputs>,
}

struct Dense;
impl Host for Dense {
    fn operation(
        &mut self,
        site: &Site,
        _: usize,
        x: &Value,
        y: &Value,
        _: &Value,
    ) -> Option<Value> {
        if site.ins.op != Opcode::GetProp {
            return None;
        }
        let ValueData::Object(o) = x.data() else {
            return None;
        };
        let obj = o.borrow();
        if !obj.dense_for_ic() {
            return None;
        }
        let v = obj.elements.as_ref()?.get(key_as_array_index(y)?)?;
        (!v.is_array_hole()).then(|| v.clone())
    }
}

impl JitCache {
    pub(crate) fn prepare_call(
        &mut self,
        slot: usize,
        frame: &mut CallFrame,
        pc: u32,
        len: u32,
    ) -> Option<()> {
        let f = &mut self.functions[slot];
        let site = match f.arguments.iter().position(|s| s.pc == pc) {
            Some(i) => &mut f.arguments[i],
            None if f.arguments.len() >= 8 => return None,
            None => {
                f.arguments.push(Arguments {
                    pc,
                    ..Default::default()
                });
                f.arguments.last_mut()?
            }
        };
        if site.failures >= 8 {
            return None;
        }
        if site.code.is_none() {
            site.heat += 1;
            if site.heat < 256 {
                return None;
            }
            let module = frame.stored_module()?;
            let body = if frame.func_index == 0 {
                &module.main
            } else {
                &module.functions[frame.func_index - 1]
            };
            let start = std::time::Instant::now();
            let result =
                js_codegen::jit::function::CallInputs::compile(body, pc as usize, len as usize);
            f.stats.compilation_time += start.elapsed();
            let Ok(kernel) = result else {
                f.stats.function_compile_failures += 1;
                site.failures = 8;
                return None;
            };
            f.stats.argument_compilations += 1;
            site.code = Some(kernel);
        }
        let kernel = site.code.as_ref()?;
        let _scope = js_runtime::gc::heap::NativeScope::enter();
        let crate::frame::FrameCodeSource::Stored { module, .. } = &frame.code_source else {
            return None;
        };
        let result = kernel.run(
            &mut Dense,
            |ins| match ins.op {
                Opcode::LdaLocal => frame.locals.get(ins.b as usize)?.get().ok(),
                Opcode::LdaUpvalue => frame.upvalues.get(ins.b as usize)?.get().ok(),
                Opcode::LdaConst => Some(module.constants.get(ins.b).clone()),
                _ => None,
            },
            &mut frame.registers,
        );
        if result.is_some() {
            f.stats.argument_entries += 1;
            site.failures = 0;
        } else {
            f.stats.argument_bailouts += 1;
            site.failures += 1;
            if site.failures == 8 {
                site.code = None;
            }
        }
        result
    }
}
