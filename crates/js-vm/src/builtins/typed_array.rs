//! TypedArray 构造/原型方法/元素存取（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


pub fn typed_array_kind_from_native(native: u16) -> Option<TypedArrayKind> {
    use id::*;
    Some(match native {
        INT8_ARRAY_CTOR => TypedArrayKind::Int8,
        UINT8_ARRAY_CTOR => TypedArrayKind::Uint8,
        UINT8_CLAMPED_ARRAY_CTOR => TypedArrayKind::Uint8Clamped,
        INT16_ARRAY_CTOR => TypedArrayKind::Int16,
        UINT16_ARRAY_CTOR => TypedArrayKind::Uint16,
        INT32_ARRAY_CTOR => TypedArrayKind::Int32,
        UINT32_ARRAY_CTOR => TypedArrayKind::Uint32,
        FLOAT16_ARRAY_CTOR => TypedArrayKind::Float16,
        FLOAT32_ARRAY_CTOR => TypedArrayKind::Float32,
        FLOAT64_ARRAY_CTOR => TypedArrayKind::Float64,
        BIGINT64_ARRAY_CTOR => TypedArrayKind::BigInt64,
        BIGUINT64_ARRAY_CTOR => TypedArrayKind::BigUint64,
        _ => return None,
    })
}

pub fn typed_array_slot_getter(this: &Value, slot: &str) -> Result<NativeResult, InterpError> {
    let view = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray accessor receiver has no TypedArray internal slots",
            ))
        })?;
    let length = view.current_length();
    let value = match slot {
        "buffer" => Value::object(view.viewed_buffer),
        "length" => Value::number(length.unwrap_or(0) as f64),
        "byteLength" => Value::number(view.current_byte_length().unwrap_or(0) as f64),
        "byteOffset" => Value::number(if length.is_some() {
            view.byte_offset as f64
        } else {
            0.0
        }),
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(value))
}

pub fn validate_typed_array(this: &Value) -> Result<(TypedArrayData, usize), InterpError> {
    let view = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray method called on incompatible receiver",
            ))
        })?;
    let length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("TypedArray is detached or out of bounds"))
    })?;
    Ok((view, length))
}

pub fn typed_array_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let relative = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let index = if relative >= 0.0 {
        relative
    } else {
        length as f64 + relative
    };
    let value = if index < 0.0 || index >= length as f64 {
        Value::undefined()
    } else {
        view.get(index as usize).unwrap_or_else(Value::undefined)
    };
    Ok(NativeResult::Value(value))
}

#[derive(Clone, Copy)]
pub enum TypedArraySearch {
    Includes,
    IndexOf,
    LastIndexOf,
}

pub fn typed_array_search(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: TypedArraySearch,
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    if length == 0 {
        return Ok(NativeResult::Value(match kind {
            TypedArraySearch::Includes => Value::boolean(false),
            TypedArraySearch::IndexOf | TypedArraySearch::LastIndexOf => Value::integer(-1),
        }));
    }
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    let from = match (kind, args.get(1)) {
        (TypedArraySearch::LastIndexOf, None) => length as f64 - 1.0,
        (_, None) => 0.0,
        (_, Some(value)) => to_integer_or_infinity(interp, module, value.clone())?,
    };
    let matches = |value: &Value| match kind {
        TypedArraySearch::Includes => same_value_zero(value, &search),
        TypedArraySearch::IndexOf | TypedArraySearch::LastIndexOf => {
            value_eq_strict(value, &search)
        }
    };
    let found = match kind {
        TypedArraySearch::Includes | TypedArraySearch::IndexOf => {
            if from == f64::INFINITY || from >= length as f64 {
                None
            } else {
                let start = if from == f64::NEG_INFINITY {
                    0
                } else if from < 0.0 {
                    (length as f64 + from).max(0.0) as usize
                } else {
                    from as usize
                };
                (start..length).find(|&index| {
                    let value = view.get(index);
                    match kind {
                        TypedArraySearch::Includes => {
                            matches(&value.unwrap_or_else(Value::undefined))
                        }
                        TypedArraySearch::IndexOf => value.is_some_and(|value| matches(&value)),
                        TypedArraySearch::LastIndexOf => unreachable!(),
                    }
                })
            }
        }
        TypedArraySearch::LastIndexOf => {
            if from == f64::NEG_INFINITY {
                None
            } else {
                let start = if from == f64::INFINITY {
                    length - 1
                } else if from >= 0.0 {
                    (from as usize).min(length - 1)
                } else {
                    let index = length as f64 + from;
                    if index < 0.0 {
                        return Ok(NativeResult::Value(Value::integer(-1)));
                    }
                    index as usize
                };
                (0..=start)
                    .rev()
                    .find(|&index| view.get(index).is_some_and(|value| matches(&value)))
            }
        }
    };
    Ok(NativeResult::Value(match kind {
        TypedArraySearch::Includes => Value::boolean(found.is_some()),
        TypedArraySearch::IndexOf | TypedArraySearch::LastIndexOf => {
            Value::number(found.map_or(-1.0, |index| index as f64))
        }
    }))
}

