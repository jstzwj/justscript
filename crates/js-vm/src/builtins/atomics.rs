//! Atomics 静态方法与共享内存访问辅助（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// ValidateAtomicAccess's typed-array check: the first argument must be an
/// integer-typed array (no float / uint8clamped) with a real backing store.
/// Fails with TypeError otherwise.
pub fn atomics_validate_typed_array(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    typed_array: &Value,
    validate: AtomicValidate,
) -> Result<js_runtime::object::TypedArrayData, InterpError> {
    let _ = interp;
    let _ = modules;
    let data = crate::interp::obj_as_object(typed_array)
        .and_then(|o| o.borrow().typed_array().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value("Atomics operand is not a typed array"))
        })?;
    // Wait-family operations restrict to Int32Array / BigInt64Array
    // (ValidateSharedIntegerTypedArray's waitable=true). Ordinary operations
    // admit every integer view including the bigint families.
    let ok = match validate {
        AtomicValidate::Integer => matches!(
            data.kind,
            js_runtime::object::TypedArrayKind::Int8
                | js_runtime::object::TypedArrayKind::Int16
                | js_runtime::object::TypedArrayKind::Int32
                | js_runtime::object::TypedArrayKind::Uint8
                | js_runtime::object::TypedArrayKind::Uint16
                | js_runtime::object::TypedArrayKind::Uint32
                | js_runtime::object::TypedArrayKind::BigInt64
                | js_runtime::object::TypedArrayKind::BigUint64
        ),
        AtomicValidate::Waitable | AtomicValidate::WaitableShared => matches!(
            data.kind,
            js_runtime::object::TypedArrayKind::Int32
                | js_runtime::object::TypedArrayKind::BigInt64
        ),
    };
    if !ok {
        return Err(InterpError::Throw(type_error_value(
            "Atomics operates only on integer-typed arrays",
        )));
    }
    Ok(data)
}

/// Whether an atomic operation writes to the buffer. Spec
/// ValidateTypedArray(O, order, accessMode) throws a TypeError when accessMode
/// is ~write~ and the backing buffer is immutable — BEFORE any index or value
/// coercion runs. Read-only operations pass ~read~ and skip that check.
#[derive(Clone, Copy, PartialEq)]
pub enum AtomicAccessMode {
    Read,
    Write,
}

/// Whether a wait-family operation restricts the view to Int32Array /
/// BigInt64Array (`ValidateSharedIntegerTypedArray`'s waitable flag) and/or
/// requires a SharedArrayBuffer backing.
#[derive(Clone, Copy, PartialEq)]
pub enum AtomicValidate {
    /// Ordinary integer view: int8/uint8/int16/uint16/int32/uint32 plus the
    /// bigint families (read-modify-write / load / store / exchange).
    Integer,
    /// notify: waitable view type (Int32Array / BigInt64Array) but the backing
    /// buffer may be non-shared (returns 0 after coercion).
    Waitable,
    /// wait / waitAsync: waitable view type AND the backing buffer MUST be a
    /// SharedArrayBuffer (checked before any index/value coercion).
    WaitableShared,
}

/// The outcome of validating an atomic access: the view, the validated index,
/// the length CAPTURED before index coercion (ValidateAtomicAccess reads length
/// first so an index valueOf that resizes the buffer cannot dodge the range
/// check), and whether the backing buffer is a SharedArrayBuffer.
pub struct AtomicAccess {
    data: js_runtime::object::TypedArrayData,
    index: usize,
    length: usize,
    is_shared: bool,
}

