//! ArrayBuffer/SharedArrayBuffer/DataView（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


pub fn array_buffer_storage(this: &Value) -> Result<js_runtime::object::ArrayBufferStore, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().array_buffer().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "ArrayBuffer accessor receiver has no ArrayBuffer internal slots",
            ))
        })
}

pub fn array_buffer_slot_getter(this: &Value, slot: &str) -> Result<NativeResult, InterpError> {
    let storage = array_buffer_storage(this)?;
    let storage = storage.borrow();
    if storage.shared {
        return Err(InterpError::Throw(type_error_value(
            "ArrayBuffer accessor receiver is a SharedArrayBuffer",
        )));
    }
    let value = match slot {
        "byteLength" => Value::number(if storage.detached {
            0.0
        } else {
            storage.bytes.len() as f64
        }),
        "maxByteLength" => Value::number(if storage.detached {
            0.0
        } else {
            storage.max_byte_length.unwrap_or(storage.bytes.len()) as f64
        }),
        "resizable" => Value::boolean(storage.max_byte_length.is_some()),
        "immutable" => Value::boolean(storage.immutable),
        "detached" => Value::boolean(storage.detached),
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(value))
}

pub fn array_buffer_resize(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let storage = array_buffer_storage(this)?;
    {
        let data = storage.borrow();
        if data.shared || data.immutable || data.max_byte_length.is_none() {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer is not resizable",
            )));
        }
    }
    let new_length = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let data = storage.borrow();
    if data.detached {
        return Err(InterpError::Throw(type_error_value(
            "cannot resize a detached ArrayBuffer",
        )));
    }
    let max_byte_length = data.max_byte_length.unwrap();
    drop(data);
    if new_length > max_byte_length {
        return Err(InterpError::Throw(range_error_value(
            "new ArrayBuffer length exceeds maxByteLength",
        )));
    }
    let mut data = storage.borrow_mut();
    if new_length > data.bytes.len() {
        let additional = new_length - data.bytes.len();
        data.bytes
            .try_reserve_exact(additional)
            .map_err(|_| InterpError::Throw(range_error_value("ArrayBuffer resize failed")))?;
    }
    data.bytes.resize(new_length, 0);
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn shared_array_buffer_slot_getter(this: &Value, slot: &str) -> Result<NativeResult, InterpError> {
    let storage = array_buffer_storage(this)?;
    let storage = storage.borrow();
    if !storage.shared {
        return Err(InterpError::Throw(type_error_value(
            "SharedArrayBuffer accessor receiver is not shared",
        )));
    }
    let value = match slot {
        "byteLength" => Value::number(storage.bytes.len() as f64),
        "maxByteLength" => {
            Value::number(storage.max_byte_length.unwrap_or(storage.bytes.len()) as f64)
        }
        "growable" => Value::boolean(storage.max_byte_length.is_some()),
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(value))
}