#[derive(Clone, Copy)]
pub enum TypedArrayCallback {
    Every,
    Some,
    Find,
    FindIndex,
    FindLast,
    FindLastIndex,
    ForEach,
}

pub fn typed_array_callback(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: TypedArrayCallback,
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray callback is not callable",
        )));
    }
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let reverse = matches!(
        kind,
        TypedArrayCallback::FindLast | TypedArrayCallback::FindLastIndex
    );
    for offset in 0..length {
        let index = if reverse { length - 1 - offset } else { offset };
        let value = view.get(index).unwrap_or_else(Value::undefined);
        let selected = interp.call_value(
            module,
            callback.clone(),
            vec![value.clone(), Value::number(index as f64), this.clone()],
            this_arg.clone(),
        )?;
        let truthy = is_truthy(&selected);
        match kind {
            TypedArrayCallback::Every if !truthy => {
                return Ok(NativeResult::Value(Value::boolean(false)))
            }
            TypedArrayCallback::Some if truthy => {
                return Ok(NativeResult::Value(Value::boolean(true)))
            }
            TypedArrayCallback::Find | TypedArrayCallback::FindLast if truthy => {
                return Ok(NativeResult::Value(value))
            }
            TypedArrayCallback::FindIndex | TypedArrayCallback::FindLastIndex if truthy => {
                return Ok(NativeResult::Value(Value::number(index as f64)))
            }
            _ => {}
        }
    }
    Ok(NativeResult::Value(match kind {
        TypedArrayCallback::Every => Value::boolean(true),
        TypedArrayCallback::Some => Value::boolean(false),
        TypedArrayCallback::Find | TypedArrayCallback::FindLast | TypedArrayCallback::ForEach => {
            Value::undefined()
        }
        TypedArrayCallback::FindIndex | TypedArrayCallback::FindLastIndex => Value::integer(-1),
    }))
}

pub fn typed_array_reduce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    reverse: bool,
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray reduce callback is not callable",
        )));
    }
    if length == 0 && args.len() < 2 {
        return Err(InterpError::Throw(type_error_value(
            "reduce of empty TypedArray with no initial value",
        )));
    }
    let mut offset = 0;
    let mut accumulator = if let Some(initial) = args.get(1) {
        initial.clone()
    } else {
        offset = 1;
        let index = if reverse { length - 1 } else { 0 };
        view.get(index).unwrap_or_else(Value::undefined)
    };
    while offset < length {
        let index = if reverse { length - 1 - offset } else { offset };
        let value = view.get(index).unwrap_or_else(Value::undefined);
        accumulator = interp.call_value(
            module,
            callback.clone(),
            vec![
                accumulator,
                value,
                Value::number(index as f64),
                this.clone(),
            ],
            Value::undefined(),
        )?;
        offset += 1;
    }
    Ok(NativeResult::Value(accumulator))
}

pub fn typed_array_fill(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot fill a TypedArray backed by an immutable ArrayBuffer",
        )));
    }
    // TypedArray fill coerces the value before start/end. The converted
    // numeric value is reused for every element.
    let value = coerce_typed_array_element(
        interp,
        module,
        view.kind,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let start = match args.get(1) {
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
        None => 0,
    };
    let end = match args.get(2) {
        Some(value) if !value.is_undefined() => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
        _ => length,
    };
    if view.current_length().is_none() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray became detached or out of bounds",
        )));
    }
    for index in start..end {
        // Integer-indexed [[Set]] silently ignores indices that became invalid
        // after argument coercion for a still-valid length-tracking view.
        let _ = write_typed_array_element(&view, index, &value);
    }
    Ok(NativeResult::Value(this.clone()))
}

pub fn typed_array_map(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray map callback is not callable",
        )));
    }
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let (target, target_view) =
        typed_array_species_create(interp, module, this, view.kind, length)?;
    for index in 0..length {
        let value = view.get(index).unwrap_or_else(Value::undefined);
        let mapped = interp.call_value(
            module,
            callback.clone(),
            vec![value, Value::number(index as f64), this.clone()],
            this_arg.clone(),
        )?;
        store_typed_array_element(interp, module, &target_view, index, mapped)?;
    }
    Ok(NativeResult::Value(target))
}

