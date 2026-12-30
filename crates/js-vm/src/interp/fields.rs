//! Read and write existing data without observable conversions or reentry.
//! The cache holds immutable shape tokens and constant-pool indices only.
//! Computed names never alias an entry for a bytecode constant.
use super::*;
use crate::prototype::Prototype;
use js_runtime::code::CodeId;
use js_runtime::object::ObjectData;

const SIZE: usize = 128;

struct Entry {
    code: CodeId,
    key: u16,
    path: Path,
}

enum Path {
    Own(usize, usize),
    Inherited(Prototype),
}

#[derive(Default)]
pub(super) struct Cache {
    entries: Vec<Option<Entry>>,
}

#[inline]
fn index(shape: usize, key: u16) -> usize {
    ((shape >> 5) ^ (shape >> 13) ^ key as usize) & (SIZE - 1)
}

#[inline]
fn data(d: &PropertyDescriptor) -> Option<Value> {
    match d {
        PropertyDescriptor::Data { value, .. } => Some(value.clone()),
        _ => None,
    }
}

impl Cache {
    fn remember(&mut self, i: usize, code: CodeId, key: u16, path: Path) {
        if !code.is_null() {
            if self.entries.is_empty() {
                self.entries.resize_with(SIZE, || None);
            }
            self.entries[i] = Some(Entry { code, key, path });
        }
    }

    #[inline]
    pub(super) fn named(
        &mut self,
        frame: &CallFrame,
        base: u16,
        key: u16,
        name: &JsString,
    ) -> Option<Value> {
        self.read(frame.code_id(), &frame.registers[base as usize], key, name)
    }

    #[inline(always)]
    pub(super) fn read(
        &mut self,
        code: CodeId,
        receiver: &Value,
        key: u16,
        name: &JsString,
    ) -> Option<Value> {
        let ValueData::Object(obj) = receiver.data() else {
            return None;
        };
        let object = obj.borrow();
        if !object.plain_for_ic() {
            if object.dense_for_ic() && name.as_str() == "length" {
                return data(object.properties.get("length")?);
            }
            return None;
        }
        let shape = object.shape_addr().unwrap_or(0);
        let i = index(shape, key);
        if let Some(Some(entry)) = self.entries.get(i) {
            if code == entry.code && key == entry.key {
                match &entry.path {
                    Path::Own(expected, slot) if *expected == shape => {
                        return data(object.properties.shape_slot(*slot)?);
                    }
                    Path::Inherited(path) => {
                        if let Some(v) = path.read(&object, name.as_str()) {
                            return Some(v);
                        }
                    }
                    _ => (),
                }
            }
        }
        self.learn(&object, shape, i, code, key, name.as_str())
    }

    #[inline(never)]
    fn learn(
        &mut self,
        object: &ObjectData,
        shape: usize,
        i: usize,
        code: CodeId,
        key: u16,
        name: &str,
    ) -> Option<Value> {
        if shape != 0 {
            if let Some(slot) = object.properties.shape_key_slot(name) {
                let v = data(object.properties.shape_slot(slot)?)?;
                self.remember(i, code, key, Path::Own(shape, slot));
                return Some(v);
            }
        } else if let Some(d) = object.properties.get(name) {
            return data(d);
        }
        let (guard, value) = Prototype::learn(object, name)?;
        self.remember(i, code, key, Path::Inherited(guard));
        Some(value)
    }
}

#[inline(always)]
pub(super) fn load(base: &Value, key: &Value) -> Option<Value> {
    let ValueData::Object(obj) = base.data() else {
        return None;
    };
    let object = obj.borrow();
    if object.dense_for_ic() {
        let k = key_as_array_index(key)?;
        let v = object.elements.as_ref()?.get(k)?;
        return (!v.is_array_hole()).then(|| v.clone());
    }
    let ValueData::String(name) = key.data() else {
        return None;
    };
    if !object.plain_for_ic() {
        return None;
    }
    data(object.properties.get(name.as_str())?)
}

