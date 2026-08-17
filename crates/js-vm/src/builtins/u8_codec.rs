//! Uint8Array base64/hex 编解码（ES2025 fromBase64/setFromBase64 等）（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// `FromBase64`'s `lastChunkHandling` option.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LastChunkHandling {
    Loose,
    Strict,
    StopBeforePartial,
}

/// The shared `FromBase64`/`FromHex` record: `[[Read]]` (UTF-16 code units
/// consumed), `[[Bytes]]` and `[[Error]]`.
pub struct FromBytesRecord {
    read: usize,
    bytes: Vec<u8>,
    error: bool,
}

/// SkipAsciiWhitespace: TAB, LF, FF, CR, SPACE only (NBSP and the Unicode
/// space family stay illegal, unlike IsStringWellFormedUnicode whitespace).
pub fn skip_ascii_whitespace(units: &[u16], mut index: usize) -> usize {
    while index < units.len() {
        match units[index] {
            0x0009 | 0x000A | 0x000C | 0x000D | 0x0020 => index += 1,
            _ => return index,
        }
    }
    index
}

/// Map one validated base64/base64url code unit to its 6-bit value. Returns
/// `None` for anything outside the requested alphabet (for `base64url` the
/// standard `+`/`/` are rejected and `-`/`_` accepted).
pub fn base64_sextet(unit: u16, url: bool) -> Option<u8> {
    match unit {
        0x41..=0x5A => Some((unit - 0x41) as u8),
        0x61..=0x7A => Some((unit - 0x61 + 26) as u8),
        0x30..=0x39 => Some((unit - 0x30 + 52) as u8),
        0x2B if !url => Some(62),
        0x2D if url => Some(62),
        0x2F if !url => Some(63),
        0x5F if url => Some(63),
        _ => None,
    }
}

/// DecodeBase64Chunk: `chunk[..chunk_length]` holds validated sextets; a
/// 2-char chunk decodes to 1 byte and a 3-char chunk to 2 bytes, with the
/// leftover bits optionally required to be zero (`throwOnExtraBits`).
/// `Err(())` is the spec's SyntaxError.
pub fn decode_base64_chunk(
    chunk: [u8; 4],
    chunk_length: usize,
    throw_on_extra_bits: bool,
) -> Result<Vec<u8>, ()> {
    // A short chunk's trailing slots may hold stale sextets from a previous
    // chunk (the caller only fills `chunk_length` entries and never clears the
    // rest). Zero them so the padding bits are genuinely zero — otherwise a
    // strict decode sees spurious non-zero padding bits and rejects a valid
    // input like `Zg==`.
    let mut c = chunk;
    for slot in c.iter_mut().skip(chunk_length) {
        *slot = 0;
    }
    let bits = (c[0] as u32) << 18 | (c[1] as u32) << 12 | (c[2] as u32) << 6 | c[3] as u32;
    let bytes = [(bits >> 16) as u8, (bits >> 8) as u8, bits as u8];
    match chunk_length {
        2 => {
            if throw_on_extra_bits && bytes[1] != 0 {
                return Err(());
            }
            Ok(vec![bytes[0]])
        }
        3 => {
            if throw_on_extra_bits && bytes[2] != 0 {
                return Err(());
            }
            Ok(vec![bytes[0], bytes[1]])
        }
        _ => Ok(bytes.to_vec()),
    }
}