pub fn typed_array_filter(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray filter callback is not callable",
        )));
    }
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut kept = Vec::new();
    for index in 0..length {
        let value = view.get(index).unwrap_or_else(Value::undefined);
        let selected = interp.call_value(
            module,
            callback.clone(),
            vec![value.clone(), Value::number(index as f64), this.clone()],
            this_arg.clone(),
        )?;
        if is_truthy(&selected) {
            kept.push(value);
        }
    }
    let (target, target_view) =
        typed_array_species_create(interp, module, this, view.kind, kept.len())?;
    for (index, value) in kept.into_iter().enumerate() {
        store_typed_array_element(interp, module, &target_view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

pub fn typed_array_copy_within(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot modify a TypedArray backed by an immutable ArrayBuffer",
        )));
    }
    let target = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?,
        length,
    );
    let start = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.get(1).cloned().unwrap_or_else(Value::undefined),
        )?,
        length,
    );
    let end = match args.get(2) {
        Some(value) if !value.is_undefined() => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
        _ => length,
    };
    // ES2022+ 22.2.3.5 step 10: 参数转换（可经 valueOf detach）之后**无条件**
    // 重查 detach/OOB——count==0 也抛（coerced-values-*-detached 断言的主
    // 语义；旧实现的检查在 count==0 早退之后，no-throw 通过）。
    let current_length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "TypedArray became detached or out of bounds during argument conversion",
        ))
    })?;
    let mut count = end.saturating_sub(start).min(length.saturating_sub(target));
    count = count
        .min(current_length.saturating_sub(start))
        .min(current_length.saturating_sub(target));
    if count == 0 {
        return Ok(NativeResult::Value(this.clone()));
    }

    let element_size = view.kind.bytes_per_element();
    let source = view
        .byte_offset
        .checked_add(start.checked_mul(element_size).ok_or_else(|| {
            InterpError::Internal("TypedArray copyWithin source offset overflowed".into())
        })?)
        .ok_or_else(|| {
            InterpError::Internal("TypedArray copyWithin source offset overflowed".into())
        })?;
    let target = view
        .byte_offset
        .checked_add(target.checked_mul(element_size).ok_or_else(|| {
            InterpError::Internal("TypedArray copyWithin target offset overflowed".into())
        })?)
        .ok_or_else(|| {
            InterpError::Internal("TypedArray copyWithin target offset overflowed".into())
        })?;
    let byte_count = count.checked_mul(element_size).ok_or_else(|| {
        InterpError::Internal("TypedArray copyWithin byte count overflowed".into())
    })?;
    let source_end = source.checked_add(byte_count).ok_or_else(|| {
        InterpError::Internal("TypedArray copyWithin source range overflowed".into())
    })?;
    view.storage
        .borrow_mut()
        .bytes
        .copy_within(source..source_end, target);
    Ok(NativeResult::Value(this.clone()))
}

pub fn typed_array_reverse(this: &Value) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot reverse a TypedArray backed by an immutable ArrayBuffer",
        )));
    }
    let element_size = view.kind.bytes_per_element();
    let mut storage = view.storage.borrow_mut();
    for lower in 0..length / 2 {
        let upper = length - lower - 1;
        let lower = view.byte_offset + lower * element_size;
        let upper = view.byte_offset + upper * element_size;
        for offset in 0..element_size {
            storage.bytes.swap(lower + offset, upper + offset);
        }
    }
    Ok(NativeResult::Value(this.clone()))
}

pub fn typed_array_to_reversed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let target = typed_array_from_values(interp, module, view.kind, length, Vec::new())?;
    let (_, target_view) = validate_typed_array_create(target.clone(), length, true)?;
    for index in 0..length {
        let value = view
            .get(length - index - 1)
            .unwrap_or_else(Value::undefined);
        store_typed_array_element(interp, module, &target_view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

// ============================================================================
// ES2025 Uint8Array base64/hex conversions (uint8array-base64, Stage 4).
//
// The pure decoding helpers mirror the spec's abstract operations one-for-one
// (SkipAsciiWhitespace, DecodeBase64Chunk, FromBase64, FromHex): they never
// invoke user code, so `setFromBase64`/`setFromHex` can decode the whole
// string first and only then decide between writing the decoded prefix and
// surfacing the recorded SyntaxError.
// ============================================================================

pub fn typed_array_sort(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    copying: bool,
) -> Result<NativeResult, InterpError> {
    let compare = args.first().filter(|value| !value.is_undefined()).cloned();
    if let Some(compare) = &compare {
        if !interp.is_callable_value(compare)? {
            return Err(InterpError::Throw(type_error_value(
                "TypedArray sort comparator is not callable",
            )));
        }
    }
    let (view, length) = validate_typed_array(this)?;
    if !copying && view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot sort a TypedArray backed by an immutable ArrayBuffer",
        )));
    }
    let mut values = (0..length)
        .map(|index| view.get(index).unwrap_or_else(Value::undefined))
        .collect::<Vec<_>>();
    values = if let Some(compare) = compare {
        stable_sort_with_compare(interp, module, values, &compare)?
    } else {
        stable_sort_typed_array_default(values)
    };

    if copying {
        let target = typed_array_from_values(interp, module, view.kind, length, Vec::new())?;
        let (_, target_view) = validate_typed_array_create(target.clone(), length, true)?;
        for (index, value) in values.into_iter().enumerate() {
            store_typed_array_element(interp, module, &target_view, index, value)?;
        }
        return Ok(NativeResult::Value(target));
    }
    // SortIndexedProperties snapshots values before invoking the comparator.
    // Writes that no longer denote a valid integer index after a resize are
    // ignored, matching integer-indexed [[Set]] semantics.
    for (index, value) in values.into_iter().enumerate() {
        let _ = write_typed_array_element(&view, index, &value);
    }
    Ok(NativeResult::Value(this.clone()))
}

