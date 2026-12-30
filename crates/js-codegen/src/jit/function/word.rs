//! Private 64-bit ABI of optimized functions. Numeric words keep the f64
//! bits. A small range of negative NaNs denotes singletons or indices into
//! this invocation's spill array. No heap pointer is truncated or fabricated.
use super::{FIRST, LIMIT};
use js_runtime::value::{Value, ValueData};
use std::mem::MaybeUninit;

pub(super) const UNDEFINED: u64 = 0xfff9_0000_0000_0000;
pub(super) const NULL: u64 = UNDEFINED + 1;
pub(super) const FALSE: u64 = UNDEFINED + 2;
pub(super) const TRUE: u64 = FALSE + 1;
pub(super) const MISS: u64 = TRUE + 1;
const REF: u64 = MISS + 1;
// The host distinguishes a Float64Array load of 1.0 from Integer(1).
// Preserve that distinction when a value is forwarded without arithmetic.
pub(super) const INTEGRAL_DOUBLE: u64 = 0xfffa_0000_0000_0000;

// At most one write per input and per reachable site (no back edges).
// Values are GC handles without drop glue. NativeScope excludes collections
// until a committed result is back in the parent execution context.
const _: () = assert!(!std::mem::needs_drop::<Value>());
pub(super) struct Spills {
    slots: [MaybeUninit<Value>; FIRST + LIMIT],
    len: usize,
}

pub(super) fn primitive(v: &Value) -> Option<u64> {
    Some(match v.data() {
        ValueData::Integer(i) => f64::from(*i).to_bits(),
        ValueData::Number(n) if n.to_bits() < UNDEFINED => {
            let i = *n as i32;
            if f64::from(i).to_bits() == n.to_bits() {
                INTEGRAL_DOUBLE | u64::from(i as u32)
            } else {
                n.to_bits()
            }
        }
        ValueData::Boolean(b) => FALSE + u64::from(*b),
        ValueData::Undefined => UNDEFINED,
        ValueData::Null => NULL,
        _ => return None,
    })
}

impl Spills {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            slots: [const { MaybeUninit::uninit() }; FIRST + LIMIT],
            len: 0,
        }
    }
    #[inline]
    pub(super) fn pack(&mut self, value: &Value) -> u64 {
        if let Some(bits) = primitive(value) {
            return bits;
        }
        let slot = self.len;
        self.slots[slot].write(value.clone());
        self.len += 1;
        REF + slot as u64
    }
    #[inline]
    pub(super) fn unpack(&self, word: u64) -> Value {
        match word {
            UNDEFINED => Value::undefined(),
            NULL => Value::null(),
            TRUE | FALSE => Value::boolean(word == TRUE),
            n if n < UNDEFINED => {
                let x = f64::from_bits(n);
                let i = x as i32;
                if f64::from(i).to_bits() == n {
                    Value::integer(i)
                } else {
                    Value::number(x)
                }
            }
            n if n >> 32 == INTEGRAL_DOUBLE >> 32 => Value::number(f64::from(n as i32)),
            _ => {
                let index = word.wrapping_sub(REF);
                assert!(index < self.len as u64);
                // SAFETY: pack only advances len after initializing the slot.
                unsafe { self.slots[index as usize].assume_init_ref() }.clone()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reserved_nan_payloads_are_never_treated_as_handles() {
        let mut spills = Spills::new();
        for bits in [
            UNDEFINED,
            NULL,
            TRUE,
            FALSE,
            MISS,
            REF,
            REF + 70,
            INTEGRAL_DOUBLE,
            INTEGRAL_DOUBLE + 42,
            u64::MAX,
            0xfff8_0000_0000_0000,
            0x7ff0_0000_0000_0001,
            (-0.0f64).to_bits(),
        ] {
            let word = spills.pack(&Value::number(f64::from_bits(bits)));
            assert!(matches!(spills.unpack(word).data(),ValueData::Number(n) if n.to_bits()==bits));
        }
        for n in [i32::MIN, 0, i32::MAX] {
            let word = spills.pack(&Value::number(f64::from(n)));
            assert!(
                matches!(spills.unpack(word).data(), ValueData::Number(v) if *v == f64::from(n))
            );
            let word = spills.pack(&Value::integer(n));
            assert!(matches!(spills.unpack(word).data(),ValueData::Integer(i) if *i==n));
        }
    }
}
