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

/// Convert before the critical section. A coercion may detach the buffer
/// or re-enter the VM and change the current element.
fn operand(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    value: Value,
) -> Result<u64, InterpError> {
    if kind.is_bigint() {
        return Ok(super::helpers::to_bigint(interp, modules, Some(value), false)?.low_u64());
    }
    let number = atomics_to_number(interp, modules, value)?;
    let word = js_runtime::numeric::number_word(number);
    Ok(u64::from(word) & ((1u64 << (kind.bytes_per_element() * 8)) - 1))
}

fn update(
    access: &AtomicAccess,
    operation: impl FnOnce(u64) -> u64,
) -> Result<NativeResult, InterpError> {
    access
        .data
        .atomic_update(access.index, operation)
        .map(NativeResult::Value)
        .ok_or_else(|| InterpError::Throw(type_error_value("atomic access failed")))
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
    let arg = operand(interp, modules, access.data.kind, argument)?;
    update(&access, |old| match op {
        AtomicsOp::Add => old.wrapping_add(arg),
        AtomicsOp::Sub => old.wrapping_sub(arg),
        AtomicsOp::And => old & arg,
        AtomicsOp::Or => old | arg,
        AtomicsOp::Xor => old ^ arg,
    })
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
        let bigint = super::helpers::to_bigint(interp, modules, Some(argument), false)?;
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
    let arg = operand(
        interp,
        modules,
        access.data.kind,
        args.get(2).cloned().unwrap_or_default(),
    )?;
    update(&access, |_| arg)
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
    let kind = access.data.kind;
    let expected = operand(
        interp,
        modules,
        kind,
        args.get(2).cloned().unwrap_or_default(),
    )?;
    let next = operand(
        interp,
        modules,
        kind,
        args.get(3).cloned().unwrap_or_default(),
    )?;
    update(&access, |old| if old == expected { next } else { old })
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
    // ordinary buffers have no wait queue.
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
    let byte_index = access.data.byte_offset + access.index * access.data.kind.bytes_per_element();
    let woken = access
        .data
        .storage
        .shared()
        .unwrap()
        .notify(byte_index, wake_limit);
    interp.poll_atomic_waiters();
    Ok(NativeResult::Value(Value::number(woken as f64)))
}

pub fn atomics_wait(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    args: Vec<Value>,
    asynchronous: bool,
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
    let expected = operand(
        interp,
        modules,
        data.kind,
        args.get(2).cloned().unwrap_or_default(),
    )?;
    let timeout = atomics_to_number(interp, modules, args.get(3).cloned().unwrap_or_default())?;
    if !asynchronous && !interp.can_block() {
        return Err(InterpError::Throw(type_error_value(
            "Atomics.wait cannot suspend the current agent",
        )));
    }

    let size = data.kind.bytes_per_element();
    let offset = data.byte_offset + access.index * size;
    let result = data
        .storage
        .shared()
        .expect("validated SharedArrayBuffer")
        .enqueue(offset, size, expected, timeout);
    if !asynchronous {
        let status = result.map_or_else(|s| s, |waiter| waiter.wait(|| interp.agent_stopped()));
        return Ok(NativeResult::Value(Value::string(status)));
    }

    let (pending, value) = match result {
        Ok(waiter) => {
            let promise = Value::object(new_promise(interp));
            interp.atomics_register_waiter(waiter, promise.clone());
            (true, promise)
        }
        Err(status) => (false, Value::string(status)),
    };
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.proto = interp.object_prototype();
        data.insert_string_property(
            "async".into(),
            PropertyDescriptor::data(Value::boolean(pending)),
        );
        data.insert_string_property("value".into(), PropertyDescriptor::data(value));
    }
    Ok(NativeResult::Value(Value::object(object)))
}