/// FromBase64 (string, alphabet, lastChunkHandling [, maxLength]). `read` is
/// only advanced past chunks whose bytes were fully decoded, so
/// `stop-before-partial` and the `maxLength` early exits report the start of
/// the unconsumed remainder.
pub fn from_base64(
    units: &[u16],
    url: bool,
    handling: LastChunkHandling,
    max_length: usize,
) -> FromBytesRecord {
    let length = units.len();
    let mut bytes: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4];
    let mut chunk_length = 0usize;
    let mut read = 0usize;
    let mut index = 0usize;
    let error = |read: usize, bytes: Vec<u8>| FromBytesRecord {
        read,
        bytes,
        error: true,
    };
    if max_length == 0 {
        return FromBytesRecord {
            read: 0,
            bytes,
            error: false,
        };
    }
    loop {
        index = skip_ascii_whitespace(units, index);
        if index == length {
            if chunk_length > 0 {
                match handling {
                    LastChunkHandling::StopBeforePartial => {
                        return FromBytesRecord {
                            read,
                            bytes,
                            error: false,
                        };
                    }
                    LastChunkHandling::Loose => {
                        if chunk_length == 1 {
                            return error(read, bytes);
                        }
                        let tail_bytes = if chunk_length == 2 { 1 } else { 2 };
                        if bytes.len() + tail_bytes > max_length {
                            return FromBytesRecord {
                                read,
                                bytes,
                                error: false,
                            };
                        }
                        match decode_base64_chunk(chunk, chunk_length, false) {
                            Ok(mut more) => bytes.append(&mut more),
                            Err(()) => return error(read, bytes),
                        }
                    }
                    LastChunkHandling::Strict => return error(read, bytes),
                }
            }
            return FromBytesRecord {
                read: length,
                bytes,
                error: false,
            };
        }
        let unit = units[index];
        index += 1;
        if unit == b'=' as u16 {
            // Padding terminates the input; only a 3+1 or 2+2 tail is valid.
            if chunk_length < 2 {
                return error(read, bytes);
            }
            index = skip_ascii_whitespace(units, index);
            if chunk_length == 2 {
                if index == length {
                    // One '=' after 2 data chars decodes nothing: half a byte
                    // of padding is missing.
                    return match handling {
                        LastChunkHandling::StopBeforePartial => FromBytesRecord {
                            read,
                            bytes,
                            error: false,
                        },
                        _ => error(read, bytes),
                    };
                }
                if units[index] == b'=' as u16 {
                    index = skip_ascii_whitespace(units, index + 1);
                }
            }
            if index < length {
                return error(read, bytes);
            }
            let throw_on_extra_bits = handling == LastChunkHandling::Strict;
            // A padded tail (2-char → 1 byte, 3-char → 2 bytes) must also fit
            // within `maxLength`; if it would overflow, stop before it.
            let tail_bytes = if chunk_length == 2 { 1 } else { 2 };
            if bytes.len() + tail_bytes > max_length {
                return FromBytesRecord {
                    read,
                    bytes,
                    error: false,
                };
            }
            return match decode_base64_chunk(chunk, chunk_length, throw_on_extra_bits) {
                Ok(mut more) => {
                    bytes.append(&mut more);
                    FromBytesRecord {
                        read: length,
                        bytes,
                        error: false,
                    }
                }
                Err(()) => error(read, bytes),
            };
        }
        let Some(sextet) = base64_sextet(unit, url) else {
            return error(read, bytes);
        };
        chunk[chunk_length] = sextet;
        chunk_length += 1;
        if chunk_length == 4 {
            // A complete 4-char chunk decodes to 3 bytes. If those bytes would
            // exceed `maxLength`, stop before this chunk (the spec's early
            // exit) — the read count points at the unconsumed remainder.
            if bytes.len() + 3 > max_length {
                return FromBytesRecord {
                    read,
                    bytes,
                    error: false,
                };
            }
            match decode_base64_chunk(chunk, 4, false) {
                Ok(mut more) => bytes.append(&mut more),
                Err(()) => return error(read, bytes),
            }
            chunk_length = 0;
            read = index;
            if bytes.len() == max_length {
                return FromBytesRecord {
                    read,
                    bytes,
                    error: false,
                };
            }
        }
    }
}