pub fn shared_array_buffer_grow(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let storage = array_buffer_storage(this)?;
    {
        let data = storage.borrow();
        if !data.shared || data.max_byte_length.is_none() {
            return Err(InterpError::Throw(type_error_value(
                "SharedArrayBuffer is not growable",
            )));
        }
    }
    let new_length = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let data = storage.borrow();
    let current_length = data.bytes.len();
    let max_byte_length = data.max_byte_length.unwrap();
    drop(data);
    if new_length < current_length || new_length > max_byte_length {
        return Err(InterpError::Throw(range_error_value(
            "new SharedArrayBuffer length is outside the growable range",
        )));
    }
    let mut data = storage.borrow_mut();
    if new_length > data.bytes.len() {
        let additional = new_length - data.bytes.len();
        data.bytes
            .try_reserve_exact(additional)
            .map_err(|_| InterpError::Throw(range_error_value("SharedArrayBuffer grow failed")))?;
        data.bytes.resize(new_length, 0);
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn nonshared_array_buffer_storage(
    this: &Value,
) -> Result<js_runtime::object::ArrayBufferStore, InterpError> {
    let storage = array_buffer_storage(this)?;
    {
        let data = storage.borrow();
        if data.shared {
            return Err(InterpError::Throw(type_error_value(
                "operation requires an ArrayBuffer, not a SharedArrayBuffer",
            )));
        }
    }
    Ok(storage)
}

/// `$262.detachArrayBuffer(arrayBuffer)` — the Test262 host hook for
/// DetachArrayBuffer (§25.1.6.3). Detaches a non-shared ArrayBuffer: clears the
/// backing store and marks it detached so every view reports length 0 and
/// subsequent element access throws. The `[[ArrayBufferMaxByteLength]]` slot is
/// preserved — `IsResizableArrayBuffer` still returns true for a detached
/// resizable buffer. Shared buffers are rejected (a SAB cannot be detached).
pub fn test262_detach_array_buffer(this: &Value, args: &[Value]) -> Result<NativeResult, InterpError> {
    let arg = args.first().cloned().unwrap_or_else(Value::undefined);
    let storage = nonshared_array_buffer_storage(&arg)?;
    {
        let mut data = storage.borrow_mut();
        if data.detached {
            // Detaching an already-detached buffer is a no-op.
            return Ok(NativeResult::Value(Value::undefined()));
        }
        data.bytes.clear();
        data.detached = true;
    }
    let _ = this;
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn validate_transfer_source(
    storage: &js_runtime::object::ArrayBufferStore,
) -> Result<(), InterpError> {
    let data = storage.borrow();
    if data.detached {
        return Err(InterpError::Throw(type_error_value(
            "operation requires a non-detached ArrayBuffer",
        )));
    }
    if data.immutable {
        return Err(InterpError::Throw(type_error_value(
            "operation requires a mutable ArrayBuffer",
        )));
    }
    Ok(())
}

pub fn array_buffer_transfer_length(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    source: &js_runtime::object::ArrayBufferStore,
    args: &[Value],
) -> Result<usize, InterpError> {
    match args.first() {
        None => Ok(source.borrow().bytes.len()),
        Some(value) if value.is_undefined() => Ok(source.borrow().bytes.len()),
        Some(value) => interp.to_index_value(module, value.clone()),
    }
}

pub fn array_buffer_transfer_to_immutable(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = nonshared_array_buffer_storage(this)?;
    let new_length = array_buffer_transfer_length(interp, module, &source, args)?;
    validate_transfer_source(&source)?;
    let (target, target_storage) = array_buffer_object(
        new_length,
        None,
        interp.array_buffer_prototype(),
        false,
        false,
    )?;
    {
        let source_data = source.borrow();
        let count = source_data.bytes.len().min(new_length);
        target_storage.borrow_mut().bytes[..count].copy_from_slice(&source_data.bytes[..count]);
    }
    target_storage.borrow_mut().immutable = true;
    {
        let mut source = source.borrow_mut();
        source.bytes.clear();
        source.detached = true;
        source.max_byte_length = None;
    }
    Ok(NativeResult::Value(target))
}

pub fn array_buffer_transfer(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    preserve_resizability: bool,
) -> Result<NativeResult, InterpError> {
    let source = nonshared_array_buffer_storage(this)?;
    let new_length = array_buffer_transfer_length(interp, module, &source, args)?;
    validate_transfer_source(&source)?;
    let target_max_byte_length = if preserve_resizability {
        source.borrow().max_byte_length
    } else {
        None
    };
    if target_max_byte_length.is_some_and(|max| new_length > max) {
        return Err(InterpError::Throw(range_error_value(
            "new ArrayBuffer length exceeds maxByteLength",
        )));
    }
    let (target, target_storage) = array_buffer_object(
        new_length,
        target_max_byte_length,
        interp.array_buffer_prototype(),
        false,
        false,
    )?;
    {
        let source_data = source.borrow();
        let count = source_data.bytes.len().min(new_length);
        target_storage.borrow_mut().bytes[..count].copy_from_slice(&source_data.bytes[..count]);
    }
    {
        let mut source_data = source.borrow_mut();
        source_data.bytes.clear();
        source_data.detached = true;
        source_data.max_byte_length = None;
    }
    Ok(NativeResult::Value(target))
}

pub fn array_buffer_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = nonshared_array_buffer_storage(this)?;
    let source_length = {
        let data = source.borrow();
        if data.detached {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer.prototype.slice receiver is detached",
            )));
        }
        data.bytes.len()
    };
    let first = relative_index(
        to_integer_or_infinity(
            interp,
            module,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?,
        source_length,
    );
    let final_index = match args.get(1) {
        None => source_length,
        Some(value) if value.is_undefined() => source_length,
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            source_length,
        ),
    };
    let new_length = final_index.saturating_sub(first);

    let constructor =
        interp.get_property_value(module, this, &Value::string("constructor"), this)?;
    let species = if constructor.is_undefined() {
        Value::undefined()
    } else {
        if !constructor.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer constructor property is not an object",
            )));
        }
        interp.get_property_value(
            module,
            &constructor,
            &Value::symbol(js_runtime::value::JsSymbol::species()),
            &constructor,
        )?
    };
    let target = if species.is_undefined() || species.is_null() {
        array_buffer_object(
            new_length,
            None,
            interp.array_buffer_prototype(),
            false,
            false,
        )?
        .0
    } else {
        interp.construct_value(
            module,
            species.clone(),
            vec![Value::number(new_length as f64)],
            species,
        )?
    };
    let target_storage = array_buffer_storage(&target)?;
    {
        let target_data = target_storage.borrow();
        if target_data.shared
            || target_data.detached
            || target_data.immutable
            || target_data.bytes.len() < new_length
        {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer species returned an invalid buffer",
            )));
        }
    }
    if Rc::ptr_eq(&source, &target_storage) {
        return Err(InterpError::Throw(type_error_value(
            "ArrayBuffer species returned the source buffer",
        )));
    }
    let bytes = {
        let source_data = source.borrow();
        if source_data.detached {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer was detached during species construction",
            )));
        }
        if source_data.bytes.len() < final_index {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer shrank during species construction",
            )));
        }
        source_data.bytes[first..first + new_length].to_vec()
    };
    target_storage.borrow_mut().bytes[..new_length].copy_from_slice(&bytes);
    Ok(NativeResult::Value(target))
}