/// Validate the receiver of an atomic operation and its index. `waitable` picks
/// the view-type restriction; `require_shared` additionally demands a
/// SharedArrayBuffer backing BEFORE any coercion. The length is captured before
/// ToIndex so a resizable buffer's grow during index coercion still triggers
/// the range error the test expects (ECMA-262 25.4.3.2 ValidateAtomicAccess).
pub fn atomics_access(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    typed_array: Value,
    request_index: Value,
    mode: AtomicAccessMode,
    validate: AtomicValidate,
) -> Result<AtomicAccess, InterpError> {
    let data = atomics_validate_typed_array(interp, modules, &typed_array, validate)?;
    // ValidateTypedArray's ~write~ access mode rejects immutable backing
    // buffers before any observable coercion (ValidateAtomicAccessOnInteger-
    // TypedArray step 3, ECMA-262 25.4.3.4 / 26.11.1.3).
    if mode == AtomicAccessMode::Write && data.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write atomically to an immutable buffer",
        )));
    }
    // WaitAsync/wait require a SharedArrayBuffer backing; this check runs
    // BEFORE index or value coercion (ValidateSharedIntegerTypedArray step 9).
    let is_shared = data.storage.borrow().shared;
    if validate == AtomicValidate::WaitableShared && !is_shared {
        return Err(InterpError::Throw(type_error_value(
            "atomic wait requires a SharedArrayBuffer",
        )));
    }
    // Capture the length first: ValidateAtomicAccess step 1 reads
    // TypedArrayLength BEFORE ToIndex(requestIndex) so an index valueOf that
    // resizes the buffer cannot enlarge the view past the original length.
    let length = data.current_length().ok_or_else(|| {
        InterpError::Throw(crate::builtins::type_error_value(
            "Atomic access on a detached buffer",
        ))
    })?;
    let index = interp.to_index_value(modules, request_index)?;
    if index >= length {
        return Err(InterpError::Throw(range_error_value(
            "index is outside the bounds of the typed array",
        )));
    }
    Ok(AtomicAccess {
        data,
        index,
        length,
        is_shared,
    })
}

