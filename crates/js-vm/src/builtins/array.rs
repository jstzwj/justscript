//! Array 原型方法/静态/fromAsync 入口/species（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;
mod dense;


pub fn array_to_locale_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (array, length) = array_like_object_and_length(interp, module, this)?;
    locale_string_from_values(interp, module, args, length, |vm, i| {
        vm.get_property_value(module, &array, &array_index_value(i), &array)
    })
}

pub fn locale_string_from_values(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    length: usize,
    mut read: impl FnMut(&mut Interpreter, usize) -> Result<Value, InterpError>,
) -> Result<NativeResult, InterpError> {
    // ECMA-402 passes exactly two arguments, including absent values.
    // Get each element only after converting the preceding element.
    let locales = args.first().cloned().unwrap_or_else(Value::undefined);
    let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut units = Vec::new();
    let key = Value::string("toLocaleString");
    for index in 0..length {
        if index > 0 {
            units.push(b',' as u16);
        }
        let value = read(interp, index)?;
        if value.is_nullish() {
            continue;
        }
        let method = interp.get_property_value(module, &value, &key, &value)?;
        let result = interp.call_value(module, method, vec![locales.clone(), options.clone()], value)?;
        units.extend_from_slice(string_value(interp, module, result)?.code_units());
    }
    Ok(NativeResult::Value(Value::string(JsString::from_code_units(units))))
}

pub fn array_from(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = args.first().cloned().unwrap_or_else(Value::undefined);
    if source.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "Array.from requires an array-like or iterable value",
        )));
    }
    // §23.1.2.1 step 3: the mapper callable check.
    let map = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mapping = if map.is_undefined() {
        None
    } else {
        if !interp.is_callable_value(&map)? {
            return Err(InterpError::Throw(type_error_value(
                "Array.from map function is not callable",
            )));
        }
        Some((
            map.clone(),
            args.get(2).cloned().unwrap_or_else(Value::undefined),
        ))
    };
    // Step 2 IterableToArrayLike: only the METHOD LOOKUP happens up front —
    // Construct(C) precedes the iteration itself (§23.1.2.1.1: a throwing
    // constructor body fires before the first `next()`).
    let iterator_record = interp.get_optional_method(
        module,
        &source,
        Value::symbol(js_runtime::value::JsSymbol::iterator()),
    )?;
    // Step 5: a non-constructor THIS falls back to %Array% (never throws).
    let c = if this
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        this.clone()
    } else {
        // %Array% of the active realm (via %ArrayPrototype%.constructor).
        let proto = interp.array_prototype().ok_or_else(|| {
            InterpError::Internal("%ArrayPrototype% unavailable".into())
        })?;
        let constructor = crate::interp::get_property(&proto, &Value::string("constructor"));
        if !constructor.is_function() {
            return Err(InterpError::Internal("%Array% constructor unavailable".into()));
        }
        constructor
    };
    // Step 6 / §23.1.2.1.1 step 3: Construct(C). The iterable branch passes
    // NO arguments; the array-like branch passes «len» — and the LENGTH READ
    // (observable Get + ToLength) precedes the Construct (forwards-length).
    let length: usize;
    let result = if let Some(method) = iterator_record {
        let result = interp.construct_value(module, c.clone(), Vec::new(), c.clone())?;
        let record = crate::interp::iterator_record_value(
            crate::builtins::get_iterator_from_method(
                interp,
                module,
                source.clone(),
                method,
            )?,
        );
        let mut index = 0usize;
        while let Some(mut value) = interp.iterator_step_value(module, &record)? {
            if let Some((mapper, this_arg)) = &mapping {
                value = match interp.call_value(
                    module,
                    mapper.clone(),
                    vec![value, Value::number(index as f64)],
                    this_arg.clone(),
                ) {
                    Ok(value) => value,
                    Err(error) => {
                        interp.iterator_close_on_abrupt(module, &record);
                        return Err(error);
                    }
                };
            }
            if let Err(error) = interp.create_data_property(
                module,
                &result,
                &PropertyKey::from_str(&index.to_string()),
                value,
            ) {
                // IfAbruptCloseIterator: the defining failure closes the
                // iterator before propagating (a non-configurable existing
                // property surfaces as a TypeError with return() invoked).
                interp.iterator_close_on_abrupt(module, &record);
                return Err(error);
            }
            index += 1;
        }
        length = index;
        result
    } else {
        // Step 4: LengthOfArrayLike (observable Get + ToLength) BEFORE the
        // Construct — forwards-length-for-array-likes observes the single
        // «len» argument too.
        let length_value =
            interp.get_property_value(module, &source, &Value::string("length"), &source)?;
        let len = interp.to_length_value(module, length_value)? as usize;
        let result = interp.construct_value(
            module,
            c.clone(),
            vec![Value::number(len as f64)],
            c.clone(),
        )?;
        for index in 0..len {
            let key = index.to_string();
            let value =
                interp.get_property_value(module, &source, &Value::string(key.clone()), &source)?;
            let mapped = match &mapping {
                Some((map, this_arg)) => interp.call_value(
                    module,
                    map.clone(),
                    vec![value, Value::number(index as f64)],
                    this_arg.clone(),
                )?,
                None => value,
            };
            interp.create_data_property(
                module,
                &result,
                &PropertyKey::from_str(&key),
                mapped,
            )?;
        }
        length = len;
        result
    };
    // Step 8: Set(A, "length", 𝔽(len), true) — observable (a poisoned length
    // setter on the prototype chain fires here).
    set_property_or_throw(
        interp,
        module,
        &result,
        &Value::string("length"),
        Value::number(length as f64),
    )?;
    Ok(NativeResult::Value(result))
}

pub fn to_integer_or_infinity(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<f64, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    Ok(if number.is_nan() || number == 0.0 {
        0.0
    } else {
        number.trunc()
    })
}

pub fn relative_index(index: f64, length: usize) -> usize {
    if index == f64::NEG_INFINITY {
        return 0;
    }
    if index < 0.0 {
        return (length as f64 + index).max(0.0) as usize;
    }
    if index == f64::INFINITY {
        length
    } else {
        index.min(length as f64) as usize
    }
}

pub fn array_index_value(index: usize) -> Value {
    Value::string(index.to_string())
}

pub fn array_length_value(length: usize) -> Value {
    if length <= i32::MAX as usize {
        Value::integer(length as i32)
    } else {
        Value::number(length as f64)
    }
}