pub fn stable_sort_typed_array_default(mut values: Vec<Value>) -> Vec<Value> {
    values.sort_by(typed_array_default_order);
    values
}

pub fn typed_array_default_order(left: &Value, right: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (left.data(), right.data()) {
        (ValueData::BigInt(left), ValueData::BigInt(right)) => js_runtime::value::bigint_ref(left).cmp_signed(js_runtime::value::bigint_ref(right)),
        _ => {
            let number = |value: &Value| match value.data() {
                ValueData::Integer(value) => *value as f64,
                ValueData::Number(value) => *value,
                _ => f64::NAN,
            };
            let (left, right) = (number(left), number(right));
            match (left.is_nan(), right.is_nan()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) if left == 0.0 && right == 0.0 => {
                    right.is_sign_negative().cmp(&left.is_sign_negative())
                }
                _ => left.partial_cmp(&right).unwrap_or(Ordering::Equal),
            }
        }
    }
}

pub fn typed_array_with(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let relative = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let actual = if relative >= 0.0 {
        relative
    } else {
        length as f64 + relative
    };
    // Value coercion precedes IsValidIntegerIndex and allocation.
    let replacement = coerce_typed_array_element(
        interp,
        module,
        view.kind,
        args.get(1).cloned().unwrap_or_else(Value::undefined),
    )?;
    if actual < 0.0
        || view
            .current_length()
            .is_none_or(|current| actual as usize >= current)
    {
        return Err(InterpError::Throw(range_error_value(
            "TypedArray index is outside the valid range",
        )));
    }
    let target = typed_array_from_values(interp, module, view.kind, length, Vec::new())?;
    let (_, target_view) = validate_typed_array_create(target.clone(), length, true)?;
    for index in 0..length {
        let value = if index == actual as usize {
            replacement.clone()
        } else {
            view.get(index).unwrap_or_else(Value::undefined)
        };
        store_typed_array_element(interp, module, &target_view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

pub fn typed_array_to_locale_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    locale_string_from_values(interp, module, args, length, |_, index| {
        Ok(view.get(index).unwrap_or_else(Value::undefined))
    })
}

pub fn typed_array_iterator(
    interp: &Interpreter,
    this: &Value,
    kind: CollectionIteratorKind,
) -> Result<NativeResult, InterpError> {
    validate_typed_array(this)?;
    Ok(NativeResult::Value(make_collection_iterator(
        IteratorSource::Indexed(this.clone()),
        kind,
        interp.array_iterator_prototype(),
        "Array Iterator",
    )))
}

pub fn typed_array_join(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_typed_array(this)?;
    let separator = match args.first() {
        None => ",".to_owned(),
        Some(value) if value.is_undefined() => ",".to_owned(),
        Some(value) => crate::interp::to_string_of_primitive(&interp.to_primitive(
            module,
            value.clone(),
            crate::interp::ToPrimitiveHint::String,
        )?)?,
    };
    let mut parts = Vec::with_capacity(length);
    for index in 0..length {
        let value = view.get(index).unwrap_or_else(Value::undefined);
        parts.push(if value.is_nullish() {
            String::new()
        } else {
            crate::interp::to_string_of_primitive(&value)?
        });
    }
    Ok(NativeResult::Value(Value::string(parts.join(&separator))))
}

pub fn typed_array_to_string_tag(this: &Value) -> Result<NativeResult, InterpError> {
    let Some(view) =
        crate::interp::obj_as_object(this).and_then(|object| object.borrow().typed_array().cloned())
    else {
        return Ok(NativeResult::Value(Value::undefined()));
    };
    Ok(NativeResult::Value(Value::string(view.kind.class_name())))
}

pub fn typed_array_subarray(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let view = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray.prototype.subarray called on incompatible receiver",
            ))
        })?;
    let length = view.current_length().unwrap_or(0);
    // ToInteger(begin)/ToInteger(end) run BEFORE the detachedness check (the
    // valueOf may detach the buffer, or the buffer may already be detached —
    // either way the coercions are observable first, then TypedArrayCreate
    // rejects the detached backing store).
    let begin = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?,
        length,
    );
    let end = match args.get(1) {
        Some(value) if !value.is_undefined() => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
        _ => length,
    };
    // NOTE: no explicit detachedness check here — the spec lets
    // TypedArraySpeciesCreate → TypedArrayCreate reject a detached backing
    // store. A custom species constructor may still be invoked with the
    // detached buffer and return a non-TypedArray (or a fresh one), which the
    // algorithm returns as-is.
    let new_length = end.saturating_sub(begin);
    let byte_offset = view
        .byte_offset
        .checked_add(begin.saturating_mul(view.kind.bytes_per_element()))
        .ok_or_else(|| InterpError::Throw(range_error_value("TypedArray offset overflow")))?;
    let buffer = Value::object(view.viewed_buffer.clone());
    let mut constructor_args = vec![buffer.clone(), Value::number(byte_offset as f64)];
    if view.fixed_length.is_some() || args.get(1).is_some_and(|value| !value.is_undefined()) {
        constructor_args.push(array_length_value(new_length));
    }
    let target = if let Some(constructor) = typed_array_species_constructor(interp, module, this)? {
        interp.construct_value(module, constructor.clone(), constructor_args, constructor)?
    } else {
        typed_array_from_buffer(
            interp,
            module,
            view.kind,
            &constructor_args,
            buffer,
            view.viewed_buffer.clone(),
        )?
    };
    let (target, result_view) = validate_typed_array_create(target, 0, false)?;
    if result_view.kind.is_bigint() != view.kind.is_bigint() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray species has a different content type",
        )));
    }
    Ok(NativeResult::Value(target))
}