/// Coerce a value to a Number (Atomics number-family operands use ToNumber).
pub fn atomics_to_number(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<f64, InterpError> {
    let primitive = interp.to_primitive(modules, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    Ok(match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    })
}

/// ECMA-262 ToInteger (Atomics.notify's count, Atomics.store's return value):
/// observable ToNumber followed by truncation toward zero, with NaN normalized
/// to +0. Symbol → TypeError; a throwing valueOf propagates.
pub fn atomics_to_integer(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<f64, InterpError> {
    let number = atomics_to_number(interp, modules, value)?;
    if number.is_nan() {
        return Ok(0.0);
    }
    Ok(number.trunc())
}

/// Coerce a value to a BigInt and return its 64-bit two's-complement payload.
pub fn atomics_to_bigint_u64(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<u64, InterpError> {
    let primitive = interp.to_primitive(modules, value, crate::interp::ToPrimitiveHint::Number)?;
    let bigint = match primitive.data() {
        ValueData::BigInt(value) => js_runtime::value::bigint_ref(value).clone(),
        ValueData::Boolean(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
        ValueData::Integer(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
        ValueData::Number(value) if value.is_finite() && value.fract() == 0.0 => {
            crate::interp::integer_f64_to_bigint(*value)
        }
        ValueData::String(value) => {
            js_runtime::value::JsBigInt::parse(value.as_str()).ok_or_else(|| {
                InterpError::Throw(error_ctor(
                    &Value::undefined(),
                    &[Value::string("invalid BigInt string")],
                    "SyntaxError",
                ))
            })?
        }
        _ => {
            return Err(InterpError::Throw(type_error_value(
                "value cannot be converted to BigInt",
            )))
        }
    };
    Ok(bigint.low_u64())
}

/// The signed 64-bit payload of a BigInt64 value read from a typed array.
pub fn bigint_value_u64(value: &Value) -> u64 {
    match value.data() {
        ValueData::BigInt(value) => js_runtime::value::bigint_ref(value).low_u64(),
        _ => 0,
    }
}

/// Raw byte pattern of a number-family element as an unsigned integer of the
/// view's element width (used to apply and/or/xor/exchange without signed
/// wrangling — the setter re-interprets via modular reduction).
pub fn number_to_bits(number: f64) -> u64 {
    if number.is_nan() || !number.is_finite() {
        return 0;
    }
    let integer = number.trunc();
    let as_i128 = if integer >= 0.0 {
        (integer as i128).min(i128::MAX)
    } else {
        (integer as i128).max(i128::MIN)
    };
    as_i128 as u64
}

/// Reduce a number to the raw-bit representation of a number-family element of
/// the given kind, mirroring `set_number`'s modular reduction. Two numbers that
/// store to identical bytes must compare equal (NumberToRawBytes in the spec).
pub fn atomics_element_bits(number: f64, kind: js_runtime::object::TypedArrayKind) -> u64 {
    let as_i128 = if number.is_finite() && !number.is_nan() {
        (number.trunc() as i128).clamp(i128::MIN, i128::MAX)
    } else {
        0
    };
    match kind {
        js_runtime::object::TypedArrayKind::Int8 | js_runtime::object::TypedArrayKind::Uint8 => {
            as_i128.rem_euclid(1 << 8) as u64
        }
        js_runtime::object::TypedArrayKind::Uint8Clamped => {
            if number.is_nan() || number <= 0.0 {
                0
            } else if number >= 255.0 {
                255
            } else {
                number.trunc() as u64
            }
        }
        js_runtime::object::TypedArrayKind::Int16 | js_runtime::object::TypedArrayKind::Uint16 => {
            as_i128.rem_euclid(1 << 16) as u64
        }
        js_runtime::object::TypedArrayKind::Int32 | js_runtime::object::TypedArrayKind::Uint32 => {
            as_i128.rem_euclid(1i128 << 32) as u64
        }
        _ => number_to_bits(number),
    }
}

/// Read the current element at `index`, apply a pure function to its bits, and
/// write it back, returning the ORIGINAL value. Handles both number and bigint
/// families. `op` receives the old element as (number | bigint) and must
/// produce the new element in the same family.
pub fn atomics_read_modify_write(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    data: &js_runtime::object::TypedArrayData,
    index: usize,
    argument: Value,
    op: AtomicsOp,
) -> Result<Value, InterpError> {
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic access failed")))?;
    if data.kind.is_bigint() {
        let arg = atomics_to_bigint_u64(interp, modules, argument)?;
        let old_bits = bigint_value_u64(&old);
        let result = match op {
            AtomicsOp::Add => old_bits.wrapping_add(arg),
            AtomicsOp::Sub => old_bits.wrapping_sub(arg),
            AtomicsOp::And => old_bits & arg,
            AtomicsOp::Or => old_bits | arg,
            AtomicsOp::Xor => old_bits ^ arg,
        };
        if !data.set_bigint(index, &js_runtime::value::JsBigInt::from_i64(result as i64)) {
            return Err(InterpError::Throw(type_error_value(
                "atomic store failed (detached or immutable buffer)",
            )));
        }
        return Ok(old);
    }
    let arg = atomics_to_number(interp, modules, argument)?;
    let old_number = match old.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => 0.0,
    };
    let old_bits = atomics_element_bits(old_number, data.kind);
    let arg_bits = atomics_element_bits(arg, data.kind);
    let result = match op {
        AtomicsOp::Add => old_bits.wrapping_add(arg_bits),
        AtomicsOp::Sub => old_bits.wrapping_sub(arg_bits),
        AtomicsOp::And => old_bits & arg_bits,
        AtomicsOp::Or => old_bits | arg_bits,
        AtomicsOp::Xor => old_bits ^ arg_bits,
    };
    // Reinterpret the resulting bits as a floating number of the correct
    // width. The bits are first reduced to the element's modular range so the
    // f64 stays exactly representable (a u64 near 2^64 loses precision when
    // cast to f64, which would corrupt the subsequent modular write).
    let new_number = match data.kind {
        js_runtime::object::TypedArrayKind::Uint8 => (result & 0xff) as f64,
        js_runtime::object::TypedArrayKind::Uint16 => (result & 0xffff) as f64,
        js_runtime::object::TypedArrayKind::Uint32 => (result & 0xffff_ffff) as f64,
        js_runtime::object::TypedArrayKind::Int8 => (result as i8) as f64,
        js_runtime::object::TypedArrayKind::Int16 => (result as i16) as f64,
        js_runtime::object::TypedArrayKind::Int32 => (result as i32) as f64,
        _ => (result as i64) as f64,
    };
    if !data.set_number(index, new_number) {
        return Err(InterpError::Throw(type_error_value(
            "atomic store failed (detached or immutable buffer)",
        )));
    }
    Ok(old)
}

#[derive(Clone, Copy, PartialEq)]
pub enum AtomicsOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
}

/// Shared skeleton for the read-modify-write operators (add/and/or/xor/sub):
/// validate, coerce, atomically update, return the prior element.
pub fn atomics_binary(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    op: AtomicsOp,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Write,
        AtomicValidate::Integer,
    )?;
    let argument = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let old = atomics_read_modify_write(interp, modules, &access.data, access.index, argument, op)?;
    Ok(NativeResult::Value(old))
}

pub fn atomics_add(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::Add)
}

pub fn atomics_sub(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::Sub)
}