/// FromHex (string [, maxLength]). Odd-length input fails before any byte is
/// produced; a non-hexit pair fails at its own offset, keeping earlier bytes.
pub fn from_hex(units: &[u16], max_length: usize) -> FromBytesRecord {
    fn hex_value(unit: u16) -> Option<u8> {
        match unit {
            0x30..=0x39 => Some((unit - 0x30) as u8),
            0x41..=0x46 => Some((unit - 0x41 + 10) as u8),
            0x61..=0x66 => Some((unit - 0x61 + 10) as u8),
            _ => None,
        }
    }
    let length = units.len();
    let mut bytes: Vec<u8> = Vec::new();
    let mut read = 0usize;
    if length % 2 != 0 {
        return FromBytesRecord {
            read,
            bytes,
            error: true,
        };
    }
    while read < length && bytes.len() < max_length {
        let (hi, lo) = (hex_value(units[read]), hex_value(units[read + 1]));
        match (hi, lo) {
            (Some(hi), Some(lo)) => {
                bytes.push(hi * 16 + lo);
                read += 2;
            }
            _ => {
                return FromBytesRecord {
                    read,
                    bytes,
                    error: true,
                }
            }
        }
    }
    FromBytesRecord {
        read,
        bytes,
        error: false,
    }
}

/// ValidateUint8Array: the receiver must be a typed array of exactly the
/// Uint8Array kind with an in-bounds (non-detached) view. `write` additionally
/// rejects immutable backing buffers, mirroring ValidateTypedArray(~write~)
/// — before any argument coercion, so option getters never observe an
/// incompatible receiver.
/// RequireInternalSlot + kind check only: the receiver must be a Uint8Array
/// instance, but no detachedness/length validation — callers that read options
/// (whose getters may detach the buffer) must re-check `current_length()`
/// after the side-effects, per the base64/hex algorithms.
pub fn require_uint8_array(this: &Value) -> Result<TypedArrayData, InterpError> {
    let view = crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().typed_array().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Receiver must be a Uint8Array instance",
            ))
        })?;
    if view.kind != TypedArrayKind::Uint8 {
        return Err(InterpError::Throw(type_error_value(
            "Receiver must be a Uint8Array instance",
        )));
    }
    Ok(view)
}

pub fn validate_uint8_array(this: &Value, write: bool) -> Result<(TypedArrayData, usize), InterpError> {
    let view = require_uint8_array(this)?;
    let length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("TypedArray is detached or out of bounds"))
    })?;
    if write && view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable buffer",
        )));
    }
    Ok((view, length))
}

/// GetUint8ArrayBytes: the len bytes at the view's byteOffset.
pub fn get_uint8_array_bytes(view: &TypedArrayData, length: usize) -> Vec<u8> {
    let storage = view.storage.borrow();
    storage.bytes[view.byte_offset..view.byte_offset + length].to_vec()
}

/// SetUint8ArrayBytes: write decoded bytes at the view's byteOffset.
pub fn set_uint8_array_bytes(view: &TypedArrayData, bytes: &[u8]) {
    let mut storage = view.storage.borrow_mut();
    storage.bytes[view.byte_offset..view.byte_offset + bytes.len()].copy_from_slice(bytes);
}

/// The `alphabet` option: `undefined` (or absent) selects the standard
/// alphabet; anything but the exact strings "base64"/"base64url" is a
/// TypeError (a String *wrapper* object fails the SameValue comparison).
pub fn read_alphabet_option(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    opts: Option<&Value>,
) -> Result<bool, InterpError> {
    let Some(opts) = opts else {
        return Ok(false);
    };
    let alphabet =
        interp.get_property_value(module, opts, &Value::string("alphabet"), opts)?;
    if matches!(alphabet.data(), ValueData::Undefined) {
        return Ok(false);
    }
    match alphabet.data() {
        ValueData::String(value) if value.as_str() == "base64url" => Ok(true),
        ValueData::String(value) if value.as_str() == "base64" => Ok(false),
        _ => Err(InterpError::Throw(type_error_value(
            "alphabet must be \"base64\" or \"base64url\"",
        ))),
    }
}