pub fn typed_array_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let view = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray.prototype.slice called on incompatible receiver",
            ))
        })?;
    let length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("TypedArray is detached or out of bounds"))
    })?;
    let start = match args.first() {
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
        None => 0.0,
    };
    let first = relative_index(start, length);
    let end = match args.get(1) {
        None => length,
        Some(value) if value.is_undefined() => length,
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            length,
        ),
    };
    let count = end.saturating_sub(first);
    let (target, target_view) = typed_array_species_create(interp, module, this, view.kind, count)?;
    if count == 0 {
        return Ok(NativeResult::Value(target));
    }
    let current_length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "source TypedArray became detached or out of bounds",
        ))
    })?;
    let copy_count = end.min(current_length).saturating_sub(first);
    if view.kind == target_view.kind {
        let element_size = view.kind.bytes_per_element();
        let source_start = view
            .byte_offset
            .checked_add(first.saturating_mul(element_size))
            .ok_or_else(|| InterpError::Internal("TypedArray slice source overflowed".into()))?;
        let target_start = target_view.byte_offset;
        let byte_count = copy_count.checked_mul(element_size).ok_or_else(|| {
            InterpError::Internal("TypedArray slice byte count overflowed".into())
        })?;
        // Copy in ascending byte order. When species returns a view over the
        // source buffer, each write is therefore observable by the next read,
        // as required by the byte-copy branch of %TypedArray%.prototype.slice.
        for offset in 0..byte_count {
            let byte = view.storage.borrow().bytes[source_start + offset];
            target_view.storage.borrow_mut().bytes[target_start + offset] = byte;
        }
    } else {
        for offset in 0..copy_count {
            let value = view.get(first + offset).unwrap_or_else(Value::undefined);
            store_typed_array_element(interp, module, &target_view, offset, value)?;
        }
    }
    Ok(NativeResult::Value(target))
}

pub fn typed_array_species_create(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    source: &Value,
    default_kind: TypedArrayKind,
    length: usize,
) -> Result<(Value, TypedArrayData), InterpError> {
    let default_create = |interp: &mut Interpreter| {
        typed_array_from_values(interp, module, default_kind, length, Vec::new())
            .and_then(|target| validate_typed_array_create(target, length, true))
    };
    let Some(constructor) = typed_array_species_constructor(interp, module, source)? else {
        return default_create(interp);
    };
    let target = interp.construct_value(
        module,
        constructor.clone(),
        vec![array_length_value(length)],
        constructor,
    )?;
    let (target, view) = validate_typed_array_create(target, length, true)?;
    if view.kind.is_bigint() != default_kind.is_bigint() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray species has a different content type",
        )));
    }
    Ok((target, view))
}

pub fn typed_array_species_constructor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    source: &Value,
) -> Result<Option<Value>, InterpError> {
    let mut constructor =
        interp.get_property_value(module, source, &Value::string("constructor"), source)?;
    if constructor.is_undefined() {
        return Ok(None);
    }
    if !constructor.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray constructor property is not an object",
        )));
    }
    constructor = interp.get_property_value(
        module,
        &constructor,
        &Value::symbol(js_runtime::value::JsSymbol::species()),
        &constructor,
    )?;
    if constructor.is_null() || constructor.is_undefined() {
        return Ok(None);
    }
    if !constructor
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray species is not a constructor",
        )));
    }
    Ok(Some(constructor))
}

