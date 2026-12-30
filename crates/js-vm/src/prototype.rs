//! A named read can skip negative lookups on the receiver and on one
//! intermediate prototype. Follow the live links every time. Neither a
//! prototype, a method nor a pointer to a descriptor survives the probe.
use js_runtime::object::{JsObject, ObjectData, PropertyDescriptor};
use js_runtime::value::{Value, ValueData};

pub(crate) struct Prototype {
    receiver: usize,
    middle: Option<usize>,
    // A dictionary holder has no stable slot. Look up its descriptor by
    // name on every hit, even if a previous call saw the same object.
    holder: Option<(usize, usize)>,
}

fn parent(o: &ObjectData) -> Option<&JsObject> {
    match o.proto.as_ref()?.data() {
        ValueData::Object(p) => Some(p),
        _ => None,
    }
}

fn layout(o: &ObjectData) -> Option<usize> {
    // Zero denotes a checked empty property table, never a shape address.
    o.shape_addr()
        .or_else(|| o.properties.is_empty().then_some(0))
}

fn data(desc: &PropertyDescriptor) -> Option<Value> {
    match desc {
        PropertyDescriptor::Data { value, .. } => Some(value.clone()),
        _ => None,
    }
}

impl Prototype {
    /// Caller checked an ordinary receiver. The site belongs to a fixed
    /// key in one immutable bytecode function.
    #[inline]
    pub(crate) fn read(&self, o: &ObjectData, key: &str) -> Option<Value> {
        if layout(o)? != self.receiver {
            return None;
        }
        let first = parent(o)?.borrow();
        if let Some(expected) = self.middle {
            if !first.plain_for_ic() || layout(&first)? != expected {
                return None;
            }
            self.load(&parent(&first)?.borrow(), key)
        } else {
            self.load(&first, key)
        }
    }

    fn load(&self, holder: &ObjectData, key: &str) -> Option<Value> {
        if !holder.plain_for_ic() {
            return None;
        }
        match self.holder {
            Some((shape, slot)) if holder.shape_addr() == Some(shape) => {
                data(holder.properties.shape_slot(slot)?)
            }
            Some(_) => None,
            None => data(holder.properties.get(key)?),
        }
    }

    /// Only called after proving absence on the receiver. If a descriptor
    /// exists but is an accessor, do not search behind it.
    pub(crate) fn learn(o: &ObjectData, key: &str) -> Option<(Self, Value)> {
        let mut guard = Self {
            receiver: layout(o)?,
            middle: None,
            holder: None,
        };
        let first = parent(o)?.borrow();
        if !first.plain_for_ic() {
            return None;
        }
        let second;
        let holder = if first.properties.contains_key(key) {
            &*first
        } else {
            guard.middle = Some(layout(&first)?);
            second = parent(&first)?.borrow();
            if !second.plain_for_ic() {
                return None;
            }
            &*second
        };
        let value = if let Some(shape) = holder.shape_addr() {
            let slot = holder.properties.shape_key_slot(key)?;
            guard.holder = Some((shape, slot));
            data(holder.properties.shape_slot(slot)?)?
        } else {
            data(holder.properties.get(key)?)?
        };
        Some((guard, value))
    }
}
