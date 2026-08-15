//! 二进制域数据类型：`TypedArrayKind`（+bytes_per_element/get）、`TypedArrayData`（+元素
//! 存取/clamp）、`ArrayBufferData`、`DataViewData`。阶段 4 从原 object/mod.rs 机械搬出。

use super::*;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TypedArrayKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

impl TypedArrayKind {
    pub fn bytes_per_element(self) -> usize {
        match self {
            TypedArrayKind::Int8 | TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => 1,
            TypedArrayKind::Int16 | TypedArrayKind::Uint16 => 2,
            TypedArrayKind::Int32 | TypedArrayKind::Uint32 | TypedArrayKind::Float32 => 4,
            TypedArrayKind::Float64 | TypedArrayKind::BigInt64 | TypedArrayKind::BigUint64 => 8,
        }
    }

    pub fn class_name(self) -> &'static str {
        match self {
            TypedArrayKind::Int8 => "Int8Array",
            TypedArrayKind::Uint8 => "Uint8Array",
            TypedArrayKind::Uint8Clamped => "Uint8ClampedArray",
            TypedArrayKind::Int16 => "Int16Array",
            TypedArrayKind::Uint16 => "Uint16Array",
            TypedArrayKind::Int32 => "Int32Array",
            TypedArrayKind::Uint32 => "Uint32Array",
            TypedArrayKind::Float32 => "Float32Array",
            TypedArrayKind::Float64 => "Float64Array",
            TypedArrayKind::BigInt64 => "BigInt64Array",
            TypedArrayKind::BigUint64 => "BigUint64Array",
        }
    }

    pub fn is_bigint(self) -> bool {
        matches!(self, TypedArrayKind::BigInt64 | TypedArrayKind::BigUint64)
    }
}

/// Shared bytes behind an ArrayBuffer and every view over it. Detachment is
/// state on the backing store, not on an individual view.
#[derive(Debug, Default)]
pub struct ArrayBufferData {
    pub bytes: Vec<u8>,
    pub detached: bool,
    /// Immutable ArrayBuffers permit reads and view construction but reject
    /// writes; each write algorithm controls the required validation order.
    pub immutable: bool,
    /// SharedArrayBuffer and ArrayBuffer use the same backing-store model;
    /// this bit selects the host-visible buffer kind and its allowed mutation.
    pub shared: bool,
    /// Host allocation failure deferred until after
    /// OrdinaryCreateFromConstructor has observed `newTarget.prototype`.
    /// The partially-created object never escapes the constructor.
    pub pending_allocation_error: bool,
    /// `Some(max)` identifies a resizable ArrayBuffer. Fixed-length buffers
    /// keep this slot absent; the current byte length always comes from
    /// `bytes.len()` so every view observes resize atomically.
    pub max_byte_length: Option<usize>,
}

pub type ArrayBufferStore = Rc<RefCell<ArrayBufferData>>;

/// Non-reflectable DataView slots. An omitted constructor byteLength creates a
/// length-tracking view over a resizable/growable backing store.
#[derive(Clone, Debug)]
pub struct DataViewData {
    pub viewed_buffer: JsObject,
    pub storage: ArrayBufferStore,
    pub byte_offset: usize,
    pub fixed_byte_length: Option<usize>,
}

impl DataViewData {
    pub fn current_byte_length(&self) -> Option<usize> {
        let storage = self.storage.borrow();
        if storage.detached || self.byte_offset > storage.bytes.len() {
            return None;
        }
        let available = storage.bytes.len() - self.byte_offset;
        match self.fixed_byte_length {
            Some(length) if length <= available => Some(length),
            Some(_) => None,
            None => Some(available),
        }
    }
}

/// Non-reflectable TypedArray view slots. The `viewed_buffer` object preserves
/// JavaScript identity for `.buffer`; `storage` is shared with that object's
/// ArrayBuffer internal slot and with sibling views.
#[derive(Clone, Debug)]
pub struct TypedArrayData {
    pub viewed_buffer: JsObject,
    pub storage: ArrayBufferStore,
    pub byte_offset: usize,
    /// `Some(length)` is a fixed-length view. `None` is a length-tracking view
    /// whose length is derived from the backing store on every operation.
    pub fixed_length: Option<usize>,
    pub kind: TypedArrayKind,
}

