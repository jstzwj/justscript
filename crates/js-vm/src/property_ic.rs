//! Polymorphic property caches for compiled code. Each function owns one
//! table keyed by bytecode PC. Entries contain no JS values or GC handles.

use crate::interp::{func_ref, key_as_array_index};
use crate::CallFrame;
use js_bytecode::Opcode;
use js_runtime::object::PropertyDescriptor;
use js_runtime::value::{Value, ValueData};
use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PropertyIcStats {
    pub load_hits: u64,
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
    sites: FxHashMap<u32, Site>,
}

#[derive(Default)]
struct Site {
    dense: bool,
    recent: usize,
    shapes: Vec<OwnSlot>,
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
            if !self.sites.get(&pc).is_some_and(|site| site.dense) {
                self.sites.entry(pc).or_default().dense = true;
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
        let shape = shape?;
        let site = self.sites.entry(pc).or_default();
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
                        // Check both objects on every read. The receiver's
                        // shape only proves absence on the receiver.
                        if ins.op != GetNamedProp {
                            return None;
                        }
                        let ValueData::Object(proto) = object.proto.as_ref()?.data() else {
                            return None;
                        };
                        let parent = proto.borrow();
                        if !parent.plain_for_ic() {
                            return None;
                        }
                        let PropertyDescriptor::Data { value, .. } =
                            parent.properties.get(name.as_str())?
                        else {
                            return None;
                        };
                        return Some(Hit::Uncached(ins.a, value.clone()));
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
        let slot = self.sites.get_mut(&pc)?.lookup(shape, None)?;
        // Both site keys are fixed by the bytecode or matched against the
        // current computed string. Equal slots on the same immutable shape
        // prove this is the same own data property.
        if self.sites.get_mut(&(pc + 3))?.lookup(shape, key)? != slot {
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
        let site = self.sites.get_mut(&(pc + offset))?;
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