pub fn create_index_data_property_or_throw(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    index: usize,
    value: Value,
) -> Result<(), InterpError> {
    interp.create_data_property(
        module,
        object,
        &PropertyKey::String(index.to_string()),
        value,
    )
}

pub fn delete_property_or_throw(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    key: &Value,
) -> Result<(), InterpError> {
    if interp.delete_property_value(module, object, key)? {
        Ok(())
    } else {
        Err(InterpError::Throw(type_error_value(
            "Array.prototype.splice could not delete a property",
        )))
    }
}

pub fn array_create_with_length(interp: &Interpreter, length: usize) -> Result<Value, InterpError> {
    if length > u32::MAX as usize {
        return Err(InterpError::Throw(range_error_value(
            "Array length exceeds 2^32 - 1",
        )));
    }
    let array = make_array(Vec::new(), interp.array_prototype());
    let _ = crate::interp::set_property_checked(
        &array,
        &Value::string("length"),
        array_length_value(length),
    );
    Ok(array)
}

pub fn array_species_create(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    original: &Value,
    length: usize,
) -> Result<Value, InterpError> {
    let is_array = interp.is_array_value(original)?;
    if !is_array {
        return array_create_with_length(interp, length);
    }

    let mut constructor =
        interp.get_property_value(module, original, &Value::string("constructor"), original)?;
    if interp.is_foreign_intrinsic_array_constructor(&constructor)? {
        constructor = Value::undefined();
    }
    if constructor.is_object() {
        constructor = interp.get_property_value(
            module,
            &constructor,
            &Value::symbol(js_runtime::value::JsSymbol::species()),
            &constructor,
        )?;
        if constructor.is_null() {
            constructor = Value::undefined();
        }
    }
    if constructor.is_undefined() {
        return array_create_with_length(interp, length);
    }
    if !constructor
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "Array species is not a constructor",
        )));
    }
    interp.construct_value(
        module,
        constructor.clone(),
        vec![array_length_value(length)],
        constructor,
    )
}

pub fn array_proto_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "Array.prototype.slice called on null or undefined",
        )));
    }
    let length_value = interp.get_property_value(module, this, &Value::string("length"), this)?;
    let length = interp.to_length_value(module, length_value)?;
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
    let result = array_species_create(interp, module, this, count)?;
    for offset in 0..count {
        let from = array_index_value(first + offset);
        if interp.has_property_value(module, this, &from)? {
            let value = interp.get_property_value(module, this, &from, this)?;
            create_index_data_property_or_throw(interp, module, &result, offset, value)?;
        }
    }
    set_property_or_throw(
        interp,
        module,
        &result,
        &Value::string("length"),
        array_length_value(count),
    )?;
    Ok(NativeResult::Value(result))
}

/// ECMA-262 Array.prototype.splice. The movement phase deliberately goes
/// through observable HasProperty/Get/Set/Delete operations: sparse arrays and
/// generic array-like receivers retain holes, and inherited accessors keep the
/// specified left-to-right/right-to-left order.
pub fn array_proto_splice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (this, length) = array_like_object_and_length(interp, module, this)?;

    let start = match args.first() {
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
        None => 0.0,
    };
    let actual_start = relative_index(start, length);
    let insert_count = args.len().saturating_sub(2);
    let actual_delete_count = match args.len() {
        0 => 0,
        1 => length - actual_start,
        _ => {
            let requested = to_integer_or_infinity(interp, module, args[1].clone())?;
            if requested <= 0.0 || requested.is_nan() {
                0
            } else if requested == f64::INFINITY {
                length - actual_start
            } else {
                (requested as usize).min(length - actual_start)
            }
        }
    };
    let new_length = length
        .checked_sub(actual_delete_count)
        .and_then(|value| value.checked_add(insert_count))
        .filter(|value| *value <= 9_007_199_254_740_991usize.min(usize::MAX))
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Array.prototype.splice result exceeds the maximum safe length",
            ))
        })?;
    let removed = array_species_create(interp, module, &this, actual_delete_count)?;
    for index in 0..actual_delete_count {
        let from = array_index_value(actual_start + index);
        if interp.has_property_value(module, &this, &from)? {
            let value = interp.get_property_value(module, &this, &from, &this)?;
            create_index_data_property_or_throw(interp, module, &removed, index, value)?;
        }
    }
    set_property_or_throw(
        interp,
        module,
        &removed,
        &Value::string("length"),
        array_length_value(actual_delete_count),
    )?;

    if insert_count < actual_delete_count {
        for index in actual_start..(length - actual_delete_count) {
            let from = array_index_value(index + actual_delete_count);
            let to = array_index_value(index + insert_count);
            if interp.has_property_value(module, &this, &from)? {
                let value = interp.get_property_value(module, &this, &from, &this)?;
                set_property_or_throw(interp, module, &this, &to, value)?;
            } else {
                delete_property_or_throw(interp, module, &this, &to)?;
            }
        }
        for index in (new_length..length).rev() {
            delete_property_or_throw(interp, module, &this, &array_index_value(index))?;
        }
    } else if insert_count > actual_delete_count {
        for index in (actual_start..(length - actual_delete_count)).rev() {
            let from = array_index_value(index + actual_delete_count);
            let to = array_index_value(index + insert_count);
            if interp.has_property_value(module, &this, &from)? {
                let value = interp.get_property_value(module, &this, &from, &this)?;
                set_property_or_throw(interp, module, &this, &to, value)?;
            } else {
                delete_property_or_throw(interp, module, &this, &to)?;
            }
        }
    }

    for (offset, item) in args.iter().skip(2).enumerate() {
        set_property_or_throw(
            interp,
            module,
            &this,
            &array_index_value(actual_start + offset),
            item.clone(),
        )?;
    }
    set_property_or_throw(
        interp,
        module,
        &this,
        &Value::string("length"),
        array_length_value(new_length),
    )?;
    Ok(NativeResult::Value(removed))
}

