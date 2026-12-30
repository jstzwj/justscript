//! Polymorphic property caches for compiled code. Each function owns one
//! table keyed by bytecode PC. Entries contain no JS values or GC handles.

use crate::interp::{func_ref, key_as_array_index};
pub(crate) use crate::prototype::Prototype;
use crate::sites::Sites;
use crate::CallFrame;
use js_bytecode::Opcode;
use js_runtime::object::PropertyDescriptor;
use js_runtime::value::{Value, ValueData};
use smallvec::SmallVec;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PropertyIcStats {
    pub load_hits: u64,
    /// Named loads served by a validated prototype path.
    pub prototype_hits: u64,
    pub store_hits: u64,
    /// Subset of load_hits and store_hits served by dense elements.
    pub dense_hits: u64,
    /// Uncached probes, including direct length reads and VM fallbacks.
    pub misses: u64,
    /// Cacheable layouts installed, including the dense array guard.
    pub fills: u64,
}

#[cfg(feature = "aot")]
#[derive(Debug, Default)]
pub struct AotStats {
    pub entries: Vec<u64>,
    pub property_ic: Vec<PropertyIcStats>,
    pub call_ic: Vec<crate::CallIcStats>,
    pub optimizations: Vec<crate::OptimizationStats>,
}

#[derive(Default)]
pub(crate) struct PropertyCache {
    pub stats: PropertyIcStats,
    sites: Sites<Site>,
}

#[derive(Default)]
struct Site {
    dense: bool,
    recent: usize,
    shapes: SmallVec<[OwnSlot; 1]>,
    inherited: Vec<Prototype>,
}

struct OwnSlot {
    // Shapes are immutable and permanently rooted by the runtime shape tree.
    // The address is an identity token only. Never dereference it.
    shape: usize,
    slot: usize,
    // A named instruction's key is fixed by the verified function and PC.
    computed_key: Option<Box<str>>,
}

impl Site {
    // Keep independent prototype paths for receivers with the same
    // shape but different prototype layouts. Never retain a JS value.
    fn learn_prototype(
        &mut self,
        object: &js_runtime::object::ObjectData,
        name: &str,
        dst: u16,
        stats: &mut PropertyIcStats,
    ) -> Option<Hit> {
        let (path, value) = Prototype::learn(object, name)?;
        if self.inherited.len() < MAX_SHAPES {
            self.inherited.push(path);
            stats.fills += 1;
        }
        Some(Hit::Uncached(dst, value))
    }

    // A stable run of one layout within a polymorphic site needs one probe.
    fn lookup(&mut self, shape: usize, key: Option<&str>) -> Option<usize> {
        let matches = |e: &OwnSlot| e.shape == shape && e.computed_key.as_deref() == key;
        if let Some(hit) = self.shapes.get(self.recent).filter(|e| matches(e)) {
            return Some(hit.slot);
        }
        self.recent = self.shapes.iter().position(matches)?;
        Some(self.shapes[self.recent].slot)
    }
}

const MAX_SHAPES: usize = 4;
const MAX_KEY_BYTES: usize = 128;

enum Hit {
    Load(u16, Value),
    Store,
    // An uncached descriptor lookup can still avoid VM reentry.
    Uncached(u16, Value),
}

impl PropertyCache {
    /// Reuse a learned slot or prototype path directly. The key is
    /// fixed at this PC and a miss must not update the destination.
    #[inline]
    pub fn named(&mut self, f: &mut CallFrame, pc: u32, src: usize, dst: usize) -> bool {
        if let (Some(site), ValueData::Object(handle)) =
            (self.sites.get(pc), f.registers[src].data())
        {
            let obj = handle.borrow();
            if obj.plain_for_ic() {
                if let Some(hit) = site.shapes.get(site.recent) {
                    if obj.shape_addr() == Some(hit.shape) {
                        if let Some(PropertyDescriptor::Data { value, .. }) =
                            obj.properties.shape_slot(hit.slot)
                        {
                            let value = value.clone();
                            drop(obj);
                            f.registers[dst] = value;
                            self.stats.load_hits += 1;
                            return true;
                        }
                    }
                }
                if !site.inherited.is_empty() {
                    let Some(module) = f.stored_module() else {
                        return false;
                    };
                    let key = func_ref(module, f.func_index).code[pc as usize].c;
                    if let ValueData::String(name) = module.constants.get(key).data() {
                        if let Some(value) = site
                            .inherited
                            .iter()
                            .find_map(|g| g.read(&obj, name.as_str()))
                        {
                            drop(obj);
                            f.registers[dst] = value;
                            self.stats.load_hits += 1;
                            self.stats.prototype_hits += 1;
                            return true;
                        }
                    }
                }
            }
        }
        self.access(f, pc)
    }