/// The `lastChunkHandling` option, with the same exact-string rule.
pub fn read_last_chunk_handling(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    opts: Option<&Value>,
) -> Result<LastChunkHandling, InterpError> {
    let Some(opts) = opts else {
        return Ok(LastChunkHandling::Loose);
    };
    let value = interp.get_property_value(module, opts, &Value::string("lastChunkHandling"), opts)?;
    if matches!(value.data(), ValueData::Undefined) {
        return Ok(LastChunkHandling::Loose);
    }
    match value.data() {
        ValueData::String(value) => match value.as_str() {
            "loose" => Ok(LastChunkHandling::Loose),
            "strict" => Ok(LastChunkHandling::Strict),
            "stop-before-partial" => Ok(LastChunkHandling::StopBeforePartial),
            _ => Err(InterpError::Throw(type_error_value(
                "lastChunkHandling must be \"loose\", \"strict\", or \"stop-before-partial\"",
            ))),
        },
        _ => Err(InterpError::Throw(type_error_value(
            "lastChunkHandling must be \"loose\", \"strict\", or \"stop-before-partial\"",
        ))),
    }
}

/// Uint8Array.prototype.toBase64 ([options]).
pub fn u8_to_base64(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let view = require_uint8_array(this)?;
    let opts = get_options_object(interp, module, args.first())?;
    let url = read_alphabet_option(interp, module, opts)?;
    let omit_padding = match opts {
        None => false,
        Some(opts) => interp
            .get_property_value(module, opts, &Value::string("omitPadding"), opts)?
            .to_boolean(),
    };
    // GetUint8ArrayBytes runs after the option reads: an `alphabet` getter
    // that detaches the receiver must be reflected — re-read the length so a
    // detached/out-of-bounds view throws TypeError instead of slicing an empty
    // backing store.
    let length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("TypedArray is detached or out of bounds"))
    })?;
    let bytes = get_uint8_array_bytes(&view, length);
    let alphabet: &[u8; 64] = if url {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    } else {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    };
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let b = [group[0], *group.get(1).unwrap_or(&0), *group.get(2).unwrap_or(&0)];
        out.push(alphabet[(b[0] >> 2) as usize] as char);
        out.push(alphabet[(((b[0] & 0x03) << 4) | (b[1] >> 4)) as usize] as char);
        match group.len() {
            1 => {
                if !omit_padding {
                    out.push_str("==");
                }
            }
            2 => {
                out.push(alphabet[(((b[1] & 0x0F) << 2) | (b[2] >> 6)) as usize] as char);
                if !omit_padding {
                    out.push('=');
                }
            }
            _ => {
                out.push(alphabet[(((b[1] & 0x0F) << 2) | (b[2] >> 6)) as usize] as char);
                out.push(alphabet[(b[2] & 0x3F) as usize] as char);
            }
        }
    }
    Ok(NativeResult::Value(Value::string(out)))
}

/// Uint8Array.prototype.toHex ().
pub fn u8_to_hex(this: &Value) -> Result<NativeResult, InterpError> {
    let (view, length) = validate_uint8_array(this, false)?;
    let bytes = get_uint8_array_bytes(&view, length);
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    Ok(NativeResult::Value(Value::string(out)))
}

/// AllocateUint8Array + copy: the result of `fromBase64`/`fromHex` is always
/// a plain %Uint8Array% (never a species/subclass).
pub fn uint8_array_from_bytes(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    bytes: Vec<u8>,
) -> Result<Value, InterpError> {
    let target = typed_array_from_values(
        interp,
        module,
        TypedArrayKind::Uint8,
        bytes.len(),
        Vec::new(),
    )?;
    if let Some(view) = crate::interp::obj_as_object(&target)
        .and_then(|object| object.borrow().typed_array().cloned())
    {
        set_uint8_array_bytes(&view, &bytes);
    }
    Ok(target)
}

pub fn string_argument_units(value: Option<&Value>) -> Option<&[u16]> {
    match value.map(|value| value.data()) {
        Some(ValueData::String(value)) => Some(value.code_units()),
        _ => None,
    }
}