pub fn typed_array_set(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let target = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray.prototype.set called on incompatible receiver",
            ))
        })?;
    if target.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable ArrayBuffer",
        )));
    }
    let offset_number = to_integer_or_infinity(
        interp,
        module,
        args.get(1).cloned().unwrap_or_else(Value::undefined),
    )?;
    if offset_number < 0.0 {
        return Err(InterpError::Throw(range_error_value(
            "TypedArray set offset is outside the valid range",
        )));
    }
    let offset = offset_number as usize;
    // Offset coercion may detach, shrink or grow a resizable buffer. The
    // bounds check uses the witness taken after those side effects.
    let initial_target_length = target
        .current_length()
        .ok_or_else(|| InterpError::Throw(type_error_value("TypedArray is out of bounds")))?;
    let source = args.first().cloned().unwrap_or_else(Value::undefined);
    if source.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray set source cannot be null or undefined",
        )));
    }

    let typed_source = crate::interp::obj_as_object(&source)
        .and_then(|object| object.borrow().typed_array().cloned());
    if let Some(source_view) = typed_source {
        let source_length = source_view.current_length().ok_or_else(|| {
            InterpError::Throw(type_error_value("source TypedArray is out of bounds"))
        })?;
        if source_view.kind.is_bigint() != target.kind.is_bigint() {
            return Err(InterpError::Throw(type_error_value(
                "TypedArray source and target have different numeric domains",
            )));
        }
        if offset
            .checked_add(source_length)
            .is_none_or(|end| end > initial_target_length)
        {
            return Err(InterpError::Throw(range_error_value(
                "TypedArray source does not fit in target",
            )));
        }
        // Snapshot first: overlapping views, including differently-sized views
        // over the same store, must not observe writes from earlier iterations.
        let values = (0..source_length)
            .map(|index| {
                source_view.get(index).ok_or_else(|| {
                    InterpError::Throw(type_error_value("source TypedArray became out of bounds"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (index, value) in values.into_iter().enumerate() {
            let numeric = coerce_typed_array_element(interp, module, target.kind, value)?;
            let _ = write_typed_array_element(&target, offset + index, &numeric);
        }
        return Ok(NativeResult::Value(Value::undefined()));
    }

    let length_value =
        interp.get_property_value(module, &source, &Value::string("length"), &source)?;
    let source_length = interp.to_length_value(module, length_value)?;
    if offset
        .checked_add(source_length)
        .is_none_or(|end| end > initial_target_length)
    {
        return Err(InterpError::Throw(range_error_value(
            "TypedArray source does not fit in target",
        )));
    }
    for index in 0..source_length {
        let value = interp.get_property_value(
            module,
            &source,
            &Value::string(index.to_string()),
            &source,
        )?;
        let numeric = coerce_typed_array_element(interp, module, target.kind, value)?;
        let _ = write_typed_array_element(&target, offset + index, &numeric);
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn validate_typed_array_create(
    target: Value,
    length: usize,
    writable: bool,
) -> Result<(Value, TypedArrayData), InterpError> {
    let view = crate::interp::obj_as_object(&target)
        .and_then(|object| object.borrow().typed_array().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "TypedArray constructor did not return a TypedArray",
            ))
        })?;
    if writable && view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray constructor returned an immutable destination",
        )));
    }
    let actual_length = view
        .current_length()
        .ok_or_else(|| InterpError::Throw(type_error_value("TypedArray is out of bounds")))?;
    if actual_length < length {
        return Err(InterpError::Throw(type_error_value(
            "TypedArray constructor returned an instance that is too small",
        )));
    }
    Ok((target, view))
}

pub fn typed_array_from(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    constructor: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !constructor
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "%TypedArray%.from receiver is not a constructor",
        )));
    }
    let source = args.first().cloned().unwrap_or_else(Value::undefined);
    if source.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "%TypedArray%.from source cannot be null or undefined",
        )));
    }
    let map = args.get(1).filter(|value| !value.is_undefined()).cloned();
    if map.as_ref().is_some_and(|value| !value.is_function()) {
        return Err(InterpError::Throw(type_error_value(
            "%TypedArray%.from mapfn is not callable",
        )));
    }
    let this_arg = args.get(2).cloned().unwrap_or_else(Value::undefined);

    if let Some(values) = interp.iterable_to_list_if_present(module, source.clone())? {
        let target = interp.construct_value(
            module,
            constructor.clone(),
            vec![Value::number(values.len() as f64)],
            constructor.clone(),
        )?;
        let (target, view) = validate_typed_array_create(target, values.len(), true)?;
        for (index, value) in values.into_iter().enumerate() {
            let value = if let Some(map) = &map {
                interp.call_value(
                    module,
                    map.clone(),
                    vec![value, Value::number(index as f64)],
                    this_arg.clone(),
                )?
            } else {
                value
            };
            set_typed_array_element(interp, module, &view, index, value)?;
        }
        return Ok(NativeResult::Value(target));
    }

    let length_value =
        interp.get_property_value(module, &source, &Value::string("length"), &source)?;
    let length = interp.to_length_value(module, length_value)?;
    let target = interp.construct_value(
        module,
        constructor.clone(),
        vec![Value::number(length as f64)],
        constructor.clone(),
    )?;
    let (target, view) = validate_typed_array_create(target, length, true)?;
    for index in 0..length {
        let value = interp.get_property_value(
            module,
            &source,
            &Value::string(index.to_string()),
            &source,
        )?;
        let value = if let Some(map) = &map {
            interp.call_value(
                module,
                map.clone(),
                vec![value, Value::number(index as f64)],
                this_arg.clone(),
            )?
        } else {
            value
        };
        set_typed_array_element(interp, module, &view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

pub fn typed_array_of(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    constructor: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !constructor
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "%TypedArray%.of receiver is not a constructor",
        )));
    }
    let target = interp.construct_value(
        module,
        constructor.clone(),
        vec![Value::number(args.len() as f64)],
        constructor.clone(),
    )?;
    typed_array_of_finish(interp, module, target, args)
}