    #[inline]
    pub fn indexed(
        &mut self,
        f: &mut CallFrame,
        pc: u32,
        base: usize,
        index: usize,
        reg: usize,
        store: bool,
    ) -> bool {
        // The compiler also emits SetProp with a literal string key.
        // Match its actual bytes before using a previously learned slot.
        if store {
            if let (ValueData::Object(handle), ValueData::String(key)) =
                (f.registers[base].data(), f.registers[index].data())
            {
                if let Some(site) = self.sites.get(pc) {
                    if let Some(hit) = site.shapes.get(site.recent) {
                        let obj = handle.borrow();
                        if obj.plain_for_ic()
                            && obj.shape_addr() == Some(hit.shape)
                            && hit.computed_key.as_deref() == Some(key.as_str())
                            && matches!(obj.properties.shape_slot(hit.slot), Some(PropertyDescriptor::Data { attr, .. }) if attr.writable)
                        {
                            drop(obj);
                            if handle
                                .borrow_mut()
                                .properties
                                .shape_slot_store(hit.slot, f.registers[reg].clone())
                            {
                                self.stats.store_hits += 1;
                                return true;
                            }
                        }
                    }
                }
            }
        }
        if let (ValueData::Object(handle), ValueData::Integer(i)) =
            (f.registers[base].data(), f.registers[index].data())
        {
            if self.sites.get(pc).is_some_and(|site| site.dense) {
                let obj = handle.borrow();
                let i = *i as usize;
                if obj.dense_for_ic() {
                    if let Some(v) = obj
                        .elements
                        .as_ref()
                        .and_then(|elements| elements.get(i))
                        .filter(|v| !v.is_array_hole())
                    {
                        if store {
                            drop(obj);
                            handle.borrow_mut().elements.as_mut().unwrap()[i] =
                                f.registers[reg].clone();
                            self.stats.store_hits += 1;
                        } else {
                            let value = v.clone();
                            drop(obj);
                            f.registers[reg] = value;
                            self.stats.load_hits += 1;
                        }
                        self.stats.dense_hits += 1;
                        return true;
                    }
                }
            }
        }
        self.access(f, pc)
    }

    pub fn access(&mut self, frame: &mut CallFrame, pc: u32) -> bool {
        match self.probe(frame, pc) {
            Some(Hit::Load(dst, value)) => {
                frame.registers[dst as usize] = value;
                self.stats.load_hits += 1;
            }
            Some(Hit::Store) => self.stats.store_hits += 1,
            Some(Hit::Uncached(dst, value)) => {
                frame.registers[dst as usize] = value;
                self.stats.misses += 1;
            }
            None => {
                self.stats.misses += 1;
                return false;
            }
        }
        true
    }