pub fn array_buffer_slice_to_immutable(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = array_buffer_storage(this)?;
    let source_length = {
        let data = source.borrow();
        if data.shared {
            return Err(InterpError::Throw(type_error_value(
                "sliceToImmutable receiver is a SharedArrayBuffer",
            )));
        }
        if data.detached {
            return Err(InterpError::Throw(type_error_value(
                "sliceToImmutable receiver is detached",
            )));
        }
        data.bytes.len()
    };
    let start = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let first = relative_index(start, source_length);
    let final_index = match args.get(1) {
        None => source_length,
        Some(value) if value.is_undefined() => source_length,
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            source_length,
        ),
    };
    let new_length = final_index.saturating_sub(first);
    let bytes = {
        let data = source.borrow();
        if data.detached {
            return Err(InterpError::Throw(type_error_value(
                "ArrayBuffer was detached while resolving slice bounds",
            )));
        }
        if data.bytes.len() < final_index {
            return Err(InterpError::Throw(range_error_value(
                "ArrayBuffer shrank below the resolved slice bound",
            )));
        }
        data.bytes[first..first + new_length].to_vec()
    };
    let (target, target_storage) = array_buffer_object(
        new_length,
        None,
        interp.array_buffer_prototype(),
        false,
        false,
    )?;
    target_storage.borrow_mut().bytes.copy_from_slice(&bytes);
    target_storage.borrow_mut().immutable = true;
    Ok(NativeResult::Value(target))
}