impl TypedArrayData {
    /// Current element length, or `None` when the buffer is detached or this
    /// view is out of bounds. A fixed-length view can become valid again after
    /// its resizable buffer grows back into range.
    pub fn current_length(&self) -> Option<usize> {
        let storage = self.storage.borrow();
        if storage.detached || self.byte_offset > storage.bytes.len() {
            return None;
        }
        let available = storage.bytes.len() - self.byte_offset;
        match self.fixed_length {
            Some(length) => {
                let required = length.checked_mul(self.kind.bytes_per_element())?;
                (required <= available).then_some(length)
            }
            None => Some(available / self.kind.bytes_per_element()),
        }
    }

    pub fn current_byte_length(&self) -> Option<usize> {
        self.current_length()?
            .checked_mul(self.kind.bytes_per_element())
    }

    fn byte_range(&self, index: usize) -> Option<std::ops::Range<usize>> {
        if index >= self.current_length()? {
            return None;
        }
        let size = self.kind.bytes_per_element();
        let start = self.byte_offset.checked_add(index.checked_mul(size)?)?;
        Some(start..start.checked_add(size)?)
    }

    pub fn get(&self, index: usize) -> Option<Value> {
        let range = self.byte_range(index)?;
        let storage = self.storage.borrow();
        if storage.detached || range.end > storage.bytes.len() {
            return None;
        }
        let b = &storage.bytes[range];
        Some(match self.kind {
            TypedArrayKind::Int8 => Value::integer(i8::from_le_bytes([b[0]]) as i32),
            TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => Value::integer(b[0] as i32),
            TypedArrayKind::Int16 => Value::integer(i16::from_le_bytes([b[0], b[1]]) as i32),
            TypedArrayKind::Uint16 => Value::integer(u16::from_le_bytes([b[0], b[1]]) as i32),
            TypedArrayKind::Int32 => Value::integer(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            TypedArrayKind::Uint32 => {
                Value::number(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64)
            }
            TypedArrayKind::Float32 => {
                Value::number(f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64)
            }
            TypedArrayKind::Float64 => Value::number(f64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ])),
            TypedArrayKind::BigInt64 => Value::bigint(crate::value::JsBigInt(
                i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]).to_string(),
            )),
            TypedArrayKind::BigUint64 => Value::bigint(crate::value::JsBigInt(
                u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]).to_string(),
            )),
        })
    }

    pub fn set_number(&self, index: usize, number: f64) -> bool {
        let Some(range) = self.byte_range(index) else {
            return false;
        };
        let mut storage = self.storage.borrow_mut();
        if storage.detached || storage.immutable || range.end > storage.bytes.len() {
            return false;
        }
        let bytes: Vec<u8> = match self.kind {
            TypedArrayKind::Int8 => vec![(number.trunc() as i128).rem_euclid(1 << 8) as u8],
            TypedArrayKind::Uint8 => vec![(number.trunc() as i128).rem_euclid(1 << 8) as u8],
            TypedArrayKind::Uint8Clamped => vec![clamp_uint8(number)],
            TypedArrayKind::Int16 | TypedArrayKind::Uint16 => {
                ((number.trunc() as i128).rem_euclid(1 << 16) as u16)
                    .to_le_bytes()
                    .to_vec()
            }
            TypedArrayKind::Int32 | TypedArrayKind::Uint32 => {
                ((number.trunc() as i128).rem_euclid(1i128 << 32) as u32)
                    .to_le_bytes()
                    .to_vec()
            }
            TypedArrayKind::Float32 => (number as f32).to_le_bytes().to_vec(),
            TypedArrayKind::Float64 => number.to_le_bytes().to_vec(),
            TypedArrayKind::BigInt64 | TypedArrayKind::BigUint64 => return false,
        };
        storage.bytes[range].copy_from_slice(&bytes);
        true
    }

    pub fn set_bigint(&self, index: usize, value: &crate::value::JsBigInt) -> bool {
        if !self.kind.is_bigint() {
            return false;
        }
        let Some(range) = self.byte_range(index) else {
            return false;
        };
        let mut storage = self.storage.borrow_mut();
        if storage.detached || storage.immutable || range.end > storage.bytes.len() {
            return false;
        }
        storage.bytes[range].copy_from_slice(&value.low_u64().to_le_bytes());
        true
    }
}

fn clamp_uint8(number: f64) -> u8 {
    if number.is_nan() || number <= 0.0 {
        return 0;
    }
    if number >= 255.0 {
        return 255;
    }
    let floor = number.floor();
    let fraction = number - floor;
    if fraction > 0.5 || (fraction == 0.5 && floor as u64 % 2 == 1) {
        (floor as u8) + 1
    } else {
        floor as u8
    }
}