/// `Array.of ( ...items )` (§23.1.2.3): a generic factory honouring a
/// constructor `this` value (subclass species).
pub fn array_of(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let len = args.len();
    let array = if this
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        // A constructor: build via Construct(C, «len») so species/subclass
        // prototypes apply.
        let result = interp.construct_value(
            module,
            this.clone(),
            vec![Value::number(len as f64)],
            this.clone(),
        )?;
        result
    } else {
        make_array_with_length(len as u32, interp.array_prototype())
    };
    for (k, item) in args.into_iter().enumerate() {
        create_index_data_property_or_throw(interp, module, &array, k, item)?;
    }
    set_property_or_throw(
        interp,
        module,
        &array,
        &Value::string("length"),
        array_length_value(len),
    )?;
    Ok(NativeResult::Value(array))
}

/// `Array.prototype.toString` (ECMA-262 §23.1.3.30): ToObject(this), then
/// `Get("join")`; if it is callable, Call it with no arguments (so a USER
/// override of `join` wins, and the builtin `join` defaults its separator to
/// `","`); otherwise fall back to `%ObjectPrototype%.toString` (which honours
/// `@@toStringTag`).
pub fn array_to_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<Value, InterpError> {
    let obj = interp.to_object(this)?;
    let join = interp.get_property_value(module, &obj, &Value::string("join"), &obj)?;
    if join.as_function().is_some() {
        interp.call_value(module, join, vec![], obj)
    } else {
        let tag = object_to_string_tag_value(interp, module, &obj)?;
        Ok(Value::string(format!("[object {}]", tag)))
    }
}

pub fn array_constructor(args: &[Value], array_proto: Option<Value>) -> Result<Value, InterpError> {
    if let [length] = args {
        let numeric_length = match length.data() {
            ValueData::Integer(value) => Some(*value as f64),
            ValueData::Number(value) => Some(*value),
            _ => None,
        };
        if let Some(number) = numeric_length {
            if !number.is_finite()
                || number < 0.0
                || number.fract() != 0.0
                || number > u32::MAX as f64
            {
                return Err(InterpError::Throw(range_error_value(
                    "invalid array length",
                )));
            }
            return Ok(crate::interp::make_array_with_length(
                number as u32,
                array_proto,
            ));
        }
    }
    Ok(crate::interp::make_array(args.to_vec(), array_proto))
}