pub fn shared_array_buffer_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = array_buffer_storage(this)?;
    if !source.borrow().shared {
        return Err(InterpError::Throw(type_error_value(
            "SharedArrayBuffer.prototype.slice receiver is not shared",
        )));
    }
    let source_length = source.borrow().bytes.len();
    let start = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let first = relative_index(start, source_length);
    let end = match args.get(1) {
        None => source_length,
        Some(value) if value.is_undefined() => source_length,
        Some(value) => relative_index(
            to_integer_or_infinity(interp, module, value.clone())?,
            source_length,
        ),
    };
    let new_length = end.saturating_sub(first);

    let constructor =
        interp.get_property_value(module, this, &Value::string("constructor"), this)?;
    let species = if constructor.is_undefined() {
        Value::undefined()
    } else {
        if !constructor.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "SharedArrayBuffer constructor property is not an object",
            )));
        }
        interp.get_property_value(
            module,
            &constructor,
            &Value::symbol(js_runtime::value::JsSymbol::species()),
            &constructor,
        )?
    };
    let target = if species.is_undefined() || species.is_null() {
        array_buffer_object(
            new_length,
            None,
            interp.shared_array_buffer_prototype(),
            true,
            false,
        )?
        .0
    } else {
        interp.construct_value(
            module,
            species.clone(),
            vec![Value::number(new_length as f64)],
            species,
        )?
    };
    let target_storage = array_buffer_storage(&target)?;
    if !target_storage.borrow().shared {
        return Err(InterpError::Throw(type_error_value(
            "SharedArrayBuffer species did not create a shared buffer",
        )));
    }
    let same_buffer = match (
        crate::interp::obj_as_object(this),
        crate::interp::obj_as_object(&target),
    ) {
        (Some(source), Some(target)) => Gc::ptr_eq(source, target),
        _ => false,
    };
    if same_buffer || target_storage.borrow().bytes.len() < new_length {
        return Err(InterpError::Throw(type_error_value(
            "SharedArrayBuffer species returned an invalid buffer",
        )));
    }
    let bytes = source.borrow().bytes[first..first + new_length].to_vec();
    target_storage.borrow_mut().bytes[..new_length].copy_from_slice(&bytes);
    Ok(NativeResult::Value(target))
}

pub const MAX_ARRAY_BUFFER_BYTES: usize = 1 << 28;

pub fn array_buffer_object(
    byte_length: usize,
    max_byte_length: Option<usize>,
    prototype: Option<Value>,
    shared: bool,
    defer_host_limit: bool,
) -> Result<(Value, js_runtime::object::ArrayBufferStore), InterpError> {
    let exceeds_host_limit = byte_length > MAX_ARRAY_BUFFER_BYTES
        || max_byte_length.is_some_and(|max| max > MAX_ARRAY_BUFFER_BYTES);
    if exceeds_host_limit && !defer_host_limit {
        return Err(InterpError::Throw(range_error_value(
            "ArrayBuffer allocation exceeds the host limit",
        )));
    }
    let mut bytes = Vec::new();
    if !exceeds_host_limit {
        bytes
            .try_reserve_exact(byte_length)
            .map_err(|_| InterpError::Throw(range_error_value("ArrayBuffer allocation failed")))?;
        bytes.resize(byte_length, 0);
    }
    let storage = Rc::new(RefCell::new(ArrayBufferData {
        bytes,
        detached: false,
        immutable: false,
        shared,
        pending_allocation_error: exceeds_host_limit,
        max_byte_length,
    }));
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = if shared {
            "SharedArrayBuffer"
        } else {
            "ArrayBuffer"
        };
        data.proto = prototype;
        data.set_array_buffer(Some(storage.clone()));
    }
    Ok((Value::object(object), storage))
}

pub fn data_view_data(this: &Value) -> Result<js_runtime::object::DataViewData, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().data_view().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "DataView receiver has no DataView internal slots",
            ))
        })
}

pub fn data_view_slot_getter(this: &Value, slot: &str) -> Result<NativeResult, InterpError> {
    let view = data_view_data(this)?;
    let value = match slot {
        "buffer" => Value::object(view.viewed_buffer),
        "byteLength" => Value::number(view.current_byte_length().ok_or_else(|| {
            InterpError::Throw(type_error_value("DataView is detached or out of bounds"))
        })? as f64),
        "byteOffset" => {
            view.current_byte_length().ok_or_else(|| {
                InterpError::Throw(type_error_value("DataView is detached or out of bounds"))
            })?;
            Value::number(view.byte_offset as f64)
        }
        _ => unreachable!(),
    };
    Ok(NativeResult::Value(value))
}

#[derive(Clone, Copy, Debug)]
pub enum DataViewElement {
    Int8,
    Uint8,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float16,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

impl DataViewElement {
    fn byte_length(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
        }
    }

    fn is_bigint(self) -> bool {
        matches!(self, Self::BigInt64 | Self::BigUint64)
    }
}