    // No conversions, JS calls or observable writes on a miss. Drop every
    // borrow before the ABI invokes the ordinary opcode (which can reenter).
    fn probe(&mut self, frame: &CallFrame, pc: u32) -> Option<Hit> {
        use Opcode::*;
        let module = frame.stored_module()?;
        let ins = func_ref(module, frame.func_index).code[pc as usize];
        let regs = &frame.registers;
        let (base, key, store) = match ins.op {
            GetNamedProp => (ins.b, module.constants.get(ins.c), false),
            GetProp => (ins.b, &regs[ins.c as usize], false),
            GetMemberRef => (ins.b, frame.member_keys.get(ins.c as usize)?, false),
            SetNamedProp | SetNamedPropStrict => (ins.a, module.constants.get(ins.b), true),
            SetProp | SetPropStrict => (ins.a, &regs[ins.b as usize], true),
            _ => return None,
        };
        let ValueData::Object(handle) = regs[base as usize].data() else {
            return None;
        };
        let object = handle.borrow();
        if object.is_exotic_array() {
            if !object.dense_for_ic() {
                return None;
            }
            if !store && matches!(key.data(), ValueData::String(s) if s.as_str()=="length") {
                let PropertyDescriptor::Data { value, .. } = object.properties.get("length")?
                else {
                    return None;
                };
                return Some(Hit::Uncached(ins.a, value.clone()));
            }
            let index = key_as_array_index(key)?;
            let element = object.elements.as_ref()?.get(index)?;
            if element.is_array_hole() {
                return None;
            }
            if !self.sites.get(pc).is_some_and(|site| site.dense) {
                self.sites.install(pc).dense = true;
                self.stats.fills += 1;
                return None;
            }
            self.stats.dense_hits += 1;
            if !store {
                return Some(Hit::Load(ins.a, element.clone()));
            }
            drop(object);
            // No callback or allocation can change the checked slot here.
            // Gc::borrow_mut supplies the generational write barrier.
            handle.borrow_mut().elements.as_mut()?[index] = regs[ins.c as usize].clone();
            return Some(Hit::Store);
        }
        if !object.plain_for_ic() {
            return None;
        }
        let ValueData::String(name) = key.data() else {
            return None;
        };
        let shape = object.shape_addr();
        if store && shape.is_none() && object.properties.is_empty() {
            drop(object);
            return transition(handle, name.as_str(), &regs[ins.c as usize]);
        }
        let site = self.sites.install(pc);
        if ins.op == GetNamedProp {
            if let Some(value) = site
                .inherited
                .iter()
                .find_map(|g| g.read(&object, name.as_str()))
            {
                self.stats.prototype_hits += 1;
                return Some(Hit::Load(ins.a, value));
            }
            if shape.is_none() && object.properties.is_empty() {
                return site.learn_prototype(&object, name.as_str(), ins.a, &mut self.stats);
            }
        }
        let shape = shape?;
        let named = matches!(ins.op, GetNamedProp | SetNamedProp | SetNamedPropStrict);
        let computed_key = (!named).then(|| name.as_str());
        let slot = match site.lookup(shape, computed_key) {
            Some(slot) => slot,
            None => {
                // Saturated sites keep the previous guards. Other layouts
                // always take the generic path without growing the table.
                if site.shapes.len() < MAX_SHAPES
                    && !computed_key.is_some_and(|s| s.len() > MAX_KEY_BYTES)
                {
                    let Some(slot) = object.properties.shape_key_slot(name.as_str()) else {
                        if store {
                            drop(object);
                            return transition(handle, name.as_str(), &regs[ins.c as usize]);
                        }
                        if ins.op != GetNamedProp {
                            return None;
                        }
                        return site.learn_prototype(
                            &object,
                            name.as_str(),
                            ins.a,
                            &mut self.stats,
                        );
                    };
                    site.recent = site.shapes.len();
                    site.shapes.push(OwnSlot {
                        shape,
                        slot,
                        computed_key: computed_key.map(Into::into),
                    });
                    self.stats.fills += 1;
                }
                return None;
            }
        };
        let PropertyDescriptor::Data { value, attr } = object.properties.shape_slot(slot)? else {
            return None;
        };
        if !store {
            return Some(Hit::Load(ins.a, value.clone()));
        }
        if !attr.writable {
            return None;
        }
        drop(object);
        handle
            .borrow_mut()
            .properties
            .shape_slot_store(slot, regs[ins.c as usize].clone())
            .then_some(Hit::Store)
    }
}

impl PropertyCache {
    /// A hit at both warmed sites can share one object and shape check.
    /// Do not populate either site or change registers on a guard miss.
    pub fn update(&mut self, frame: &mut CallFrame, pc: u32) -> Option<()> {
        use js_runtime::gc::Gc;
        let module = frame.stored_module()?;
        let code = &func_ref(module, frame.func_index).code[pc as usize..];
        debug_assert!(js_bytecode::fusion::field_update(code));
        let (get, constant, op, store) = (code[0], code[1], code[2], code[3]);
        let regs = &frame.registers;
        let ValueData::Object(handle) = regs[get.b as usize].data() else {
            return None;
        };
        let ValueData::Object(target) = regs[store.a as usize].data() else {
            return None;
        };
        if !Gc::ptr_eq(handle, target) {
            return None;
        }
        let key = if matches!(store.op, Opcode::SetProp | Opcode::SetPropStrict) {
            let ValueData::String(key) = regs[store.b as usize].data() else {
                return None;
            };
            Some(key.as_str())
        } else {
            None
        };
        let object = handle.borrow();
        if !object.plain_for_ic() {
            return None;
        }
        let shape = object.shape_addr()?;
        let slot = self.sites.get_mut(pc)?.lookup(shape, None)?;
        // Both site keys are fixed by the bytecode or matched against the
        // current computed string. Equal slots on the same immutable shape
        // prove this is the same own data property.
        if self.sites.get_mut(pc + 3)?.lookup(shape, key)? != slot {
            return None;
        }
        let PropertyDescriptor::Data { value, attr } = object.properties.shape_slot(slot)? else {
            return None;
        };
        if !attr.writable {
            return None;
        }
        let ValueData::Integer(x) = value.data() else {
            return None;
        };
        let ValueData::Integer(y) = module.constants.get(constant.b).data() else {
            return None;
        };
        let result = if op.op == Opcode::Add {
            x.checked_add(*y)
        } else {
            x.checked_sub(*y)
        }?;
        let rhs = *y;
        drop(object);
        if !handle
            .borrow_mut()
            .properties
            .shape_slot_store(slot, Value::integer(result))
        {
            return None;
        }
        frame.registers[constant.a as usize] = Value::integer(rhs);
        frame.registers[op.a as usize] = Value::integer(result);
        self.stats.load_hits += 1;
        self.stats.store_hits += 1;
        Some(())
    }
}