pub fn arr_includes(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    if len == 0 {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    let from = match args.get(1) {
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
        None => 0.0,
    };
    if from == f64::INFINITY {
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    let start = if from >= 0.0 {
        (from as usize).min(len)
    } else {
        (len as f64 + from).max(0.0) as usize
    };
    for index in start..len {
        let value =
            interp.get_property_value(module, &object, &array_index_value(index), &object)?;
        if same_value_zero(&value, &search) {
            return Ok(NativeResult::Value(Value::boolean(true)));
        }
    }
    Ok(NativeResult::Value(Value::boolean(false)))
}

pub fn arr_index_of_spec(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    from_right: bool,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    if len == 0 {
        return Ok(NativeResult::Value(Value::integer(-1)));
    }
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let n = match args.get(1) {
        None if from_right => len as f64 - 1.0,
        None => 0.0,
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
    };
    let len_i = len as i128;
    let mut index = if from_right {
        if n == f64::NEG_INFINITY {
            return Ok(NativeResult::Value(Value::integer(-1)));
        } else if n == f64::INFINITY {
            len_i - 1
        } else if n >= 0.0 {
            (n as i128).min(len_i - 1)
        } else {
            len_i + n as i128
        }
    } else if n == f64::INFINITY {
        return Ok(NativeResult::Value(Value::integer(-1)));
    } else if n == f64::NEG_INFINITY {
        0
    } else if n >= 0.0 {
        n as i128
    } else {
        (len_i + n as i128).max(0)
    };
    let step = if from_right { -1 } else { 1 };
    while index >= 0 && index < len_i {
        if let Some(element) = array_like_element(interp, module, &object, index as usize)? {
            if value_eq_strict(&element, &target) {
                return Ok(NativeResult::Value(array_length_value(index as usize)));
            }
        }
        index += step;
    }
    Ok(NativeResult::Value(Value::integer(-1)))
}

// ---- Array methods --------------------------------------------------------

pub fn arr_push(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    const MAX_SAFE_INTEGER: usize = 9_007_199_254_740_991;

    let (object, length) = array_like_object_and_length(interp, module, this)?;
    if args.len() > MAX_SAFE_INTEGER - length {
        return Err(InterpError::Throw(type_error_value(
            "Array.prototype.push exceeds the maximum safe length",
        )));
    }
    let new_length = length + args.len();
    if let Some(result) = dense::push(&object, length, &args) {
        return Ok(NativeResult::Value(result));
    }
    for (offset, value) in args.into_iter().enumerate() {
        set_property_or_throw(
            interp,
            module,
            &object,
            &array_index_value(length + offset),
            value,
        )?;
    }
    set_property_or_throw(
        interp,
        module,
        &object,
        &Value::string("length"),
        array_length_value(new_length),
    )?;
    Ok(NativeResult::Value(array_length_value(new_length)))
}

pub fn arr_pop(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (object, length) = array_like_object_and_length(interp, module, this)?;
    if length == 0 {
        set_property_or_throw(
            interp,
            module,
            &object,
            &Value::string("length"),
            Value::integer(0),
        )?;
        return Ok(NativeResult::Value(Value::undefined()));
    }

    if let Some(result) = dense::pop(&object, length) {
        return Ok(NativeResult::Value(result));
    }
    let new_length = length - 1;
    let key = array_index_value(new_length);
    let value = interp.get_property_value(module, &object, &key, &object)?;
    delete_property_or_throw(interp, module, &object, &key)?;
    set_property_or_throw(
        interp,
        module,
        &object,
        &Value::string("length"),
        array_length_value(new_length),
    )?;
    Ok(NativeResult::Value(value))
}

pub fn arr_shift(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (object, length) = array_like_object_and_length(interp, module, this)?;
    if length == 0 {
        set_property_or_throw(
            interp,
            module,
            &object,
            &Value::string("length"),
            Value::integer(0),
        )?;
        return Ok(NativeResult::Value(Value::undefined()));
    }

    let first = interp.get_property_value(module, &object, &Value::string("0"), &object)?;
    for index in 1..length {
        let from = array_index_value(index);
        let to = array_index_value(index - 1);
        if interp.has_property_value(module, &object, &from)? {
            let value = interp.get_property_value(module, &object, &from, &object)?;
            set_property_or_throw(interp, module, &object, &to, value)?;
        } else {
            delete_property_or_throw(interp, module, &object, &to)?;
        }
    }
    delete_property_or_throw(interp, module, &object, &array_index_value(length - 1))?;
    set_property_or_throw(
        interp,
        module,
        &object,
        &Value::string("length"),
        array_length_value(length - 1),
    )?;
    Ok(NativeResult::Value(first))
}

pub fn arr_unshift(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    const MAX_SAFE_INTEGER: usize = 9_007_199_254_740_991;

    let (object, length) = array_like_object_and_length(interp, module, this)?;
    let count = args.len();
    if count > MAX_SAFE_INTEGER - length {
        return Err(InterpError::Throw(type_error_value(
            "Array.prototype.unshift exceeds the maximum safe length",
        )));
    }

    if count != 0 {
        for index in (0..length).rev() {
            let from = array_index_value(index);
            let to = array_index_value(index + count);
            if interp.has_property_value(module, &object, &from)? {
                let value = interp.get_property_value(module, &object, &from, &object)?;
                set_property_or_throw(interp, module, &object, &to, value)?;
            } else {
                delete_property_or_throw(interp, module, &object, &to)?;
            }
        }
        for (index, value) in args.into_iter().enumerate() {
            set_property_or_throw(interp, module, &object, &array_index_value(index), value)?;
        }
    }

    let new_length = length + count;
    set_property_or_throw(
        interp,
        module,
        &object,
        &Value::string("length"),
        array_length_value(new_length),
    )?;
    Ok(NativeResult::Value(array_length_value(new_length)))
}

pub fn arr_join(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    // §23.1.3.18: generic array-like walk. The separator is coerced up front
    // (before the element reads), and each element goes through full ToString
    // (user valueOf/toString hooks run).
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let sep = match args.first() {
        Some(value) if !value.is_undefined() => string_value(interp, module, value.clone())?,
        _ => JsString::from(","),
    };
    // Join at the UTF-16 code-unit level so lone surrogates survive.
    let mut units: Vec<u16> = Vec::new();
    for k in 0..len {
        if k > 0 {
            units.extend_from_slice(sep.code_units());
        }
        let element =
            interp.get_property_value(module, &object, &array_index_value(k), &object)?;
        if !element.is_null() && !element.is_undefined() {
            units.extend_from_slice(string_value(interp, module, element)?.code_units());
        }
    }
    Ok(NativeResult::Value(Value::string(JsString::from_code_units(
        units,
    ))))
}

pub fn is_concat_spreadable(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<bool, InterpError> {
    if obj_as_object(value).is_none() {
        return Ok(false);
    }
    let spreadable = interp.get_property_value(
        module,
        value,
        &Value::symbol(js_runtime::value::JsSymbol::is_concat_spreadable()),
        value,
    )?;
    if !spreadable.is_undefined() {
        return Ok(spreadable.to_boolean());
    }
    interp.is_array_value(value)
}

pub fn array_proto_concat(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    const MAX_SAFE_INTEGER: usize = 9_007_199_254_740_991;

    let object = interp.to_object_value(this)?;
    let result = array_species_create(interp, module, &object, 0)?;
    let mut next_index = 0usize;
    for item in std::iter::once(object).chain(args) {
        if is_concat_spreadable(interp, module, &item)? {
            let length =
                interp.get_property_value(module, &item, &Value::string("length"), &item)?;
            let length = interp.to_length_value(module, length)?;
            if length > MAX_SAFE_INTEGER - next_index {
                return Err(InterpError::Throw(type_error_value(
                    "Array.prototype.concat result exceeds the maximum safe length",
                )));
            }
            for source_index in 0..length {
                let key = array_index_value(source_index);
                if interp.has_property_value(module, &item, &key)? {
                    let value = interp.get_property_value(module, &item, &key, &item)?;
                    create_index_data_property_or_throw(
                        interp, module, &result, next_index, value,
                    )?;
                }
                next_index += 1;
            }
        } else {
            if next_index >= MAX_SAFE_INTEGER {
                return Err(InterpError::Throw(type_error_value(
                    "Array.prototype.concat result exceeds the maximum safe length",
                )));
            }
            create_index_data_property_or_throw(interp, module, &result, next_index, item)?;
            next_index += 1;
        }
    }
    set_property_or_throw(
        interp,
        module,
        &result,
        &Value::string("length"),
        array_length_value(next_index),
    )?;
    Ok(NativeResult::Value(result))
}

pub fn arr_reverse(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (object, length) = array_like_object_and_length(interp, module, this)?;
    let middle = length / 2;
    for lower in 0..middle {
        let upper = length - lower - 1;
        let lower_key = array_index_value(lower);
        let upper_key = array_index_value(upper);
        let lower_exists = interp.has_property_value(module, &object, &lower_key)?;
        let lower_value = if lower_exists {
            Some(interp.get_property_value(module, &object, &lower_key, &object)?)
        } else {
            None
        };
        let upper_exists = interp.has_property_value(module, &object, &upper_key)?;
        let upper_value = if upper_exists {
            Some(interp.get_property_value(module, &object, &upper_key, &object)?)
        } else {
            None
        };
        match (lower_value, upper_value) {
            (Some(lower_value), Some(upper_value)) => {
                set_property_or_throw(interp, module, &object, &lower_key, upper_value)?;
                set_property_or_throw(interp, module, &object, &upper_key, lower_value)?;
            }
            (None, Some(upper_value)) => {
                set_property_or_throw(interp, module, &object, &lower_key, upper_value)?;
                delete_property_or_throw(interp, module, &object, &upper_key)?;
            }
            (Some(lower_value), None) => {
                delete_property_or_throw(interp, module, &object, &lower_key)?;
                set_property_or_throw(interp, module, &object, &upper_key, lower_value)?;
            }
            (None, None) => {}
        }
    }
    Ok(NativeResult::Value(object))
}

// ---- String methods -------------------------------------------------------

pub fn arr_sort(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    // The comparator is validated before ToObject (spec steps 1–2).
    let comparator = match args.first() {
        Some(value) if !value.is_undefined() => {
            if !interp.is_callable_value(value)? {
                return Err(InterpError::Throw(type_error_value(
                    "The comparator provided to sort is not callable",
                )));
            }
            Some(value.clone())
        }
        _ => None,
    };
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    // SortIndexedProperties with skip-holes: only present keys are read; the
    // trailing hole tail is re-deleted after the write-back.
    let mut items = Vec::new();
    for k in 0..len {
        if let Some(value) = array_like_element(interp, module, &object, k)? {
            items.push(value);
        }
    }
    let sorted = sort_values_spec(interp, module, items, comparator)?;
    let item_count = sorted.len();
    for (j, value) in sorted.into_iter().enumerate() {
        if !interp.set_property_value(
            module,
            &object,
            &array_index_value(j),
            value,
            &object,
        )? {
            return Err(InterpError::Throw(type_error_value(
                "Array.prototype.sort could not set an element",
            )));
        }
    }
    for j in item_count..len {
        if !interp.delete_property_value(module, &object, &array_index_value(j))? {
            return Err(InterpError::Throw(type_error_value(
                "Array.prototype.sort could not delete an element",
            )));
        }
    }
    Ok(NativeResult::Value(object))
}

pub fn stable_sort_with_compare(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    values: Vec<Value>,
    compare: &Value,
) -> Result<Vec<Value>, InterpError> {
    if values.len() < 2 {
        return Ok(values);
    }
    let middle = values.len() / 2;
    let left = stable_sort_with_compare(interp, module, values[..middle].to_vec(), compare)?;
    let right = stable_sort_with_compare(interp, module, values[middle..].to_vec(), compare)?;
    let mut merged = Vec::with_capacity(values.len());
    let (mut left_index, mut right_index) = (0, 0);
    while left_index < left.len() && right_index < right.len() {
        let result = interp.call_value(
            module,
            compare.clone(),
            vec![right[right_index].clone(), left[left_index].clone()],
            Value::undefined(),
        )?;
        let primitive =
            interp.to_primitive(module, result, crate::interp::ToPrimitiveHint::Number)?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let right_precedes = match number.data() {
            ValueData::Integer(value) => *value < 0,
            ValueData::Number(value) => *value < 0.0,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        if right_precedes {
            merged.push(right[right_index].clone());
            right_index += 1;
        } else {
            merged.push(left[left_index].clone());
            left_index += 1;
        }
    }
    merged.extend_from_slice(&left[left_index..]);
    merged.extend_from_slice(&right[right_index..]);
    Ok(merged)
}

/// `FlattenIntoArray` (ECMA-262 §23.1.3.14.1): copies elements from `source`
/// (an array-like of `source_len` entries) into `target` starting at `start`,
/// recursing into nested arrays while `depth > 0`. When `mapper` is supplied
/// (flatMap) each element is first passed through the callback. Returns the
/// next free index in `target`.
pub fn flatten_into_array(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: &Value,
    source: &Value,
    source_len: usize,
    start: usize,
    depth: f64,
    mapper: Option<(&Value, &Value, &Value)>, // (callback, thisArg, receiver)
) -> Result<usize, InterpError> {
    let mut target_index = start;
    for source_index in 0..source_len {
        let key = array_index_value(source_index);
        if !interp.has_property_value(module, source, &key)? {
            continue;
        }
        let mut element =
            interp.get_property_value(module, source, &key, source)?;
        if let Some((callback, this_arg, receiver)) = &mapper {
            element = call_cb(
                interp,
                module,
                callback,
                receiver,
                element,
                source_index,
                (*this_arg).clone(),
            )?;
        }
        // `IsArray` unwraps a Proxy to its target (§7.2.2), so a proxy
        // wrapping an array still flattens.
        let is_array = interp.is_array_value(&element)?;
        if depth > 0.0 && is_array {
            let element_len = array_like_object_and_length(interp, module, &element)?.1;
            target_index = flatten_into_array(
                interp,
                module,
                target,
                &element,
                element_len,
                target_index,
                depth - 1.0,
                None,
            )?;
        } else {
            if target_index >= 9007199254740991 {
                return Err(InterpError::Throw(type_error_value(
                    "target index exceeds 2^53 - 1 while flattening",
                )));
            }
            create_index_data_property_or_throw(
                interp,
                module,
                target,
                target_index,
                element,
            )?;
            target_index += 1;
        }
    }
    Ok(target_index)
}

/// `Array.prototype.flat` (§23.1.3.13) — generic over any array-like `this`.
pub fn arr_flat(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let depth = match args.first() {
        Some(value) if !value.is_undefined() => {
            to_integer_or_infinity(interp, module, value.clone())?
        }
        _ => 1.0,
    };
    let depth = if depth < 0.0 { 0.0 } else { depth };
    let out = array_species_create(interp, module, &object, 0)?;
    flatten_into_array(interp, module, &out, &object, len, 0, depth, None)?;
    Ok(NativeResult::Value(out))
}

/// `Array.prototype.flatMap` (§23.1.3.14) — flat with a mapper, depth 1.
pub fn arr_flat_map(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let callback = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let out = array_species_create(interp, module, &object, 0)?;
    flatten_into_array(
        interp,
        module,
        &out,
        &object,
        len,
        0,
        1.0,
        Some((&callback, &this_arg, &object)),
    )?;
    Ok(NativeResult::Value(out))
}

pub fn arr_fill(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let value = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let start = match args.get(1) {
        Some(value) => relative_index(to_integer_or_infinity(interp, module, value.clone())?, len),
        None => 0,
    };
    let end = match args.get(2) {
        Some(value) if !value.is_undefined() => {
            relative_index(to_integer_or_infinity(interp, module, value.clone())?, len)
        }
        None => len,
        Some(_) => len,
    };
    if dense::fill(&object, start..end, &value).is_some() {
        return Ok(NativeResult::Value(object));
    }
    for index in start..end {
        let key = array_index_value(index);
        if !interp.set_property_value(module, &object, &key, value.clone(), &object)? {
            return Err(InterpError::Throw(type_error_value(
                "Array.prototype.fill could not set an element",
            )));
        }
    }
    Ok(NativeResult::Value(object))
}

/// `Array.prototype.at` (§23.1.3.1) — generic: ToObject + LengthOfArrayLike,
/// relative index from either end, ordinary [[Get]].
pub fn arr_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let index = match args.first() {
        Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
        None => 0.0,
    };
    let k = if index < 0.0 {
        len as f64 + index
    } else {
        index
    };
    if k < 0.0 || k >= len as f64 {
        return Ok(NativeResult::Value(Value::undefined()));
    }
    let value = interp.get_property_value(module, &object, &array_index_value(k as usize), &object)?;
    Ok(NativeResult::Value(value))
}

/// `Array.prototype.copyWithin` (§23.1.3.3) — generic in-place copy with
/// direction-aware overlap handling and HasProperty/Set on the array-like.
pub fn arr_copy_within(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let to = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?,
        len,
    );
    let from = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.get(1).cloned().unwrap_or_else(Value::undefined),
        )?,
        len,
    );
    let final_index = match args.get(2) {
        Some(value) if !value.is_undefined() => {
            relative_index(to_integer_or_infinity(interp, module, value.clone())?, len)
        }
        _ => len,
    };
    let count = (final_index.saturating_sub(from)).min(len.saturating_sub(to));
    let (mut from, mut to, direction) = if from < to && to < from + count {
        (from + count - 1, to + count - 1, -1isize)
    } else {
        (from, to, 1)
    };
    let mut remaining = count;
    while remaining > 0 {
        let from_key = array_index_value(from);
        let to_key = array_index_value(to);
        if interp.has_property_value(module, &object, &from_key)? {
            let value =
                interp.get_property_value(module, &object, &from_key, &object)?;
            if !interp.set_property_value(module, &object, &to_key, value, &object)? {
                return Err(InterpError::Throw(type_error_value(
                    "Array.prototype.copyWithin could not set an element",
                )));
            }
        } else if !interp.delete_property_value(module, &object, &to_key)? {
            // DeletePropertyOrThrow: a non-configurable target key is fatal.
            return Err(InterpError::Throw(type_error_value(
                "Array.prototype.copyWithin could not delete an element",
            )));
        }
        from = (from as isize + direction) as usize;
        to = (to as isize + direction) as usize;
        remaining -= 1;
    }
    Ok(NativeResult::Value(object))
}

