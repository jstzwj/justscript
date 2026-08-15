//! escape/unescape/encodeURI/decodeURI 家族（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// Annex B B.2.1.2 `escape`: percent-encode every code unit that is not
/// ASCII alphanumeric or one of `*@+-./_`, using `%uXXXX` above 255.
pub fn global_escape(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let mut out: Vec<u16> = Vec::with_capacity(input.len());
    for &c in input.code_units() {
        let keep = (c < 128 && (c as u8).is_ascii_alphanumeric())
            || matches!(c as u8, b'*' | b'@' | b'-' | b'+' | b'.' | b'/' | b'_');
        if keep {
            out.push(c);
        } else {
            out.push('%' as u16);
            let hex = format!("{c:X}");
            if c >= 256 {
                out.push('u' as u16);
                for _ in hex.len()..4 {
                    out.push('0' as u16);
                }
            } else {
                for _ in hex.len()..2 {
                    out.push('0' as u16);
                }
            }
            out.extend(hex.as_bytes().iter().map(|b| *b as u16));
        }
    }
    Ok(NativeResult::Value(Value::string(JsString::from_code_units(
        out,
    ))))
}

/// Annex B B.2.1.3 `unescape`: decode `%uXXXX` (four hex digits) and `%XX`
/// (two hex digits) sequences to single code units; any other `%` is literal.
pub fn global_unescape(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let units = input.code_units();
    let is_hex =
        |c: u16| (c < 128 && ((c as u8).is_ascii_digit() || (c as u8).is_ascii_hexdigit()));
    let hex_value = |c: u16| (c as u8 as char).to_digit(16).unwrap_or(0) as u16;
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        if units[i] == '%' as u16 {
            if i + 5 < units.len()
                && units[i + 1] == 'u' as u16
                && units[i + 2..i + 6].iter().all(|&c| is_hex(c))
            {
                let mut value = 0u16;
                for &c in &units[i + 2..i + 6] {
                    value = value * 16 + hex_value(c);
                }
                out.push(value);
                i += 6;
                continue;
            }
            if i + 2 < units.len() && units[i + 1..i + 3].iter().all(|&c| is_hex(c)) {
                let value = hex_value(units[i + 1]) * 16 + hex_value(units[i + 2]);
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(units[i]);
        i += 1;
    }
    Ok(NativeResult::Value(Value::string(JsString::from_code_units(
        out,
    ))))
}

pub fn uri_argument_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<JsString, InterpError> {
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    match primitive.data() {
        ValueData::String(string) => Ok(string.clone()),
        _ => crate::interp::to_string_of_primitive(&primitive).map(JsString::from),
    }
}

pub fn uri_error() -> InterpError {
    InterpError::Throw(error_ctor(&Value::undefined(), &[], "URIError"))
}

pub fn is_uri_unescaped(code_unit: u16, component: bool) -> bool {
    let ascii = u8::try_from(code_unit).ok();
    ascii.is_some_and(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
            || (!component
                && matches!(
                    byte,
                    b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b',' | b'#'
                ))
    })
}

pub fn is_uri_reserved(code_unit: u16) -> bool {
    u8::try_from(code_unit).ok().is_some_and(|byte| {
        matches!(
            byte,
            b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b',' | b'#'
        )
    })
}

pub fn push_percent_encoded(output: &mut Vec<u16>, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    output.push(b'%' as u16);
    output.push(HEX[(byte >> 4) as usize] as u16);
    output.push(HEX[(byte & 0x0f) as usize] as u16);
}

pub fn uri_encode(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    component: bool,
) -> Result<NativeResult, InterpError> {
    let input = uri_argument_string(interp, module, args)?;
    let units = input.code_units();
    let mut output = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        let first = units[index];
        if is_uri_unescaped(first, component) {
            output.push(first);
            index += 1;
            continue;
        }

        let scalar = if (0xd800..=0xdbff).contains(&first) {
            let Some(&second) = units.get(index + 1) else {
                return Err(uri_error());
            };
            if !(0xdc00..=0xdfff).contains(&second) {
                return Err(uri_error());
            }
            index += 2;
            0x10000 + (((first as u32 - 0xd800) << 10) | (second as u32 - 0xdc00))
        } else if (0xdc00..=0xdfff).contains(&first) {
            return Err(uri_error());
        } else {
            index += 1;
            first as u32
        };
        let character = char::from_u32(scalar).ok_or_else(uri_error)?;
        let mut bytes = [0u8; 4];
        for byte in character.encode_utf8(&mut bytes).bytes() {
            push_percent_encoded(&mut output, byte);
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(output),
    )))
}

pub fn hex_value(code_unit: u16) -> Option<u8> {
    match code_unit {
        value @ 0x30..=0x39 => Some((value - 0x30) as u8),
        value @ 0x41..=0x46 => Some((value - 0x41 + 10) as u8),
        value @ 0x61..=0x66 => Some((value - 0x61 + 10) as u8),
        _ => None,
    }
}

pub fn decode_percent_byte(units: &[u16], index: usize) -> Option<u8> {
    if units.get(index) != Some(&(b'%' as u16)) {
        return None;
    }
    let high = hex_value(*units.get(index + 1)?)?;
    let low = hex_value(*units.get(index + 2)?)?;
    Some((high << 4) | low)
}

pub fn uri_decode(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    component: bool,
) -> Result<NativeResult, InterpError> {
    let input = uri_argument_string(interp, module, args)?;
    let units = input.code_units();
    let mut output = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        if units[index] != b'%' as u16 {
            output.push(units[index]);
            index += 1;
            continue;
        }

        let start = index;
        let first = decode_percent_byte(units, index).ok_or_else(uri_error)?;
        index += 3;
        if first < 0x80 {
            let decoded = first as u16;
            if !component && is_uri_reserved(decoded) {
                output.extend_from_slice(&units[start..index]);
            } else {
                output.push(decoded);
            }
            continue;
        }

        let length = match first {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return Err(uri_error()),
        };
        let mut bytes = [0u8; 4];
        bytes[0] = first;
        for byte in bytes.iter_mut().take(length).skip(1) {
            *byte = decode_percent_byte(units, index).ok_or_else(uri_error)?;
            if !matches!(*byte, 0x80..=0xbf) {
                return Err(uri_error());
            }
            index += 3;
        }
        let decoded = std::str::from_utf8(&bytes[..length]).map_err(|_| uri_error())?;
        let character = decoded.chars().next().ok_or_else(uri_error)?;
        let mut encoded = [0u16; 2];
        output.extend_from_slice(character.encode_utf16(&mut encoded));
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(output),
    )))
}