pub fn atomics_and(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::And)
}

pub fn atomics_or(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::Or)
}

pub fn atomics_xor(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    atomics_binary(interp, modules, this, &args, AtomicsOp::Xor)
}

pub fn atomics_load(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Read,
        AtomicValidate::Integer,
    )?;
    let value = access
        .data
        .get(access.index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic load failed")))?;
    Ok(NativeResult::Value(value))
}

pub fn atomics_store(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Write,
        AtomicValidate::Integer,
    )?;
    let data = &access.data;
    let index = access.index;
    let argument = args.get(2).cloned().unwrap_or_else(Value::undefined);
    // Atomics.store returns the stored value, so coerce once and reuse it.
    let stored: Value;
    if data.kind.is_bigint() {
        let value = atomics_to_bigint_u64(interp, modules, argument)?;
        let bigint = js_runtime::value::JsBigInt::from_i64(value as i64);
        stored = Value::bigint(bigint.clone());
        if !data.set_bigint(index, &bigint) {
            return Err(InterpError::Throw(type_error_value(
                "atomic store failed (detached or immutable buffer)",
            )));
        }
    } else {
        let integer = atomics_to_integer(interp, modules, argument)?;
        // Atomics.store returns the ToInteger-normalized value: -0 → +0
        // (ECMA-262 25.4.11 step 5: "Return v" where v is ToInteger's result).
        stored = Value::number(if integer == 0.0 { 0.0 } else { integer });
        if !data.set_number(index, integer) {
            return Err(InterpError::Throw(type_error_value(
                "atomic store failed (detached or immutable buffer)",
            )));
        }
    }
    Ok(NativeResult::Value(stored))
}

pub fn atomics_exchange(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Write,
        AtomicValidate::Integer,
    )?;
    let data = &access.data;
    let index = access.index;
    let argument = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic exchange failed")))?;
    let written = if data.kind.is_bigint() {
        let value = atomics_to_bigint_u64(interp, modules, argument)?;
        data.set_bigint(index, &js_runtime::value::JsBigInt::from_i64(value as i64))
    } else {
        let number = atomics_to_number(interp, modules, argument)?;
        data.set_number(index, number)
    };
    if !written {
        return Err(InterpError::Throw(type_error_value(
            "atomic store failed (detached or immutable buffer)",
        )));
    }
    Ok(NativeResult::Value(old))
}

pub fn atomics_compare_exchange(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Write,
        AtomicValidate::Integer,
    )?;
    let data = &access.data;
    let index = access.index;
    let expected = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let replacement = args.get(3).cloned().unwrap_or_else(Value::undefined);
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic compare-exchange failed")))?;
    // Compare in the element's own representation: exact bit equality after
    // reducing both sides to the element's width (NumberToRawBytes). The stored
    // value is already wrapped by set_number; wrap the expected value the same
    // way so e.g. an Int16 element holding 123456789 % 2^16 matches an expected
    // of 123456789.
    let matches = if data.kind.is_bigint() {
        let expected_bits = atomics_to_bigint_u64(interp, modules, expected)?;
        bigint_value_u64(&old) == expected_bits
    } else {
        let expected_number = atomics_to_number(interp, modules, expected)?;
        let old_number = match old.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => 0.0,
        };
        atomics_element_bits(old_number, data.kind)
            == atomics_element_bits(expected_number, data.kind)
    };
    if matches {
        let written = if data.kind.is_bigint() {
            let value = atomics_to_bigint_u64(interp, modules, replacement)?;
            data.set_bigint(index, &js_runtime::value::JsBigInt::from_i64(value as i64))
        } else {
            let number = atomics_to_number(interp, modules, replacement)?;
            data.set_number(index, number)
        };
        if !written {
            return Err(InterpError::Throw(type_error_value(
                "atomic store failed (detached or immutable buffer)",
            )));
        }
    }
    Ok(NativeResult::Value(old))
}