/// Shared shape of `findIndex` (§23.1.3.10), `findLast` (§23.1.3.12) and
/// `findLastIndex` (§23.1.3.13): generic array-like walk with a predicate.
/// `descending` picks the traversal order; `want_value` picks whether the
/// matched element or its index is returned.
pub fn arr_find_indexed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    descending: bool,
    want_value: bool,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let callback = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    // Iterate the range directly: `len` may be 2^53 - 1 (ToLength clamps),
    // and the descending orders bail on the first match, so no materialized
    // index vector is affordable.
    let mut i = if descending { len } else { 0 };
    while descending && i > 0 || !descending && i < len {
        let index = if descending { i - 1 } else { i };
        let key = array_index_value(index);
        let element = interp.get_property_value(module, &object, &key, &object)?;
        let found = call_cb(
            interp,
            module,
            &callback,
            &object,
            element.clone(),
            index,
            this_arg.clone(),
        )?;
        if is_truthy(&found) {
            return Ok(NativeResult::Value(if want_value {
                element
            } else {
                array_length_value(index)
            }));
        }
        if descending {
            i -= 1;
        } else {
            i += 1;
        }
    }
    Ok(NativeResult::Value(if want_value {
        Value::undefined()
    } else {
        Value::integer(-1)
    }))
}