pub fn typed_array_of_finish(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (target, view) = validate_typed_array_create(target, args.len(), true)?;
    for (index, value) in args.iter().cloned().enumerate() {
        set_typed_array_element(interp, module, &view, index, value)?;
    }
    Ok(NativeResult::Value(target))
}

pub fn coerce_typed_array_element(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    value: Value,
) -> Result<Value, InterpError> {
    if kind.is_bigint() {
        let primitive =
            interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
        let bigint = match primitive.data() {
            ValueData::BigInt(value) => js_runtime::value::bigint_ref(value).clone(),
            ValueData::Boolean(value) => js_runtime::value::JsBigInt::from_i64(i64::from(*value)),
            ValueData::String(value) => js_runtime::value::JsBigInt::parse(value.as_str())
                .ok_or_else(|| {
                    InterpError::Throw(error_ctor(
                        &Value::undefined(),
                        &[Value::string("invalid BigInt string")],
                        "SyntaxError",
                    ))
                })?,
            _ => {
                return Err(InterpError::Throw(type_error_value(
                    "value cannot be converted to BigInt",
                )))
            }
        };
        return Ok(Value::bigint(bigint));
    }
    let numeric = interp.to_numeric(module, value)?;
    match numeric.data() {
        ValueData::Integer(_) | ValueData::Number(_) => Ok(numeric),
        ValueData::BigInt(_) => Err(InterpError::Throw(type_error_value(
            "cannot store BigInt in a numeric TypedArray",
        ))),
        _ => unreachable!("ToNumeric returns Number or BigInt"),
    }
}

pub fn write_typed_array_element(
    view: &TypedArrayData,
    index: usize,
    numeric: &Value,
) -> bool {
    if view.storage.borrow().immutable {
        return false;
    }
    match numeric.data() {
        ValueData::BigInt(bigint) => view.set_bigint(index, bigint),
        ValueData::Integer(number) => view.set_number(index, *number as f64),
        ValueData::Number(number) => view.set_number(index, *number),
        _ => false,
    }
}

pub fn store_typed_array_element(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    view: &TypedArrayData,
    index: usize,
    value: Value,
) -> Result<(), InterpError> {
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable ArrayBuffer",
        )));
    }
    let numeric = coerce_typed_array_element(interp, module, view.kind, value)?;
    let stored = write_typed_array_element(view, index, &numeric);
    if stored {
        Ok(())
    } else {
        Err(InterpError::Throw(type_error_value(
            "TypedArray is detached or out of bounds",
        )))
    }
}

/// Integer-indexed exotic `Set` used by `%TypedArray%.from/of`. Conversion is
/// still observable, but an index invalidated by a resize is a successful
/// no-op rather than an abrupt completion.
pub fn set_typed_array_element(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    view: &TypedArrayData,
    index: usize,
    value: Value,
) -> Result<(), InterpError> {
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable ArrayBuffer",
        )));
    }
    let numeric = coerce_typed_array_element(interp, module, view.kind, value)?;
    let _ = write_typed_array_element(view, index, &numeric);
    Ok(())
}

pub fn typed_array_object(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    args: &[Value],
) -> Result<Value, InterpError> {
    let first = args.first().cloned().unwrap_or_else(Value::undefined);
    if let Some(buffer_object) = crate::interp::obj_as_object(&first)
        .filter(|object| object.borrow().array_buffer().is_some())
        .cloned()
    {
        return typed_array_from_buffer(interp, module, kind, args, first, buffer_object);
    }
    if first.is_object() {
        return typed_array_from_object(interp, module, kind, first);
    }
    typed_array_from_length(interp, module, kind, first)
}

pub fn typed_array_from_buffer(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    args: &[Value],
    buffer: Value,
    buffer_object: JsObject,
) -> Result<Value, InterpError> {
    let bpe = kind.bytes_per_element();
    let storage = buffer_object
        .borrow()
        .array_buffer()
        .cloned()
        .unwrap();
    let byte_offset = interp.to_index_value(
        module,
        args.get(1).cloned().unwrap_or_else(Value::undefined),
    )?;
    if byte_offset % bpe != 0 {
        return Err(InterpError::Throw(range_error_value(
            "TypedArray byteOffset is not aligned",
        )));
    }
    // InitializeTypedArrayFromArrayBuffer converts both arguments before it
    // reads the buffer state. Either conversion can resize or detach it.
    let explicit_length = args
        .get(2)
        .filter(|value| !value.is_undefined())
        .map(|value| interp.to_index_value(module, value.clone()))
        .transpose()?;
    if storage.borrow().detached {
        return Err(InterpError::Throw(type_error_value(
            "cannot create a TypedArray over a detached ArrayBuffer",
        )));
    }
    let fixed_length = if let Some(length) = explicit_length {
        let required = length
            .checked_mul(bpe)
            .and_then(|bytes| byte_offset.checked_add(bytes))
            .ok_or_else(|| InterpError::Throw(range_error_value("TypedArray view is too large")))?;
        if required > storage.borrow().bytes.len() {
            return Err(InterpError::Throw(range_error_value(
                "TypedArray view is outside the ArrayBuffer",
            )));
        }
        Some(length)
    } else {
        let data = storage.borrow();
        if byte_offset > data.bytes.len() {
            return Err(InterpError::Throw(range_error_value(
                "TypedArray byteOffset is outside the ArrayBuffer",
            )));
        }
        if data.max_byte_length.is_some() {
            None
        } else {
            if (data.bytes.len() - byte_offset) % bpe != 0 {
                return Err(InterpError::Throw(range_error_value(
                    "ArrayBuffer byte length is not aligned for this TypedArray",
                )));
            }
            Some((data.bytes.len() - byte_offset) / bpe)
        }
    };
    finish_typed_array_object(
        interp,
        module,
        kind,
        buffer,
        storage,
        byte_offset,
        fixed_length,
        Vec::new(),
    )
}