pub fn atomics_is_lock_free(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    _this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    // Atomics.isLockFree(size): ToNumber(size) then ToInt32. Objects coerce
    // through valueOf/toString (corner-cases.js hides values behind a recursive
    // addition that yields the raw number). NaN / -1 / 3.14 all reduce to
    // values outside {1, 2, 4, 8}.
    let number = atomics_to_number(interp, modules, args.first().cloned().unwrap_or_default())?;
    // ToInt32: truncate then wrap mod 2^32.
    let size = number.trunc().rem_euclid(4_294_967_296.0) as i32;
    Ok(NativeResult::Value(Value::boolean(matches!(
        size,
        1 | 2 | 4 | 8
    ))))
}

pub fn atomics_pause(
    _interp: &mut Interpreter,
    _modules: &BytecodeGraph<'_>,
    _this: &Value,
    _args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn atomics_notify(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    // Atomics.notify: ValidateIntegerTypedArray(typedArray, waitable=true)
    // (Int32Array / BigInt64Array only), then ValidateAtomicAccess (length
    // captured before index coercion), then ToInteger(count). A non-shared or
    // immutable backing buffer still performs every coercion but returns 0 —
    // there are no waiters to wake (single agent).
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Read,
        AtomicValidate::Waitable,
    )?;
    // count: undefined → +∞ (wake everything); else ToInteger (Symbol →
    // TypeError, a throwing valueOf propagates). A non-shared backing returns 0
    // WITHOUT waking anyone (ECMA-262 Atomics.notify step 9), but index/count
    // coercion still ran.
    let count_arg = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let c = if matches!(count_arg.data(), ValueData::Undefined) {
        f64::INFINITY
    } else {
        atomics_to_integer(interp, modules, count_arg)?
    };
    if !access.is_shared {
        return Ok(NativeResult::Value(Value::integer(0)));
    }
    // Wake at most `count` waitAsync waiters parked at this (buffer, byte
    // index). The registered promise is fulfilled to "ok"; its reactions (the
    // test's `.then`) drain as microtasks. count ≤ 0 wakes none.
    let wake_limit = if c.is_nan() || c <= 0.0 {
        0
    } else if c.is_infinite() {
        usize::MAX
    } else {
        c as usize
    };
    let storage_ptr = std::rc::Rc::as_ptr(&access.data.storage) as usize;
    let byte_index = access.data.byte_offset + access.index * access.data.kind.bytes_per_element();
    let key = (storage_ptr, byte_index);
    let woken = interp.atomics_take_waiters(key);
    let woken_count = woken.len().min(wake_limit);
    for promise_value in woken.into_iter().take(woken_count) {
        if let ValueData::Object(promise) = promise_value.data() {
            fulfill_promise(interp, promise.clone(), Value::string("ok"));
        }
    }
    Ok(NativeResult::Value(Value::integer(woken_count as i32)))
}

pub fn atomics_wait(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Read,
        AtomicValidate::WaitableShared,
    )?;
    let data = &access.data;
    let index = access.index;
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic wait failed")))?;
    let expected = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let equal = if data.kind.is_bigint() {
        bigint_value_u64(&old) == atomics_to_bigint_u64(interp, modules, expected)?
    } else {
        let expected_number = atomics_to_number(interp, modules, expected)?;
        let old_number = match old.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => 0.0,
        };
        atomics_element_bits(old_number, data.kind)
            == atomics_element_bits(expected_number, data.kind)
    };
    if !equal {
        return Ok(NativeResult::Value(Value::string("not-equal")));
    }
    // The timeout argument is still ToNumber'd (a Symbol or throwing valueOf
    // surfaces here, before the suspension check).
    let timeout = args.get(3).cloned().unwrap_or_else(Value::undefined);
    let _timeout = atomics_to_number(interp, modules, timeout)?;
    // AgentCanSuspend() is false for this single-agent host: a blocking wait
    // throws TypeError (ECMA-262 Atomics.wait step 7).
    return Err(InterpError::Throw(type_error_value(
        "Atomics.wait cannot suspend the current agent",
    )));
}