#[inline]
pub(super) fn store(base: &Value, key: &Value, value: &Value) -> bool {
    let ValueData::Object(obj) = base.data() else {
        return false;
    };
    // The guard is dropped on both paths before generic [[Set]] can
    // reenter. A mutable GC borrow supplies the generational barrier.
    let mut object = obj.borrow_mut();
    if object.dense_for_ic() {
        let Some(k) = key_as_array_index(key) else {
            return false;
        };
        let Some(dst) = object.elements.as_mut().and_then(|s| s.get_mut(k)) else {
            return false;
        };
        if dst.is_array_hole() {
            return false;
        }
        *dst = value.clone();
        return true;
    }
    let ValueData::String(name) = key.data() else {
        return false;
    };
    if !object.plain_for_ic() {
        return false;
    }
    let Some(PropertyDescriptor::Data { value: dst, attr }) =
        object.properties.get_mut(name.as_str())
    else {
        return false;
    };
    if !attr.writable {
        return false;
    }
    *dst = value.clone();
    true
}

impl CallFrame {
    /// Keep an already converted key across the read and write of a
    /// compound assignment. A miss cannot publish a key or invoke JS.
    pub(super) fn prepare_simple_key(&mut self, id: usize, reg: usize) -> Option<()> {
        let key = &self.registers[reg];
        if self.registers[reg.checked_sub(1)?].is_nullish()
            || !matches!(
                key.data(),
                ValueData::Integer(_) | ValueData::String(_) | ValueData::Symbol(_)
            )
        {
            return None;
        }
        self.save_member_key(id, key.clone());
        Some(())
    }

    pub(super) fn save_member_key(&mut self, id: usize, key: Value) {
        if self.member_keys.len() <= id {
            self.member_keys.resize(id + 1, Value::undefined());
        }
        self.member_keys[id] = key;
    }
}

impl Interpreter {
    pub(super) fn prepare_member_key(
        &mut self,
        modules: &BytecodeGraph<'_>,
        id: usize,
        reg: usize,
    ) -> Result<(), InterpError> {
        let frame = self.top();
        if frame.prepare_simple_key(id, reg).is_some() {
            return Ok(());
        }
        // The null check precedes ToPropertyKey. A conversion may call JS
        // and reallocate the stack, so reacquire the frame after it.
        if frame.registers[reg - 1].is_nullish() {
            return Err(InterpError::Throw(type_error(
                "Cannot read properties of null or undefined (preparing property key)",
            )));
        }
        let key = frame.registers[reg].clone();
        let key = self.to_property_key_value(modules, key)?;
        self.top().save_member_key(id, key);
        Ok(())
    }
}

impl Interpreter {
    // Keep cold receiver checks out of the register dispatch loop.
    #[inline(never)]
    pub(super) fn read_named_miss(
        &mut self,
        modules: &BytecodeGraph<'_>,
        receiver: &Value,
        key: &Value,
    ) -> Result<Value, InterpError> {
        if let ValueData::String(name) = key.data() {
            if let Some(value) = self.named_data(receiver, name.as_str()) {
                return Ok(value);
            }
        }
        self.get_property_value(modules, receiver, key, receiver)
    }

    /// A named read that missed a shape cache can still be a straightforward
    /// data descriptor, e.g. a constructor's prototype or a builtin method.
    /// Re-read every link. An accessor, proxy, virtual property or exotic
    /// indexed name must be handled with its original receiver by ordinary Get.
    pub(super) fn named_data(&self, receiver: &Value, name: &str) -> Option<Value> {
        if name.as_bytes().first().is_some_and(u8::is_ascii_digit)
            || name == "BYTES_PER_ELEMENT"
        {
            return None;
        }
        let mut object = match receiver.data() {
            ValueData::String(text) if name == "length" => {
                return Some(Value::integer(i32::try_from(text.len()).ok()?));
            }
            ValueData::String(_) => self.ctx.realm.borrow().string_proto.clone()?,
            _ => obj_as_object(receiver)?.clone(),
        };
        for _ in 0..4 {
            let parent = {
                let node = object.borrow();
                if node.proxy().is_some()
                    || node.typed_array().is_some()
                    || node.module_namespace_slot().is_some()
                    || node.deferred_module().is_some()
                {
                    return None;
                }
                if let Some(descriptor) = node.properties.get(name) {
                    return data(descriptor);
                }
                obj_as_object(node.proto.as_ref()?)?.clone()
            };
            object = parent;
        }
        None
    }
}