pub fn data_view_element_from_native(native: u16) -> Option<(DataViewElement, bool)> {
    use id::*;
    Some(match native {
        DATA_VIEW_PROTO_GET_INT8 => (DataViewElement::Int8, false),
        DATA_VIEW_PROTO_GET_UINT8 => (DataViewElement::Uint8, false),
        DATA_VIEW_PROTO_GET_INT16 => (DataViewElement::Int16, false),
        DATA_VIEW_PROTO_GET_UINT16 => (DataViewElement::Uint16, false),
        DATA_VIEW_PROTO_GET_INT32 => (DataViewElement::Int32, false),
        DATA_VIEW_PROTO_GET_UINT32 => (DataViewElement::Uint32, false),
        DATA_VIEW_PROTO_GET_FLOAT16 => (DataViewElement::Float16, false),
        DATA_VIEW_PROTO_GET_FLOAT32 => (DataViewElement::Float32, false),
        DATA_VIEW_PROTO_GET_FLOAT64 => (DataViewElement::Float64, false),
        DATA_VIEW_PROTO_GET_BIGINT64 => (DataViewElement::BigInt64, false),
        DATA_VIEW_PROTO_GET_BIGUINT64 => (DataViewElement::BigUint64, false),
        DATA_VIEW_PROTO_SET_INT8 => (DataViewElement::Int8, true),
        DATA_VIEW_PROTO_SET_UINT8 => (DataViewElement::Uint8, true),
        DATA_VIEW_PROTO_SET_INT16 => (DataViewElement::Int16, true),
        DATA_VIEW_PROTO_SET_UINT16 => (DataViewElement::Uint16, true),
        DATA_VIEW_PROTO_SET_INT32 => (DataViewElement::Int32, true),
        DATA_VIEW_PROTO_SET_UINT32 => (DataViewElement::Uint32, true),
        DATA_VIEW_PROTO_SET_FLOAT16 => (DataViewElement::Float16, true),
        DATA_VIEW_PROTO_SET_FLOAT32 => (DataViewElement::Float32, true),
        DATA_VIEW_PROTO_SET_FLOAT64 => (DataViewElement::Float64, true),
        DATA_VIEW_PROTO_SET_BIGINT64 => (DataViewElement::BigInt64, true),
        DATA_VIEW_PROTO_SET_BIGUINT64 => (DataViewElement::BigUint64, true),
        _ => return None,
    })
}

pub fn data_view_get(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: DataViewElement,
) -> Result<NativeResult, InterpError> {
    let view = data_view_data(this)?;
    let index = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let length = view.current_byte_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("DataView is detached or out of bounds"))
    })?;
    let size = kind.byte_length();
    if index.checked_add(size).is_none_or(|end| end > length) {
        return Err(InterpError::Throw(range_error_value(
            "DataView byte offset is outside the view",
        )));
    }
    let start = view.byte_offset + index;
    let mut bytes = view.storage.borrow().bytes[start..start + size].to_vec();
    let little_endian = args.get(1).is_some_and(is_truthy);
    if !little_endian && size > 1 {
        bytes.reverse();
    }
    Ok(NativeResult::Value(decode_data_view_value(kind, &bytes)))
}