pub fn atomics_wait_async(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let access = atomics_access(
        interp,
        modules,
        args.first().cloned().unwrap_or_default(),
        args.get(1).cloned().unwrap_or_default(),
        AtomicAccessMode::Read,
        AtomicValidate::WaitableShared,
    )?;
    let data = &access.data;
    let index = access.index;
    let old = data
        .get(index)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic waitAsync failed")))?;
    let expected = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let equal = if data.kind.is_bigint() {
        bigint_value_u64(&old) == atomics_to_bigint_u64(interp, modules, expected)?
    } else {
        let expected_number = atomics_to_number(interp, modules, expected)?;
        let old_number = match old.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => 0.0,
        };
        atomics_element_bits(old_number, data.kind)
            == atomics_element_bits(expected_number, data.kind)
    };
    // The timeout is ToNumber'd (Symbol → TypeError, throwing valueOf
    // propagates) even when the wait is immediately satisfiable.
    let timeout = args.get(3).cloned().unwrap_or_else(Value::undefined);
    let timeout_number = atomics_to_number(interp, modules, timeout)?;
    // DoWait step 6-7: NaN → +∞, else t = max(q, 0). A zero (or sub-zero →
    // clamped-to-zero) timeout with a matching value returns "timed-out"
    // synchronously — `{ async: false, value: "timed-out" }`.
    let t = if timeout_number.is_nan() {
        f64::INFINITY
    } else {
        timeout_number.max(0.0)
    };
    if !equal {
        return Ok(NativeResult::Value(AtomicsWaitAsyncResult::result_object(
            interp,
            modules,
            false,
            "not-equal",
            None,
        )?));
    }
    if t == 0.0 {
        return Ok(NativeResult::Value(AtomicsWaitAsyncResult::result_object(
            interp,
            modules,
            false,
            "timed-out",
            None,
        )?));
    }
    // Value matches and the timeout is positive/infinite: the wait suspends.
    // Register a waiter on this (buffer, byte index) and return
    // `{ async: true, value: <pending promise> }`. A later Atomics.notify
    // fulfills it to "ok"; a finite positive timeout is not modeled (no timer
    // thread), so such tests rely on notify or are skipped.
    let promise = new_promise(interp);
    let storage_ptr = std::rc::Rc::as_ptr(&data.storage) as usize;
    let byte_index = data.byte_offset + index * data.kind.bytes_per_element();
    interp.atomics_register_waiter((storage_ptr, byte_index), Value::object(promise.clone()));
    Ok(NativeResult::Value(AtomicsWaitAsyncResult::result_object(
        interp,
        modules,
        true,
        "", // status unused in async branch; promise already pending
        Some(promise),
    )?))
}

/// `Atomics.waitAsync` result record: `{ async: bool, value: string }`.
/// The async variant wraps a promise — either a pending waiter (registered for a
/// later Atomics.notify) or an already-fulfilled promise. The sync variant
/// returns the object directly.
pub struct AtomicsWaitAsyncResult;

impl AtomicsWaitAsyncResult {
    fn result_object(
        interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        is_async: bool,
        status: &str,
        waiter: Option<js_runtime::object::JsObject>,
    ) -> Result<Value, InterpError> {
        if is_async {
            // The suspended-wait branch supplies a pending promise; the
            // immediately-satisfiable branch (value never equals) uses a fresh
            // fulfilled promise.
            let promise = match waiter {
                Some(p) => p,
                None => {
                    let p = new_promise(interp);
                    p.borrow_mut().promise_slot_mut().unwrap().state =
                        PromiseState::Fulfilled(Value::string(status));
                    p
                }
            };
            let obj = js_runtime::object::ObjectData::new_handle();
            {
                let mut object = obj.borrow_mut();
                object.properties.insert(
                    "async".to_string(),
                    PropertyDescriptor::data(Value::boolean(true)),
                );
                object.properties.insert(
                    "value".to_string(),
                    PropertyDescriptor::data(Value::object(promise.clone())),
                );
            }
            let _ = modules;
            return Ok(Value::object(obj));
        }
        let obj = js_runtime::object::ObjectData::new_handle();
        {
            let mut object = obj.borrow_mut();
            object.properties.insert(
                "async".to_string(),
                PropertyDescriptor::data(Value::boolean(false)),
            );
            object.properties.insert(
                "value".to_string(),
                PropertyDescriptor::data(Value::string(status)),
            );
        }
        Ok(Value::object(obj))
    }
}

// ---- AsyncDisposableStack async disposal -----------------------------------
