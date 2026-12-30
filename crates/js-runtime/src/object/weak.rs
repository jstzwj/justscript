//! Weak keys compare by identity and have no observable enumeration order.
//! The heap is non-moving. Keep the actual key for GC, and erase its index
//! before reclamation so a reused address cannot find a stale entry.
use crate::value::{Value, ValueData};
use rustc_hash::FxHashMap;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Identity {
    Object(usize),
    Function(usize),
    Generator(usize),
    Symbol(u64),
}

impl Identity {
    fn of(key: &Value) -> Option<Self> {
        Some(match key.data() {
            ValueData::Object(obj) => Self::Object(obj.addr()),
            // Match strict equality even for wrappers sharing a function object.
            ValueData::Function(f) => Self::Function(f.borrow().object.addr()),
            ValueData::Generator(g) => Self::Generator(g.addr()),
            ValueData::Symbol(s) => Self::Symbol(s.id),
            _ => return None,
        })
    }
}

/// Indexed storage for both WeakMap and WeakSet. Callers check whether a
/// symbol is registered in their realm before inserting it.
#[derive(Clone, Debug, Default)]
pub struct WeakEntries<V>(FxHashMap<Identity, (Value, V)>);

impl<V> WeakEntries<V> {
    pub fn insert(&mut self, key: Value, value: V) {
        let identity = Identity::of(&key).expect("invalid weak key");
        self.0.insert(identity, (key, value));
    }

    pub fn get(&self, key: &Value) -> Option<&V> {
        self.0.get(&Identity::of(key)?).map(|(_, value)| value)
    }

    pub fn remove(&mut self, key: &Value) -> bool {
        Identity::of(key).is_some_and(|id| self.0.remove(&id).is_some())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &(Value, V)> {
        self.0.values()
    }

    pub(crate) fn sweep(&mut self, is_dead: &dyn Fn(&Value) -> bool) {
        self.0.retain(|_, (key, _)| !is_dead(key));
        if self.0.capacity() > 64 && self.0.len() < self.0.capacity() / 4 {
            self.0.shrink_to_fit();
        }
    }
}