/// `Array.prototype.toReversed` (§23.1.3.35) — generic: unconditional [[Get]]
/// per index (holes become undefined), fresh ArrayCreate(len) result.
pub fn arr_to_reversed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    if len > u32::MAX as usize {
        return Err(InterpError::Throw(range_error_value(
            "invalid array length",
        )));
    }
    let out = make_array_with_length(len as u32, interp.array_prototype());
    for k in 0..len {
        let from = array_index_value(len - k - 1);
        let value = interp.get_property_value(module, &object, &from, &object)?;
        interp.create_data_property(module, &out, &PropertyKey::from_str(&k.to_string()), value)?;
    }
    Ok(NativeResult::Value(out))
}

/// Sort a snapshot of values with `CompareArrayElements` semantics: `undefined`
/// entries sort to the end, the rest honour the user comparator (its result
/// coerced via ToNumber, NaN treated as +0) or the ToString default compare.
pub fn sort_values_spec(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    mut values: Vec<Value>,
    comparator: Option<Value>,
) -> Result<Vec<Value>, InterpError> {
    // `undefined` entries always sort last (CompareArrayElements steps 1–3).
    let defined: Vec<Value> = values
        .iter()
        .filter(|v| !v.is_undefined())
        .cloned()
        .collect();
    let undefined_count = values.len() - defined.len();
    let sorted = match comparator {
        Some(cmp) => stable_sort_with_compare(interp, module, defined, &cmp)?,
        None => {
            // Default compare: ToString each element once (an
            // implementation-defined call sequence is permitted; the spec only
            // requires the observed order), then UTF-16 lexicographic order.
            let mut keyed = Vec::with_capacity(defined.len());
            for value in defined {
                let key = string_value(interp, module, value.clone())?;
                keyed.push((key, value));
            }
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
            keyed.into_iter().map(|(_, value)| value).collect()
        }
    };
    values = sorted;
    for _ in 0..undefined_count {
        values.push(Value::undefined());
    }
    Ok(values)
}

/// `Array.prototype.toSorted` (§23.1.3.34) — generic copy-sort with
/// read-through-holes: holes are read as `undefined` in the result.
pub fn arr_to_sorted(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    // The comparator is validated before ToObject (spec steps 1–2).
    let comparator = match args.first() {
        Some(value) if !value.is_undefined() => {
            if !interp.is_callable_value(value)? {
                return Err(InterpError::Throw(type_error_value(
                    "The comparator provided to toSorted is not callable",
                )));
            }
            Some(value.clone())
        }
        _ => None,
    };
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    if len > u32::MAX as usize {
        return Err(InterpError::Throw(range_error_value(
            "invalid array length",
        )));
    }
    let mut items = Vec::with_capacity(len);
    for k in 0..len {
        let key = array_index_value(k);
        items.push(interp.get_property_value(module, &object, &key, &object)?);
    }
    let sorted = sort_values_spec(interp, module, items, comparator)?;
    let out = make_array(sorted, interp.array_prototype());
    Ok(NativeResult::Value(out))
}