impl PropertyCache {
    #[inline]
    pub fn element_add(&mut self, frame: &mut CallFrame, pc: u32, indexed: bool) -> Option<()> {
        // Keep the cache keyed by the original property PC in both forms.
        let offset = if indexed { 3 } else { 0 };
        let site = self.sites.get_mut(pc + offset)?;
        let module = frame.stored_module()?;
        let prefix = &func_ref(module, frame.func_index).code[pc as usize..];
        let code = &prefix[offset as usize..];
        debug_assert!(js_bytecode::fusion::element_add(code));
        let (get, add, store) = (code[0], code[1], code[2]);
        let regs = &frame.registers;
        let ValueData::Integer(lhs) = regs[add.b as usize].data() else {
            return None;
        };
        let ValueData::Object(handle) = regs[get.b as usize].data() else {
            return None;
        };
        let object = handle.borrow();
        let dense = get.op == Opcode::GetProp;
        let mut key_writes = None;
        let value = if dense {
            if !site.dense || !object.dense_for_ic() {
                return None;
            }
            let index = if indexed {
                debug_assert!(js_bytecode::fusion::indexed_add(module, prefix));
                let (load, mask, op) = (prefix[0], prefix[1], prefix[2]);
                let key = frame.locals[load.b as usize].get_inline()?;
                let (ValueData::Integer(x), ValueData::Integer(y)) =
                    (key.data(), module.constants.get(mask.b).data())
                else {
                    return None;
                };
                let index = match op.op {
                    Opcode::BitAnd => x & y,
                    Opcode::BitOr => x | y,
                    Opcode::BitXor => x ^ y,
                    _ => unreachable!(),
                };
                key_writes = Some((load.a, index, mask.a, *y));
                index
            } else {
                let ValueData::Integer(index) = regs[get.c as usize].data() else {
                    return None;
                };
                *index
            };
            object
                .elements
                .as_ref()?
                .get(usize::try_from(index).ok()?)?
        } else {
            if !object.plain_for_ic() {
                return None;
            }
            let slot = site.lookup(object.shape_addr()?, None)?;
            let PropertyDescriptor::Data { value, .. } = object.properties.shape_slot(slot)? else {
                return None;
            };
            value
        };
        let ValueData::Integer(value) = value.data() else {
            return None;
        };
        let result = lhs.checked_add(*value)?;
        let value = *value;
        drop(object);
        if !frame.locals[store.a as usize].set_inline_mutable(Value::integer(result)) {
            return None;
        }
        // A guard miss above must leave the original key computation intact.
        if let Some((dst, index, mask, bits)) = key_writes {
            frame.registers[dst as usize] = Value::integer(index);
            frame.registers[mask as usize] = Value::integer(bits);
        }
        frame.registers[get.a as usize] = Value::integer(value);
        frame.registers[add.a as usize] = Value::integer(result);
        self.stats.dense_hits += u64::from(dense);
        self.stats.load_hits += 1;
        Some(())
    }
}

// Reuse only an existing, exact shape transition. A shape proves absence
// on the receiver, never on its prototypes. Recheck a bounded live chain
// before adding a new own data slot. A proxy, setter or frozen property
// delegates to OrdinarySet before any modification.
fn transition(handle: &js_runtime::object::JsObject, key: &str, value: &Value) -> Option<Hit> {
    let object = handle.borrow();
    let child = object.properties.shape_transition_child(key)?;
    allow_new_field(&object, key)?;
    drop(object);
    handle
        .borrow_mut()
        .properties
        .shape_transition_store(child, value.clone())
        .then_some(Hit::Store)
}

pub(crate) fn allow_new_field(object: &js_runtime::object::ObjectData, key: &str) -> Option<()> {
    let mut next = object.proto.clone();
    for _ in 0..4 {
        let Some(proto) = next.take() else { break };
        let ValueData::Object(parent) = proto.data() else {
            return None;
        };
        let parent = parent.borrow();
        if !parent.plain_for_ic() {
            return None;
        }
        match parent.properties.get(key) {
            None => next = parent.proto.clone(),
            Some(PropertyDescriptor::Data { attr, .. }) if attr.writable => break,
            _ => return None,
        }
    }
    next.is_none().then_some(())
}