pub fn data_view_set(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: DataViewElement,
) -> Result<NativeResult, InterpError> {
    let view = data_view_data(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable ArrayBuffer",
        )));
    }
    let index = interp.to_index_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let value = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let mut bytes = encode_data_view_value(interp, module, kind, value)?;

    // Value conversion is observable and may resize the backing buffer. The
    // view validity and range checks therefore happen only after conversion.
    let length = view.current_byte_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("DataView is detached or out of bounds"))
    })?;
    let size = kind.byte_length();
    if index.checked_add(size).is_none_or(|end| end > length) {
        return Err(InterpError::Throw(range_error_value(
            "DataView byte offset is outside the view",
        )));
    }
    let little_endian = args.get(2).is_some_and(is_truthy);
    if !little_endian && size > 1 {
        bytes.reverse();
    }
    let start = view.byte_offset + index;
    view.storage.borrow_mut().bytes[start..start + size].copy_from_slice(&bytes);
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn decode_data_view_value(kind: DataViewElement, bytes: &[u8]) -> Value {
    match kind {
        DataViewElement::Int8 => Value::integer(i8::from_le_bytes([bytes[0]]) as i32),
        DataViewElement::Uint8 => Value::integer(bytes[0] as i32),
        DataViewElement::Int16 => Value::integer(i16::from_le_bytes([bytes[0], bytes[1]]) as i32),
        DataViewElement::Uint16 => Value::integer(u16::from_le_bytes([bytes[0], bytes[1]]) as i32),
        DataViewElement::Int32 => {
            Value::integer(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        DataViewElement::Uint32 => {
            Value::number(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64)
        }
        DataViewElement::Float16 => {
            Value::number(decode_float16(u16::from_le_bytes([bytes[0], bytes[1]])))
        }
        DataViewElement::Float32 => {
            Value::number(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64)
        }
        DataViewElement::Float64 => Value::number(f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        DataViewElement::BigInt64 => Value::bigint(js_runtime::value::JsBigInt(
            i64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ])
            .to_string(),
        )),
        DataViewElement::BigUint64 => Value::bigint(js_runtime::value::JsBigInt(
            u64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ])
            .to_string(),
        )),
    }
}

pub fn encode_data_view_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    kind: DataViewElement,
    value: Value,
) -> Result<Vec<u8>, InterpError> {
    if kind.is_bigint() {
        let numeric = coerce_typed_array_element(interp, module, TypedArrayKind::BigInt64, value)?;
        let ValueData::BigInt(bigint) = numeric.data() else {
            unreachable!("BigInt element conversion yielded a non-BigInt")
        };
        return Ok(bigint.low_u64().to_le_bytes().to_vec());
    }
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber yielded a non-Number"),
    };
    Ok(match kind {
        DataViewElement::Int8 | DataViewElement::Uint8 => vec![to_uint_n(number, 8) as u8],
        DataViewElement::Int16 | DataViewElement::Uint16 => {
            (to_uint_n(number, 16) as u16).to_le_bytes().to_vec()
        }
        DataViewElement::Int32 | DataViewElement::Uint32 => {
            (to_uint_n(number, 32) as u32).to_le_bytes().to_vec()
        }
        DataViewElement::Float16 => encode_float16(number).to_le_bytes().to_vec(),
        DataViewElement::Float32 => (number as f32).to_le_bytes().to_vec(),
        DataViewElement::Float64 => number.to_le_bytes().to_vec(),
        DataViewElement::BigInt64 | DataViewElement::BigUint64 => unreachable!(),
    })
}

pub fn to_uint_n(number: f64, bits: u32) -> u64 {
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    let modulo = (1u64 << bits) as f64;
    number.trunc().rem_euclid(modulo) as u64
}

pub fn decode_float16(bits: u16) -> f64 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = (bits >> 10) & 0x1f;
    let fraction = bits & 0x03ff;
    match exponent {
        0 if fraction == 0 => sign * 0.0,
        0 => sign * (fraction as f64) * 2f64.powi(-24),
        0x1f if fraction == 0 => sign * f64::INFINITY,
        0x1f => f64::NAN,
        _ => sign * (1.0 + fraction as f64 / 1024.0) * 2f64.powi(exponent as i32 - 15),
    }
}

pub fn encode_float16(number: f64) -> u16 {
    let sign = if number.is_sign_negative() { 0x8000 } else { 0 };
    let value = number.abs();
    if value.is_nan() {
        return sign | 0x7e00;
    }
    if value.is_infinite() {
        return sign | 0x7c00;
    }
    if value == 0.0 {
        return sign;
    }
    if value < 2f64.powi(-14) {
        let fraction = (value * 2f64.powi(24)).round_ties_even() as u16;
        return sign | fraction.min(0x0400);
    }
    let mut exponent = value.log2().floor() as i32;
    if exponent > 15 {
        return sign | 0x7c00;
    }
    let mut fraction = ((value / 2f64.powi(exponent) - 1.0) * 1024.0).round_ties_even() as u16;
    if fraction == 0x0400 {
        fraction = 0;
        exponent += 1;
        if exponent > 15 {
            return sign | 0x7c00;
        }
    }
    sign | (((exponent + 15) as u16) << 10) | fraction
}