/// `Array.prototype.toSpliced` (§23.1.3.35) — generic copy-splice assembled
/// with the spec's `i`/`r` two-pointer walk (prefix, inserts, suffix).
pub fn arr_to_spliced(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let insert_count = args.len().saturating_sub(2);
    let (actual_start, actual_skip_count) = if args.is_empty() {
        (0, 0)
    } else {
        let actual_start =
            relative_index(to_integer_or_infinity(interp, module, args[0].clone())?, len);
        let skip = match args.get(1) {
            // "not present" means the argument count is below 2 — an explicit
            // `undefined` goes through ToIntegerOrInfinity (giving 0).
            None => (len - actual_start) as f64,
            Some(value) => to_integer_or_infinity(interp, module, value.clone())?,
        };
        let bound = (len - actual_start) as f64;
        let actual_skip = if skip < 0.0 {
            0
        } else if skip > bound {
            bound as usize
        } else {
            skip as usize
        };
        (actual_start, actual_skip)
    };
    let new_len = len + insert_count - actual_skip_count;
    if new_len > 9007199254740991 {
        return Err(InterpError::Throw(type_error_value(
            "Invalid length : computed new length is greater than 2^53 - 1",
        )));
    }
    if new_len > u32::MAX as usize {
        return Err(InterpError::Throw(range_error_value(
            "invalid array length",
        )));
    }
    let out = make_array_with_length(new_len as u32, interp.array_prototype());
    let mut i = 0usize;
    let mut r = actual_start + actual_skip_count;
    while i < actual_start {
        let value = interp
            .get_property_value(module, &object, &array_index_value(i), &object)?;
        interp.create_data_property(module, &out, &PropertyKey::from_str(&i.to_string()), value)?;
        i += 1;
    }
    for item in args.iter().skip(2) {
        interp.create_data_property(module, &out, &PropertyKey::from_str(&i.to_string()), item.clone())?;
        i += 1;
    }
    while i < new_len {
        let value = interp
            .get_property_value(module, &object, &array_index_value(r), &object)?;
        interp.create_data_property(module, &out, &PropertyKey::from_str(&i.to_string()), value)?;
        i += 1;
        r += 1;
    }
    Ok(NativeResult::Value(out))
}

/// `Array.prototype.with` (§23.1.3.39) — generic copy with one index replaced
/// (unconditional [[Get]], so holes become `undefined`); RangeError on
/// out-of-bounds indices.
pub fn arr_with(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    if len > u32::MAX as usize {
        return Err(InterpError::Throw(range_error_value(
            "invalid array length",
        )));
    }
    let relative_index = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let actual_index = if relative_index < 0.0 {
        len as f64 + relative_index
    } else {
        relative_index
    };
    if actual_index < 0.0 || actual_index >= len as f64 {
        return Err(InterpError::Throw(range_error_value(
            "Invalid index : expected index in [0, length) range",
        )));
    }
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let out = make_array_with_length(len as u32, interp.array_prototype());
    for k in 0..len {
        let from_value = if k == actual_index as usize {
            value.clone()
        } else {
            interp.get_property_value(module, &object, &array_index_value(k), &object)?
        };
        interp.create_data_property(module, &out, &PropertyKey::from_str(&k.to_string()), from_value)?;
    }
    Ok(NativeResult::Value(out))
}

// ---- pad / starts / ends / replace / at (String) -------------------------