impl Interpreter {
    pub(super) fn object_literal(&self) -> Value {
        Value::object(Gc::new(ObjectData::new().with_proto(self.object_prototype())))
    }

    pub(super) fn append_array_literal(
        &self,
        target: &Value,
        parts: &[js_bytecode::module::ArrayPart],
    ) {
        use js_bytecode::module::ArrayPart;
        let mut stack = Vec::with_capacity(parts.len());
        for part in parts {
            let value = match part {
                ArrayPart::Number(bits) => Value::number(f64::from_bits(*bits)),
                ArrayPart::String(units) => Value::string(js_runtime::value::intern_units(units)),
                ArrayPart::Boolean(b) => Value::boolean(*b),
                ArrayPart::Null => Value::null(),
                ArrayPart::Array(len) => {
                    let start = stack.len() - *len as usize;
                    let value = self.array_literal(&stack[start..]);
                    stack.truncate(start);
                    value
                }
            };
            stack.push(value);
        }
        for value in stack {
            super::object_ops::array_append(target, value);
        }
    }

    pub(super) fn array_literal(&self, items: &[Value]) -> Value {
        self.array_from_elements(items.to_vec())
    }

    pub(super) fn array_from_elements(&self, items: Vec<Value>) -> Value {
        let len = items.len();
        let mut object = ObjectData::new().with_proto(self.array_prototype());
        object.class = "Array";
        object.set_is_exotic_array(true);
        object.elements = Some(items);
        object.insert_string_property(
            "length".into(),
            PropertyDescriptor::data_with(
                Value::integer(len as i32),
                js_runtime::object::Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: false,
                },
            ),
        );
        Value::object(Gc::new(object))
    }
}

/// Define an ordinary *own* data property. Unlike assignment, this cannot
/// invoke an inherited setter. An existing, non-configurable property,
/// conversion, proxy or class element must take the full definition path.
pub(super) fn define_data(base: &Value, key: &Value, value: &Value) -> Option<()> {
    let ValueData::Object(handle) = base.data() else {
        return None;
    };
    let ValueData::String(name) = key.data() else {
        return None;
    };
    let mut object = handle.borrow_mut();
    if !object.plain_for_ic() {
        return None;
    }
    let key = name.as_str();
    if let Some(child) = object.properties.shape_transition_child(key) {
        if object.properties.shape_transition_store(child, value.clone()) {
            return Some(());
        }
    }
    if let Some(PropertyDescriptor::Accessor { attr, .. } | PropertyDescriptor::Data { attr, .. }) =
        object.properties.get(key)
    {
        if !attr.configurable {
            return None;
        }
    }
    object.insert_string_property(key.to_owned(), PropertyDescriptor::data(value.clone()));
    Some(())
}

pub(super) fn plain_store(prototype: &Value, name: &str) -> Option<()> {
    if name == "__proto__" || !name.is_ascii() || js_runtime::object::canonical_array_index(name).is_some() {
        return None;
    }
    let mut current = prototype.clone();
    for _ in 0..6 {
        let ValueData::Object(object) = current.data() else {
            return None;
        };
        let next = {
            let data = object.borrow();
            if !data.plain_for_ic() {
                return None;
            }
            match data.properties.get(name) {
                Some(PropertyDescriptor::Data { attr, .. }) => return attr.writable.then_some(()),
                Some(_) => return None,
                None => match &data.proto {
                    Some(p) if !p.is_null() => p.clone(),
                    _ => return Some(()),
                },
            }
        };
        current = next;
    }
    None
}
