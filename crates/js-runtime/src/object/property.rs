//! Property descriptors and keys.

use crate::value::Value;

/// A property key: a string or a Symbol. (Numeric keys are normalized to
/// strings at insertion time.)
#[derive(Clone, Debug)]
pub enum PropertyKey {
    String(String),
    Symbol(crate::value::JsSymbol),
}

impl PropertyKey {
    pub fn from_str(s: impl Into<String>) -> PropertyKey {
        PropertyKey::String(s.into())
    }

    /// Compare two property keys with `SameValue` semantics for keys: strings
    /// compare by character value, symbols by their unique identity (`id`).
    /// This is the comparison `CopyDataProperties` uses when matching keys
    /// against the exclusion list.
    pub fn same_key(&self, other: &PropertyKey) -> bool {
        match (self, other) {
            (PropertyKey::String(a), PropertyKey::String(b)) => a == b,
            (PropertyKey::Symbol(a), PropertyKey::Symbol(b)) => a.id == b.id,
            _ => false,
        }
    }

    /// Convert this key into the matching `Value` (a string or symbol value).
    pub fn to_value(&self) -> crate::value::Value {
        match self {
            PropertyKey::String(s) => crate::value::Value::string(s.clone()),
            PropertyKey::Symbol(symbol) => crate::value::Value::symbol(symbol.clone()),
        }
    }
}

/// Property attributes (`[[Writable]]`, `[[Enumerable]]`, `[[Configurable]]`).
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct Attribute {
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

impl Attribute {
    /// Default for ordinary data properties created by assignment.
    pub fn writable() -> Attribute {
        Attribute {
            writable: true,
            enumerable: true,
            configurable: true,
        }
    }

    /// All attributes cleared (frozen / non-configurable + non-enumerable +
    /// non-writable). Used for module-namespace exports and intrinsic
    /// read-only slots.
    pub fn read_only() -> Attribute {
        Attribute {
            writable: false,
            enumerable: false,
            configurable: false,
        }
    }

    /// The default attributes of an accessor property installed without an
    /// explicit descriptor: non-writable is implied (accessors ignore
    /// `[[Writable]]`), enumerable + configurable.
    pub fn accessor_default() -> Attribute {
        Attribute {
            writable: false,
            enumerable: true,
            configurable: true,
        }
    }
}

/// A property descriptor as defined by the spec: either a data property
/// (a [`Value`]) or an accessor (get/set callables).
#[derive(Clone, Debug)]
pub enum PropertyDescriptor {
    Data {
        value: Value,
        attr: Attribute,
    },
    Accessor {
        get: Option<Value>,
        set: Option<Value>,
        attr: Attribute,
    },
}

impl PropertyDescriptor {
    pub fn data(value: Value) -> PropertyDescriptor {
        PropertyDescriptor::Data {
            value,
            attr: Attribute::writable(),
        }
    }

    /// A data property with explicit attributes.
    pub fn data_with(value: Value, attr: Attribute) -> PropertyDescriptor {
        PropertyDescriptor::Data { value, attr }
    }

    /// An accessor property with the default (enumerable, configurable)
    /// attributes when none were supplied by the descriptor.
    pub fn accessor(get: Option<Value>, set: Option<Value>) -> PropertyDescriptor {
        PropertyDescriptor::Accessor {
            get,
            set,
            attr: Attribute::accessor_default(),
        }
    }

    /// True when this is a data descriptor.
    pub fn is_data(&self) -> bool {
        matches!(self, PropertyDescriptor::Data { .. })
    }

    /// True when this is an accessor descriptor.
    pub fn is_accessor(&self) -> bool {
        matches!(self, PropertyDescriptor::Accessor { .. })
    }

    /// Shared attributes (read for both data and accessor descriptors).
    pub fn attr(&self) -> Attribute {
        match self {
            PropertyDescriptor::Data { attr, .. } => *attr,
            PropertyDescriptor::Accessor { attr, .. } => *attr,
        }
    }

    /// `[[Enumerable]]`.
    pub fn enumerable(&self) -> bool {
        self.attr().enumerable
    }

    /// `[[Configurable]]`.
    pub fn configurable(&self) -> bool {
        self.attr().configurable
    }

    /// `[[Writable]]` for data descriptors. Accessor descriptors have no
    /// `[[Writable]]`; this returns `false` for them.
    pub fn writable(&self) -> bool {
        match self {
            PropertyDescriptor::Data { attr, .. } => attr.writable,
            PropertyDescriptor::Accessor { .. } => false,
        }
    }
}