pub fn array_like_object_and_length(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<(Value, usize), InterpError> {
    let object = interp.to_object_value(this)?;
    let length = interp.get_property_value(module, &object, &Value::string("length"), &object)?;
    let length = interp.to_length_value(module, length)?;
    Ok((object, length))
}

pub fn require_array_callback(interp: &Interpreter, callback: Value) -> Result<Value, InterpError> {
    if interp.is_callable_value(&callback)? {
        Ok(callback)
    } else {
        Err(InterpError::Throw(type_error_value(
            "Array callback is not callable",
        )))
    }
}

pub fn array_like_element(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &Value,
    index: usize,
) -> Result<Option<Value>, InterpError> {
    let key = array_index_value(index);
    if !interp.has_property_value(module, object, &key)? {
        return Ok(None);
    }
    interp
        .get_property_value(module, object, &key, object)
        .map(Some)
}

/// Call `cb(element, index, array)` and return its result.
pub fn call_cb(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    cb: &Value,
    arr: &Value,
    element: Value,
    index: usize,
    this_arg: Value,
) -> Result<Value, InterpError> {
    interp.call_value(
        module,
        cb.clone(),
        vec![element, array_length_value(index), arr.clone()],
        this_arg,
    )
}

pub fn arr_map(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let result = array_species_create(interp, module, &object, len)?;
    for i in 0..len {
        let Some(element) = array_like_element(interp, module, &object, i)? else {
            continue;
        };
        let mapped = call_cb(interp, module, &cb, &object, element, i, this_arg.clone())?;
        create_index_data_property_or_throw(interp, module, &result, i, mapped)?;
    }
    Ok(NativeResult::Value(result))
}

pub fn arr_filter(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let result = array_species_create(interp, module, &object, 0)?;
    let mut to = 0;
    for i in 0..len {
        let Some(element) = array_like_element(interp, module, &object, i)? else {
            continue;
        };
        let keep = call_cb(
            interp,
            module,
            &cb,
            &object,
            element.clone(),
            i,
            this_arg.clone(),
        )?;
        if is_truthy(&keep) {
            create_index_data_property_or_throw(interp, module, &result, to, element)?;
            to += 1;
        }
    }
    Ok(NativeResult::Value(result))
}

pub fn arr_for_each(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    for i in 0..len {
        let Some(element) = array_like_element(interp, module, &object, i)? else {
            continue;
        };
        call_cb(interp, module, &cb, &object, element, i, this_arg.clone())?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn arr_reduce(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    arr_reduce_direction(interp, module, this, args, false)
}

pub fn arr_reduce_right(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    arr_reduce_direction(interp, module, this, args, true)
}

pub fn arr_reduce_direction(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    from_right: bool,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let has_init = args.len() > 1;
    let mut acc = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut cursor = if from_right { len as i128 - 1 } else { 0 };
    let step = if from_right { -1 } else { 1 };
    let in_range = |index: i128| index >= 0 && index < len as i128;
    if !has_init {
        let mut found = false;
        while in_range(cursor) {
            if let Some(element) = array_like_element(interp, module, &object, cursor as usize)? {
                acc = element;
                cursor += step;
                found = true;
                break;
            }
            cursor += step;
        }
        if !found {
            return Err(InterpError::Throw(type_error_value(
                "Reduce of empty array with no initial value",
            )));
        }
    }
    while in_range(cursor) {
        let index = cursor as usize;
        cursor += step;
        let Some(element) = array_like_element(interp, module, &object, index)? else {
            continue;
        };
        acc = interp.call_value(
            module,
            cb.clone(),
            vec![acc, element, array_length_value(index), object.clone()],
            Value::undefined(),
        )?;
    }
    Ok(NativeResult::Value(acc))
}

pub fn arr_find_cb(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    for i in 0..len {
        let elt = interp.get_property_value(module, &object, &array_index_value(i), &object)?;
        let found = call_cb(
            interp,
            module,
            &cb,
            &object,
            elt.clone(),
            i,
            this_arg.clone(),
        )?;
        if is_truthy(&found) {
            return Ok(NativeResult::Value(elt));
        }
    }
    Ok(NativeResult::Value(Value::undefined()))
}

/// `some` (find_any=true: stop on first truthy) and `every` (find_any=false:
/// stop on first falsy) share this shape.
pub fn arr_some_every(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    is_every: bool,
) -> Result<NativeResult, InterpError> {
    let (object, len) = array_like_object_and_length(interp, module, this)?;
    let cb = require_array_callback(
        interp,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let this_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let default = is_every; // every([]) = true, some([]) = false
    for i in 0..len {
        let Some(element) = array_like_element(interp, module, &object, i)? else {
            continue;
        };
        let r = call_cb(interp, module, &cb, &object, element, i, this_arg.clone())?;
        let truthy = is_truthy(&r);
        if is_every && !truthy {
            return Ok(NativeResult::Value(Value::boolean(false)));
        }
        if !is_every && truthy {
            return Ok(NativeResult::Value(Value::boolean(true)));
        }
    }
    Ok(NativeResult::Value(Value::boolean(default)))
}


// ---- global builtins ------------------------------------------------------

/// Install iterator and collection intrinsics on the real per-realm
/// prototypes: `%ArrayPrototype%` gets the array-dispatch iterator and
/// `%StringPrototype%` gets the string-dispatch iterator. They must NOT live
/// on `%ObjectPrototype%` — otherwise every ordinary object inherits them and
/// a non-iterable receiver's TypeError is raised *inside* the dispatch native,
/// from where it escapes an enclosing `try/catch`. With them on their own
/// prototypes, `GetMethod(Symbol.iterator)` returns `undefined` for ordinary
/// objects, so `get_iterator_record` raises the "not iterable" TypeError in VM
/// code, which correctly enters the current frame's handler.
/// Install a real non-enumerable `%ArrayPrototype%.toString` (join ",") on the
/// realm's array prototype so it shadows the generic `%ObjectPrototype%.toString`
/// during ToPrimitive. Called once from the realm bootstrap.
pub fn install_array_prototype_methods(array_proto: &JsObject, realm: &js_runtime::Realm) {
    let method = |name, id, length| native_method(realm, name, id, length);
    let mut prototype = array_proto.borrow_mut();
    prototype.insert_string_property(
        "toString".to_string(),
        PropertyDescriptor::Data {
            value: method("toString", id::ARRAY_PROTO_TO_STRING, 0),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    prototype.insert_string_property(
        "splice".to_string(),
        PropertyDescriptor::Data {
            value: method("splice", id::ARRAY_PROTO_SPLICE, 2),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    prototype.insert_string_property(
        "slice".to_string(),
        PropertyDescriptor::Data {
            value: method("slice", id::ARR_SLICE, 2),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    for (name, native, length) in [
        ("push", id::ARR_PUSH, 1),
        ("pop", id::ARR_POP, 0),
        ("shift", id::ARR_SHIFT, 0),
        ("unshift", id::ARR_UNSHIFT, 1),
        ("join", id::ARR_JOIN, 1),
        ("reverse", id::ARR_REVERSE, 0),
        ("sort", id::ARR_SORT, 1),
        ("toLocaleString", id::ARR_TO_LOCALE_STRING, 0),
        ("concat", id::ARR_CONCAT, 1),
        ("indexOf", id::ARR_INDEX_OF, 1),
        ("lastIndexOf", id::ARR_LAST_INDEX_OF, 1),
        ("map", id::ARR_MAP, 1),
        ("filter", id::ARR_FILTER, 1),
        ("forEach", id::ARR_FOR_EACH, 1),
        ("reduce", id::ARR_REDUCE, 1),
        ("reduceRight", id::ARR_REDUCE_RIGHT, 1),
        ("some", id::ARR_SOME, 1),
        ("every", id::ARR_EVERY, 1),
        ("at", id::ARR_AT, 1),
        ("copyWithin", id::ARR_COPY_WITHIN, 2),
        ("fill", id::ARR_FILL, 1),
        ("find", id::ARR_FIND, 1),
        ("findIndex", id::ARR_FIND_INDEX, 1),
        ("findLast", id::ARR_FIND_LAST, 1),
        ("findLastIndex", id::ARR_FIND_LAST_INDEX, 1),
        ("flat", id::ARR_FLAT, 0),
        ("flatMap", id::ARR_FLAT_MAP, 1),
        ("includes", id::ARR_INCLUDES, 1),
        ("toReversed", id::ARR_TO_REVERSED, 0),
        ("toSorted", id::ARR_TO_SORTED, 1),
        ("toSpliced", id::ARR_TO_SPLICED, 2),
        ("with", id::ARR_WITH, 2),
    ] {
        prototype.insert_string_property(
            name.into(),
            PropertyDescriptor::Data {
                value: method(name, native, length),
                attr: Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    // @@unscopables (§23.1.3.41): a null-prototype object whose own true-valued
    // names are hidden from `with`-statement lookup on Array binding objects.
    let unscopable_list = js_runtime::object::ObjectData::new_handle();
    {
        let mut list = unscopable_list.borrow_mut();
        for name in [
            "at",
            "copyWithin",
            "entries",
            "fill",
            "find",
            "findIndex",
            "findLast",
            "findLastIndex",
            "flat",
            "flatMap",
            "includes",
            "keys",
            "toReversed",
            "toSorted",
            "toSpliced",
            "values",
        ] {
            list.insert_string_property(
                name.to_string(),
                PropertyDescriptor::Data {
                    value: Value::boolean(true),
                    attr: Attribute {
                        writable: true,
                        enumerable: true,
                        configurable: true,
                    },
                },
            );
        }
    }
    prototype.insert_symbol_property(
        js_runtime::value::JsSymbol::unscopables().id,
        PropertyDescriptor::Data {
            value: Value::object(unscopable_list),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
}