pub fn typed_array_from_object(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    source: Value,
) -> Result<Value, InterpError> {
    let bpe = kind.bytes_per_element();
    let values = match interp.iterable_to_list_if_present(module, source.clone())? {
        Some(values) => values,
        None => {
            let length_value =
                interp.get_property_value(module, &source, &Value::string("length"), &source)?;
            let length = interp.to_length_value(module, length_value)?;
            if length
                .checked_mul(bpe)
                .is_none_or(|bytes| bytes > MAX_ARRAY_BUFFER_BYTES)
            {
                return Err(InterpError::Throw(range_error_value(
                    "TypedArray allocation exceeds the host limit",
                )));
            }
            let mut values = Vec::with_capacity(length);
            for index in 0..length {
                values.push(interp.get_property_value(
                    module,
                    &source,
                    &Value::string(index.to_string()),
                    &source,
                )?);
            }
            values
        }
    };
    let length = values.len();
    typed_array_from_values(interp, module, kind, length, values)
}

pub fn typed_array_from_length(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    value: Value,
) -> Result<Value, InterpError> {
    let length = if value.is_undefined() {
        0
    } else {
        interp.to_index_value(module, value)?
    };
    typed_array_from_values(interp, module, kind, length, Vec::new())
}

pub fn typed_array_from_values(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    length: usize,
    values: Vec<Value>,
) -> Result<Value, InterpError> {
    let byte_length = length
        .checked_mul(kind.bytes_per_element())
        .ok_or_else(|| InterpError::Throw(range_error_value("TypedArray length is too large")))?;
    let (buffer, storage) = array_buffer_object(
        byte_length,
        None,
        interp.array_buffer_prototype(),
        false,
        false,
    )?;
    finish_typed_array_object(
        interp,
        module,
        kind,
        buffer,
        storage,
        0,
        Some(length),
        values,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn finish_typed_array_object(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: TypedArrayKind,
    buffer: Value,
    storage: js_runtime::object::ArrayBufferStore,
    byte_offset: usize,
    fixed_length: Option<usize>,
    initial_values: Vec<Value>,
) -> Result<Value, InterpError> {
    let object = js_runtime::object::ObjectData::new_handle();
    let view = TypedArrayData {
        viewed_buffer: crate::interp::obj_as_object(&buffer)
            .expect("fresh ArrayBuffer is an object")
            .clone(),
        storage,
        byte_offset,
        fixed_length,
        kind,
    };
    {
        let mut data = object.borrow_mut();
        data.class = kind.class_name();
        data.proto = interp.typed_array_instance_prototype(kind);
        data.set_typed_array(Some(view.clone()));
    }
    if !initial_values.is_empty() {
        for (index, value) in initial_values.into_iter().enumerate() {
            store_typed_array_element(interp, module, &view, index, value)?;
        }
    }
    Ok(Value::object(object))
}

/// CreateBytesModule takes ownership of the original file bytes. Neither
/// constructor lookup nor element-by-element numeric conversion is observable.
pub fn immutable_bytes_view(
    realm: &js_runtime::Realm,
    bytes: Vec<u8>,
) -> Result<Value, String> {
    if bytes.len() > MAX_ARRAY_BUFFER_BYTES {
        return Err("bytes module exceeds the ArrayBuffer host limit".into());
    }
    let proto = realm.array_buffer_proto.clone().map(Value::object);
    let (buffer, storage) = array_buffer_object(0, None, proto, false, false)
        .map_err(|_| "cannot allocate a bytes module buffer".to_string())?;
    let len = bytes.len();
    {
        let mut data = storage.borrow_mut();
        data.bytes = bytes;
        data.immutable = true;
    }
    let kind = TypedArrayKind::Uint8;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = kind.class_name();
        data.proto = realm.typed_array_protos.get(kind.class_name()).cloned().map(Value::object);
        data.set_typed_array(Some(TypedArrayData {
            viewed_buffer: crate::interp::obj_as_object(&buffer).unwrap().clone(),
            storage,
            byte_offset: 0,
            fixed_length: Some(len),
            kind,
        }));
    }
    Ok(Value::object(object))
}