/// Uint8Array.fromBase64 (string [, options]).
pub fn u8_from_base64(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let units = string_argument_units(args.first())
        .ok_or_else(|| InterpError::Throw(type_error_value("string must be a String")))?;
    let opts = get_options_object(interp, module, args.get(1))?;
    let url = read_alphabet_option(interp, module, opts)?;
    let handling = read_last_chunk_handling(interp, module, opts)?;
    let record = from_base64(units, url, handling, usize::MAX);
    if record.error {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("invalid base64 string")],
            "SyntaxError",
        )));
    }
    Ok(NativeResult::Value(uint8_array_from_bytes(
        interp, module, record.bytes,
    )?))
}

/// Uint8Array.fromHex (string).
pub fn u8_from_hex(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let units = string_argument_units(args.first())
        .ok_or_else(|| InterpError::Throw(type_error_value("string must be a String")))?;
    let record = from_hex(units, usize::MAX);
    if record.error {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("invalid hex string")],
            "SyntaxError",
        )));
    }
    Ok(NativeResult::Value(uint8_array_from_bytes(
        interp, module, record.bytes,
    )?))
}

/// The `{ read, written }` result object of the two `setFrom*` methods.
pub fn make_read_written_record(interp: &Interpreter, read: usize, written: usize) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    object.borrow_mut().proto = interp.object_prototype();
    object.borrow_mut().insert_string_property(
        "read".into(),
        js_runtime::object::PropertyDescriptor::data(Value::number(read as f64)),
    );
    object.borrow_mut().insert_string_property(
        "written".into(),
        js_runtime::object::PropertyDescriptor::data(Value::number(written as f64)),
    );
    Value::object(object)
}

/// Uint8Array.prototype.setFromBase64 (string [, options]).
pub fn u8_set_from_base64(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let view = require_uint8_array(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable buffer",
        )));
    }
    let units = string_argument_units(args.first())
        .ok_or_else(|| InterpError::Throw(type_error_value("string must be a String")))?;
    let opts = get_options_object(interp, module, args.get(1))?;
    let url = read_alphabet_option(interp, module, opts)?;
    let handling = read_last_chunk_handling(interp, module, opts)?;
    // ValidateTypedArray runs after the option reads (an option getter may
    // detach the buffer), before the string is decoded into the store.
    let length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("TypedArray is detached or out of bounds"))
    })?;
    let record = from_base64(units, url, handling, length);
    let written = record.bytes.len();
    set_uint8_array_bytes(&view, &record.bytes);
    if record.error {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("invalid base64 string")],
            "SyntaxError",
        )));
    }
    Ok(NativeResult::Value(make_read_written_record(
        interp, record.read, written,
    )))
}

/// Uint8Array.prototype.setFromHex (string).
pub fn u8_set_from_hex(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let view = require_uint8_array(this)?;
    if view.storage.borrow().immutable {
        return Err(InterpError::Throw(type_error_value(
            "cannot write to an immutable buffer",
        )));
    }
    let units = string_argument_units(args.first())
        .ok_or_else(|| InterpError::Throw(type_error_value("string must be a String")))?;
    let length = view.current_length().ok_or_else(|| {
        InterpError::Throw(type_error_value("TypedArray is detached or out of bounds"))
    })?;
    let record = from_hex(units, length);
    let written = record.bytes.len();
    set_uint8_array_bytes(&view, &record.bytes);
    if record.error {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("invalid hex string")],
            "SyntaxError",
        )));
    }
    Ok(NativeResult::Value(make_read_written_record(
        interp, record.read, written,
    )))
}

// ============================================================================
// Array.fromAsync (spec: ArrayFromAsync). Driven as a native promise-chain
// state machine: every `await v` becomes `PromiseResolve(%Promise%,
// v).then(resume, resumeRejected)` — the exact abstract operation an async
// function performs — so call order and microtask granularity match a real
// async method. All synchronous-prologue abrupt completions (mapper check,
// @@asyncIterator/@@iterator Gets, length Get, Construct) reject the result
// promise, as in any async function.
// ============================================================================
