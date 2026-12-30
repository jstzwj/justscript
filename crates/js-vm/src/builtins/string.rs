//! String 原型方法/fromCharCode/codePoint（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// `String.raw(strings, ...substitutions)` (§22.1.2.4): the template's raw
/// strings interleaved with the substitutions.
pub fn string_raw(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let _ = this;
    let substitutions_count = args.len().saturating_sub(1);
    let cooked = interp.to_object_value(args.first().unwrap_or(&Value::undefined()))?;
    let raw_value = interp.get_property_value(module, &cooked, &Value::string("raw"), &cooked)?;
    let raw = interp.to_object_value(&raw_value)?;
    let literal_count = interp
        .get_property_value(module, &raw, &Value::string("length"), &raw)
        .and_then(|v| interp.to_length_value(module, v))?;
    let mut units: Vec<u16> = Vec::new();
    for k in 0..literal_count {
        let segment = interp.get_property_value(module, &raw, &array_index_value(k), &raw)?;
        append_string_units(&mut units, string_value(interp, module, segment)?.code_units())?;
        if k + 1 == literal_count {
            break;
        }
        if k < substitutions_count {
            append_string_units(
                &mut units,
                string_value(interp, module, args[k + 1].clone())?.code_units(),
            )?;
        }
    }
    Ok(NativeResult::Value(Value::string(JsString::from_code_units(
        units,
    ))))
}

/// Annex B B.2.3: the HTML-tagging `String.prototype` methods. All thirteen
/// build `<tag attr="value">S</tag>` around `? ToString(this)` — an absent
/// attribute renders a bare `<tag>` opener.
pub fn str_html_method(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    tag: &str,
    attr: Option<&str>,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, tag)?;
    let mut units: Vec<u16> = Vec::new();
    units.push('<' as u16);
    units.extend(tag.as_bytes().iter().map(|b| *b as u16));
    if let Some(name) = attr {
        let value = string_value(
            interp,
            module,
            args.first().cloned().unwrap_or_else(Value::undefined),
        )?;
        units.push(' ' as u16);
        units.extend(name.as_bytes().iter().map(|b| *b as u16));
        units.extend(['=' as u16, '"' as u16]);
        // The attribute value is escaped: `&` first, then `"`.
        for &c in value.code_units() {
            match c as u8 as char {
                '&' => units.extend("&amp;".bytes().map(|b| b as u16)),
                '"' => units.extend("&quot;".bytes().map(|b| b as u16)),
                _ => units.push(c),
            }
        }
        units.push('"' as u16);
    }
    units.push('>' as u16);
    units.extend_from_slice(string.code_units());
    units.extend("</".encode_utf16());
    units.extend(tag.as_bytes().iter().map(|b| *b as u16));
    units.push('>' as u16);
    Ok(NativeResult::Value(Value::string(JsString::from_code_units(
        units,
    ))))
}

/// Annex B B.2.3.16 `String.prototype.substr ( start, length )`: the legacy
/// substring-by-offset-and-count. A negative start counts from the end; a
/// non-positive or NaN length yields the empty string.
pub fn str_substr(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "substr")?;
    let size = string.len();
    let int_start = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let int_start = if int_start == f64::NEG_INFINITY {
        0
    } else if int_start < 0.0 {
        (size as f64 + int_start).max(0.0) as usize
    } else {
        int_start.min(size as f64) as usize
    };
    let int_length = match args.get(1) {
        Some(value) if !value.is_undefined() => {
            to_integer_or_infinity(interp, module, value.clone())?
        }
        _ => size as f64 - int_start as f64,
    };
    if int_length.is_nan() || int_length <= 0.0 {
        return Ok(NativeResult::Value(Value::string(JsString::default())));
    }
    // `+∞` saturates to `usize::MAX`, so clamp against `size` before adding.
    let int_end = int_start + (int_length as usize).min(size - int_start.min(size));
    let units = string.code_units()[int_start..int_end].to_vec();
    Ok(NativeResult::Value(Value::string(JsString::from_code_units(
        units,
    ))))
}

pub fn is_well_formed_utf16(units: &[u16]) -> bool {
    let mut index = 0;
    while index < units.len() {
        match units[index] {
            0xd800..=0xdbff
                if units
                    .get(index + 1)
                    .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit)) =>
            {
                index += 2;
            }
            0xd800..=0xdfff => return false,
            _ => index += 1,
        }
    }
    true
}

pub fn str_is_well_formed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "isWellFormed")?;
    Ok(NativeResult::Value(Value::boolean(is_well_formed_utf16(
        string.code_units(),
    ))))
}

pub fn str_to_well_formed(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "toWellFormed")?;
    let units = string.code_units();
    let mut result = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        match units[index] {
            high @ 0xd800..=0xdbff
                if units
                    .get(index + 1)
                    .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit)) =>
            {
                result.push(high);
                result.push(units[index + 1]);
                index += 2;
            }
            0xd800..=0xdfff => {
                result.push(0xfffd);
                index += 1;
            }
            unit => {
                result.push(unit);
                index += 1;
            }
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(result),
    )))
}

pub fn str_normalize(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "normalize")?;
    let form = match args.first() {
        None => "NFC".to_string(),
        Some(value) if value.is_undefined() => "NFC".to_string(),
        Some(value) => string_value(interp, module, value.clone())?.to_string(),
    };
    if !matches!(form.as_str(), "NFC" | "NFD" | "NFKC" | "NFKD") {
        return Err(InterpError::Throw(range_error_value(
            "invalid Unicode normalization form",
        )));
    }

    Ok(NativeResult::Value(Value::string(JsString::from_code_units(
        normalize_units(&string, &form),
    ))))
}

/// Normalize scalar runs independently, preserving unpaired UTF-16 surrogates.
pub(super) fn normalize_units(string: &JsString, form: &str) -> Vec<u16> {
    use unicode_normalization::UnicodeNormalization;

    let mut result = Vec::with_capacity(string.len());
    let mut scalar_run = String::new();
    let flush_run = |run: &mut String, output: &mut Vec<u16>| {
        let normalized: String = match form {
            "NFC" => run.nfc().collect(),
            "NFD" => run.nfd().collect(),
            "NFKC" => run.nfkc().collect(),
            "NFKD" => run.nfkd().collect(),
            _ => unreachable!(),
        };
        output.extend(normalized.encode_utf16());
        run.clear();
    };
    for decoded in std::char::decode_utf16(string.code_units().iter().copied()) {
        match decoded {
            Ok(character) => scalar_run.push(character),
            Err(error) => {
                flush_run(&mut scalar_run, &mut result);
                result.push(error.unpaired_surrogate());
            }
        }
    }
    flush_run(&mut scalar_run, &mut result);
    result
}

pub fn str_change_case(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    upper: bool,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(
        interp,
        module,
        this,
        if upper { "toUpperCase" } else { "toLowerCase" },
    )?;
    if string.code_units().iter().all(|&unit| unit <= 0x7f) {
        let mut units = string.code_units().to_vec();
        for unit in &mut units {
            let byte = *unit as u8;
            *unit = if upper { byte.to_ascii_uppercase() } else { byte.to_ascii_lowercase() } as u16;
        }
        return Ok(NativeResult::Value(Value::string(JsString::from_code_units(units))));
    }
    Ok(NativeResult::Value(map_case(
        &string,
        &icu_locale::LanguageIdentifier::UNKNOWN,
        upper,
    )))
}

// Use the same Unicode version and contextual mappings for default and
// locale-sensitive operations. Unpaired UTF-16 surrogates delimit scalar runs.
pub(super) fn map_case(input: &JsString, lang: &icu_locale::LanguageIdentifier, upper: bool) -> Value {
    let mapper = icu_casemap::CaseMapper::new();
    let mut out = Vec::with_capacity(input.code_units().len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut Vec<u16>| {
        let mapped = if upper {
            mapper.uppercase_to_string(run, lang)
        } else {
            mapper.lowercase_to_string(run, lang)
        };
        out.extend(mapped.encode_utf16());
        run.clear();
    };
    for ch in std::char::decode_utf16(input.code_units().iter().copied()) {
        match ch {
            Ok(c) => run.push(c),
            Err(err) => {
                flush(&mut run, &mut out);
                out.push(err.unpaired_surrogate());
            }
        }
    }
    flush(&mut run, &mut out);
    Value::string(JsString::from_code_units(out))
}

pub fn str_trim(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    trim_start: bool,
    trim_end: bool,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "trim")?;
    let is_space = |unit: u16| {
        char::from_u32(u32::from(unit)).is_some_and(js_runtime::value::is_str_white_space)
    };
    let mut start = 0;
    let mut end = string.len();
    if trim_start {
        while start < end && is_space(string.code_units()[start]) {
            start += 1;
        }
    }
    if trim_end {
        while end > start && is_space(string.code_units()[end - 1]) {
            end -= 1;
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(string.code_units()[start..end].to_vec()),
    )))
}

pub fn str_char_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "charAt")?;
    let index = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let value = if index < 0.0 || index >= string.len() as f64 {
        Value::string("")
    } else {
        Value::string(JsString::from_code_units(vec![
            string.code_units()[index as usize],
        ]))
    };
    Ok(NativeResult::Value(value))
}

pub fn str_char_code_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "charCodeAt")?;
    let index = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let value = if index < 0.0 || index >= string.len() as f64 {
        Value::number(f64::NAN)
    } else {
        Value::integer(string.code_units()[index as usize] as i32)
    };
    Ok(NativeResult::Value(value))
}

pub fn string_slice_index(index: f64, length: usize) -> usize {
    if index == f64::NEG_INFINITY {
        0
    } else if index < 0.0 {
        (length as f64 + index).max(0.0) as usize
    } else if index == f64::INFINITY {
        length
    } else {
        index.min(length as f64) as usize
    }
}

pub fn str_slice(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "slice")?;
    let start = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let end = match args.get(1) {
        Some(value) if !value.is_undefined() => {
            to_integer_or_infinity(interp, module, value.clone())?
        }
        _ => string.len() as f64,
    };
    let from = string_slice_index(start, string.len());
    let to = string_slice_index(end, string.len());
    let units = if from < to {
        string.code_units()[from..to].to_vec()
    } else {
        Vec::new()
    };
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

pub fn str_substring(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "substring")?;
    let start = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let end = match args.get(1) {
        Some(value) if !value.is_undefined() => {
            to_integer_or_infinity(interp, module, value.clone())?
        }
        _ => string.len() as f64,
    };
    let clamp = |index: f64| {
        if index <= 0.0 {
            0
        } else if index >= string.len() as f64 {
            string.len()
        } else {
            index as usize
        }
    };
    let (mut from, mut to) = (clamp(start), clamp(end));
    if from > to {
        std::mem::swap(&mut from, &mut to);
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(string.code_units()[from..to].to_vec()),
    )))
}

pub fn string_search_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<Vec<u16>, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::String)?;
    Ok(crate::interp::to_string_of_primitive(&primitive)?
        .encode_utf16()
        .collect())
}

pub fn string_position(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Option<&Value>,
    default: usize,
    nan_default: usize,
    length: usize,
) -> Result<usize, InterpError> {
    let Some(value) = value else {
        return Ok(default);
    };
    let primitive = interp.to_primitive(
        module,
        value.clone(),
        crate::interp::ToPrimitiveHint::Number,
    )?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    if number.is_nan() {
        return Ok(nan_default);
    }
    let position = if number == 0.0 { 0.0 } else { number.trunc() };
    Ok(if position <= 0.0 {
        0
    } else if position >= length as f64 {
        length
    } else {
        position as usize
    })
}

pub fn str_index_of(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    from_end: bool,
    reject_regexp: bool,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String search receiver is null or undefined",
        )));
    }
    let haystack = string_search_value(interp, module, this.clone())?;
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    if reject_regexp && is_regexp(interp, module, &search)? {
        return Err(InterpError::Throw(type_error_value(
            "first argument must not be a regular expression",
        )));
    }
    let needle = string_search_value(interp, module, search)?;
    let start = string_position(
        interp,
        module,
        args.get(1),
        if from_end { haystack.len() } else { 0 },
        if from_end { haystack.len() } else { 0 },
        haystack.len(),
    )?;
    let result = if needle.len() > haystack.len() {
        None
    } else if from_end {
        let latest = start.min(haystack.len() - needle.len());
        (0..=latest)
            .rev()
            .find(|&index| haystack[index..].starts_with(&needle))
    } else {
        (start..=haystack.len() - needle.len())
            .find(|&index| haystack[index..].starts_with(&needle))
    };
    Ok(NativeResult::Value(Value::integer(
        result.map_or(-1, |index| index as i32),
    )))
}

pub const MAX_STRING_CODE_UNITS: usize = 1 << 24;

/// Check growth before copying large captures, prefix or suffix substitutions.
pub(super) fn append_string_units(output: &mut Vec<u16>, units: &[u16]) -> Result<(), InterpError> {
    if units.len() > MAX_STRING_CODE_UNITS.saturating_sub(output.len())
        || output.try_reserve(units.len()).is_err()
    {
        return Err(InterpError::Throw(range_error_value("Invalid string length")));
    }
    output.extend_from_slice(units);
    Ok(())
}

pub fn str_repeat(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "repeat")?;
    let count = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    if count < 0.0 || count == f64::INFINITY {
        return Err(InterpError::Throw(range_error_value(
            "String repeat count must be finite and non-negative",
        )));
    }
    // Validate the count even when the result is empty. A finite count
    // can exceed usize::MAX without requiring any storage for an empty string.
    if string.len() == 0 || count == 1.0 {
        return Ok(NativeResult::Value(Value::string(string)));
    }
    if count == 0.0 {
        return Ok(NativeResult::Value(Value::string("")));
    }
    let count = count as usize;
    let length = string
        .len()
        .checked_mul(count)
        .filter(|length| *length <= MAX_STRING_CODE_UNITS)
        .ok_or_else(|| InterpError::Throw(range_error_value("repeated string is too large")))?;
    let mut units = Vec::new();
    units
        .try_reserve_exact(length)
        .map_err(|_| InterpError::Throw(range_error_value("repeated string is too large")))?;
    units.extend_from_slice(string.code_units());
    while units.len() < length {
        let n = (length - units.len()).min(units.len());
        units.extend_from_within(..n);
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

pub fn str_split(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    array_proto: Option<Value>,
    dispatch_symbol: bool,
) -> Result<Value, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.split called on null or undefined",
        )));
    }
    let separator = args.first().cloned().unwrap_or_else(Value::undefined);
    if dispatch_symbol && !separator.is_nullish() && separator.is_object() {
        if let Some(splitter) = get_method(
            interp,
            module,
            &separator,
            js_runtime::value::JsSymbol::split(),
        )? {
            return interp.call_value(
                module,
                splitter,
                vec![
                    this.clone(),
                    args.get(1).cloned().unwrap_or_else(Value::undefined),
                ],
                separator,
            );
        }
    }
    let input = to_string(&string_coerce(interp, module, this.clone())?);
    let limit = match args.get(1) {
        Some(value) if !value.is_undefined() => {
            let numeric = interp.to_numeric(module, value.clone())?;
            match numeric.data() {
                ValueData::BigInt(_) => {
                    return Err(InterpError::Throw(type_error_value(
                        "cannot convert BigInt to a number",
                    )))
                }
                ValueData::Integer(value) => {
                    (*value as f64).trunc().rem_euclid(4_294_967_296.0) as usize
                }
                ValueData::Number(value) if !value.is_finite() || *value == 0.0 => 0,
                ValueData::Number(value) => value.trunc().rem_euclid(4_294_967_296.0) as usize,
                _ => unreachable!("ToNumeric returned a non-numeric value"),
            }
        }
        _ => u32::MAX as usize,
    };
    let separator_text = if separator.is_undefined() {
        None
    } else {
        Some(to_string(&string_coerce(
            interp,
            module,
            separator.clone(),
        )?))
    };
    if limit == 0 {
        return Ok(make_array(Vec::new(), array_proto));
    }
    if separator.is_undefined() {
        return Ok(make_array(vec![Value::string(input)], array_proto));
    }
    let sep = separator_text.expect("non-RegExp separator was converted before limit");
    if sep.is_empty() {
        // Split into characters.
        let mut parts: Vec<_> = input
            .encode_utf16()
            .map(|unit| Value::string(JsString::from_code_units(vec![unit])))
            .collect();
        parts.truncate(limit);
        return Ok(make_array(parts, array_proto));
    }
    let mut parts: Vec<Value> = input.split(&sep).map(Value::string).collect();
    parts.truncate(limit);
    Ok(make_array(parts, array_proto))
}

pub fn str_concat(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "concat")?;
    let mut units = string.code_units().to_vec();
    for argument in args {
        let converted = string_value(interp, module, argument.clone())?;
        units.extend_from_slice(converted.code_units());
        if units.len() > MAX_STRING_CODE_UNITS {
            return Err(InterpError::Throw(range_error_value(
                "concatenated string is too large",
            )));
        }
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

// ---- sort / flat / fill / at (Array) --------------------------------------

pub fn str_pad(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    is_start: bool,
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(
        interp,
        module,
        this,
        if is_start { "padStart" } else { "padEnd" },
    )?;
    let target = interp.to_length_value(
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    if target <= string.len() {
        return Ok(NativeResult::Value(Value::string(string)));
    }
    if target > MAX_STRING_CODE_UNITS {
        return Err(InterpError::Throw(range_error_value(
            "padded string is too large",
        )));
    }
    let fill = match args.get(1) {
        None => JsString::from(" "),
        Some(value) if value.is_undefined() => JsString::from(" "),
        Some(value) => string_value(interp, module, value.clone())?,
    };
    if fill.is_empty() {
        return Ok(NativeResult::Value(Value::string(string)));
    }
    let needed = target - string.len();
    let mut filler = Vec::with_capacity(needed);
    while filler.len() < needed {
        let remaining = needed - filler.len();
        let take = remaining.min(fill.len());
        filler.extend_from_slice(&fill.code_units()[..take]);
    }
    let mut units = Vec::with_capacity(target);
    if is_start {
        units.extend(filler);
        units.extend_from_slice(string.code_units());
    } else {
        units.extend_from_slice(string.code_units());
        units.extend(filler);
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

pub fn str_starts_ends(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    is_starts: bool,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String search receiver is null or undefined",
        )));
    }
    let haystack = string_search_value(interp, module, this.clone())?;
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    if is_regexp(interp, module, &search)? {
        return Err(InterpError::Throw(type_error_value(
            "first argument must not be a regular expression",
        )));
    }
    let needle = string_search_value(interp, module, search)?;
    let position = string_position(
        interp,
        module,
        args.get(1),
        if is_starts { 0 } else { haystack.len() },
        0,
        haystack.len(),
    )?;
    let matches = if is_starts {
        haystack
            .get(position..position.saturating_add(needle.len()))
            .is_some_and(|candidate| candidate == needle)
    } else {
        let start = position.saturating_sub(needle.len());
        position >= needle.len() && haystack.get(start..position) == Some(needle.as_slice())
    };
    Ok(NativeResult::Value(Value::boolean(matches)))
}

/// `String.prototype.replace(search, replacement)` — supports:
/// - string pattern (first occurrence) and RegExp pattern (global if `/g`),
/// - string replacement with `$& $1..$9 $<name> $$` substitution, and
/// - function replacement `fn(match, p1, p2, …, offset, string)`.
pub fn str_replace(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.replace called on null or undefined",
        )));
    }
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    if !search.is_nullish() && search.is_object() {
        if let Some(replacer) = get_method(
            interp,
            module,
            &search,
            js_runtime::value::JsSymbol::replace(),
        )? {
            return interp
                .call_value(
                    module,
                    replacer,
                    vec![
                        this.clone(),
                        args.get(1).cloned().unwrap_or_else(Value::undefined),
                    ],
                    search,
                )
                .map(NativeResult::Value);
        }
    }
    str_replace_impl(interp, module, this, args)
}

pub fn str_replace_impl(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let this_primitive =
        interp.to_primitive(module, this.clone(), crate::interp::ToPrimitiveHint::String)?;
    let s = crate::interp::to_string_of_primitive(&this_primitive)?;
    let search = args.get(0).cloned().unwrap_or_else(Value::undefined);
    let repl = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let is_fn = interp.is_callable_value(&repl)?;

    // ---- String pattern: replace the first occurrence. ----
    let search_primitive =
        interp.to_primitive(module, search, crate::interp::ToPrimitiveHint::String)?;
    let needle = crate::interp::to_string_of_primitive(&search_primitive)?;
    let replacement_text = if is_fn {
        None
    } else {
        Some(string_value(interp, module, repl.clone())?.to_string())
    };
    if let Some(idx) = s.find(&needle) {
        let end = idx + needle.len();
        let replacement = if is_fn {
            let r = interp.call_value(
                module,
                repl,
                vec![
                    Value::string(needle.clone()),
                    Value::integer(idx as i32),
                    Value::string(s.clone()),
                ],
                Value::undefined(),
            )?;
            string_value(interp, module, r)?.to_string()
        } else {
            let m = crate::regex::RegexMatch {
                captures: vec![Some((idx, end))],
                captures_utf16: vec![Some((
                    byte_index_to_utf16(&s, idx),
                    byte_index_to_utf16(&s, end),
                ))],
            };
            substitute_replacement(replacement_text.as_deref().unwrap(), &s, &m, None)
        };
        let mut out = String::with_capacity(s.len() + replacement.len());
        out.push_str(&s[..idx]);
        out.push_str(&replacement);
        out.push_str(&s[end..]);
        Ok(NativeResult::Value(Value::string(out)))
    } else {
        Ok(NativeResult::Value(Value::string(s)))
    }
}

pub fn str_replace_all(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.replaceAll called on null or undefined",
        )));
    }
    let search = args.first().cloned().unwrap_or_else(Value::undefined);
    if !search.is_nullish() && search.is_object() {
        if is_regexp(interp, module, &search)? {
            let flags =
                interp.get_property_value(module, &search, &Value::string("flags"), &search)?;
            if flags.is_nullish() {
                return Err(InterpError::Throw(type_error_value(
                    "RegExp flags are null or undefined",
                )));
            }
            let flags = string_value(interp, module, flags)?;
            if !flags.contains('g') {
                return Err(InterpError::Throw(type_error_value(
                    "String.prototype.replaceAll requires a global RegExp",
                )));
            }
        }
        if let Some(replacer) = get_method(
            interp,
            module,
            &search,
            js_runtime::value::JsSymbol::replace(),
        )? {
            return interp
                .call_value(
                    module,
                    replacer,
                    vec![
                        this.clone(),
                        args.get(1).cloned().unwrap_or_else(Value::undefined),
                    ],
                    search,
                )
                .map(NativeResult::Value);
        }
    }

    let input = string_value(interp, module, this.clone())?.to_string();
    let needle = string_value(interp, module, search)?.to_string();
    let replacement = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let is_fn = interp.is_callable_value(&replacement)?;
    let replacement_text = if is_fn {
        None
    } else {
        Some(string_value(interp, module, replacement.clone())?.to_string())
    };
    let mut output = String::new();
    let mut cursor = 0usize;
    loop {
        let found = if needle.is_empty() {
            Some(cursor)
        } else {
            input[cursor..].find(&needle).map(|offset| cursor + offset)
        };
        let Some(start) = found else {
            break;
        };
        let end = start + needle.len();
        output.push_str(&input[cursor..start]);
        if is_fn {
            let value = interp.call_value(
                module,
                replacement.clone(),
                vec![
                    Value::string(needle.clone()),
                    Value::integer(byte_index_to_utf16(&input, start) as i32),
                    Value::string(input.clone()),
                ],
                Value::undefined(),
            )?;
            output.push_str(&string_value(interp, module, value)?);
        } else {
            let matched = crate::regex::RegexMatch {
                captures: vec![Some((start, end))],
                captures_utf16: vec![Some((
                    byte_index_to_utf16(&input, start),
                    byte_index_to_utf16(&input, end),
                ))],
            };
            output.push_str(&substitute_replacement(
                replacement_text.as_deref().unwrap(),
                &input,
                &matched,
                None,
            ));
        }
        cursor = end;
        if needle.is_empty() {
            if cursor == input.len() {
                break;
            }
            let next = input[cursor..]
                .char_indices()
                .nth(1)
                .map_or(input.len(), |(offset, _)| cursor + offset);
            output.push_str(&input[cursor..next]);
            cursor = next;
        }
    }
    output.push_str(&input[cursor..]);
    Ok(NativeResult::Value(Value::string(output)))
}

pub fn str_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.at called on null or undefined",
        )));
    }
    let primitive =
        interp.to_primitive(module, this.clone(), crate::interp::ToPrimitiveHint::String)?;
    let string = match primitive.data() {
        ValueData::String(value) => value.clone(),
        _ => JsString::from(crate::interp::to_string_of_primitive(&primitive)?),
    };
    let relative = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let length = string.len() as f64;
    let index = if relative >= 0.0 {
        relative
    } else {
        length + relative
    };
    let value = if index < 0.0 || index >= length {
        Value::undefined()
    } else {
        Value::string(JsString::from_code_units(vec![
            string.code_units()[index as usize],
        ]))
    };
    Ok(NativeResult::Value(value))
}

// ---- Callback Array methods ----------------------------------------------
//
// These methods deliberately share the observable ArrayLike primitives rather
// than reading ObjectData directly.  That preserves ToObject/length ordering,
// inherited sparse elements, accessor and Proxy traps, and abrupt completion.

pub fn str_from_char_code(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let mut out = Vec::with_capacity(args.len());
    for argument in args {
        let numeric = interp.to_numeric(module, argument.clone())?;
        let number = match numeric.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            ValueData::BigInt(_) => {
                return Err(InterpError::Throw(type_error_value(
                    "cannot convert BigInt to a number",
                )))
            }
            _ => unreachable!("ToNumeric returned a non-numeric value"),
        };
        let code_unit = if !number.is_finite() || number == 0.0 {
            0
        } else {
            number.trunc().rem_euclid(65536.0) as u16
        };
        out.push(code_unit);
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(out),
    )))
}

pub fn str_from_code_point(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let mut units = Vec::with_capacity(args.len());
    for argument in args {
        let code_point = code_point_value(interp, module, argument.clone())?;
        append_code_point(&mut units, code_point);
    }
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(units),
    )))
}

pub fn code_point_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Value,
) -> Result<u32, InterpError> {
    let primitive = interp.to_primitive(module, value, crate::interp::ToPrimitiveHint::Number)?;
    let numeric = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match numeric.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    if !number.is_finite() || number.trunc() != number || !(0.0..=0x10ffff as f64).contains(&number)
    {
        return Err(InterpError::Throw(range_error_value(
            "value is not a valid Unicode code point",
        )));
    }
    Ok(number as u32)
}

pub fn append_code_point(units: &mut Vec<u16>, code_point: u32) {
    if code_point <= 0xffff {
        units.push(code_point as u16);
    } else {
        let supplementary = code_point - 0x10000;
        units.push(0xd800 + ((supplementary >> 10) as u16));
        units.push(0xdc00 + ((supplementary & 0x3ff) as u16));
    }
}

pub fn str_code_point_at(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let string = string_this_value(interp, module, this, "codePointAt")?;
    let index = to_integer_or_infinity(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    if index < 0.0 || index >= string.len() as f64 {
        return Ok(NativeResult::Value(Value::undefined()));
    }
    let index = index as usize;
    let first = string.code_units()[index];
    let code_point = if (0xd800..=0xdbff).contains(&first) {
        match string.code_units().get(index + 1).copied() {
            Some(second) if (0xdc00..=0xdfff).contains(&second) => {
                0x10000 + ((u32::from(first) - 0xd800) << 10) + (u32::from(second) - 0xdc00)
            }
            _ => u32::from(first),
        }
    } else {
        u32::from(first)
    };
    Ok(NativeResult::Value(Value::number(code_point as f64)))
}

// ---- Regex matching (.test / .exec / String.match / String.search) --------

pub fn byte_index_to_utf16(input: &str, byte: usize) -> usize {
    input[..byte].encode_utf16().count()
}

pub fn length_value(index: usize) -> Value {
    if index <= i32::MAX as usize {
        Value::integer(index as i32)
    } else {
        Value::number(index as f64)
    }
}

pub fn str_match(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    array_proto: Option<Value>,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.match called on null or undefined",
        )));
    }
    let re = args.get(0).cloned().unwrap_or_else(Value::undefined);
    if !re.is_nullish() && re.is_object() {
        if let Some(matcher) =
            get_method(interp, module, &re, js_runtime::value::JsSymbol::r#match())?
        {
            return interp
                .call_value(module, matcher, vec![this.clone()], re)
                .map(NativeResult::Value);
        }
    }
    let pattern = if re.is_undefined() {
        JsString::default()
    } else {
        string_value(interp, module, re)?
    };
    let regexp = regexp_object(pattern, String::new(), interp.regexp_prototype())?;
    let input = string_value(interp, module, this.clone())?;
    let matcher = get_method(
        interp,
        module,
        &regexp,
        js_runtime::value::JsSymbol::r#match(),
    )?
    .ok_or_else(|| InterpError::Throw(type_error_value("RegExp @@match is missing")))?;
    let _ = array_proto;
    interp
        .call_value(module, matcher, vec![Value::string(input)], regexp)
        .map(NativeResult::Value)
}

pub fn str_match_all(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.matchAll called on null or undefined",
        )));
    }
    let regexp = args.first().cloned().unwrap_or_else(Value::undefined);
    if !regexp.is_nullish() && regexp.is_object() {
        if is_regexp(interp, module, &regexp)? {
            let flags =
                interp.get_property_value(module, &regexp, &Value::string("flags"), &regexp)?;
            if flags.is_nullish() {
                return Err(InterpError::Throw(type_error_value(
                    "RegExp flags are null or undefined",
                )));
            }
            let flags = string_value(interp, module, flags)?;
            if !flags.as_str().contains('g') {
                return Err(InterpError::Throw(type_error_value(
                    "String.prototype.matchAll requires a global RegExp",
                )));
            }
        }
        if let Some(matcher) = get_method(
            interp,
            module,
            &regexp,
            js_runtime::value::JsSymbol::match_all(),
        )? {
            return interp
                .call_value(module, matcher, vec![this.clone()], regexp)
                .map(NativeResult::Value);
        }
    }

    let string = string_value(interp, module, this.clone())?;
    let pattern = if regexp.is_undefined() {
        JsString::default()
    } else {
        string_value(interp, module, regexp)?
    };
    let matcher = regexp_object(pattern, "g".into(), interp.regexp_prototype())?;
    let method = get_method(
        interp,
        module,
        &matcher,
        js_runtime::value::JsSymbol::match_all(),
    )?
    .ok_or_else(|| InterpError::Throw(type_error_value("RegExp @@matchAll is missing")))?;
    interp
        .call_value(module, method, vec![Value::string(string)], matcher)
        .map(NativeResult::Value)
}

pub fn str_search(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String.prototype.search called on null or undefined",
        )));
    }
    let re = args.get(0).cloned().unwrap_or_else(Value::undefined);
    if !re.is_nullish() && re.is_object() {
        if let Some(searcher) =
            get_method(interp, module, &re, js_runtime::value::JsSymbol::search())?
        {
            return interp
                .call_value(module, searcher, vec![this.clone()], re)
                .map(NativeResult::Value);
        }
    }
    let pattern = if re.is_undefined() {
        JsString::default()
    } else {
        string_value(interp, module, re)?
    };
    let regexp = regexp_object(pattern, String::new(), interp.regexp_prototype())?;
    let input = string_value(interp, module, this.clone())?;
    let searcher = get_method(
        interp,
        module,
        &regexp,
        js_runtime::value::JsSymbol::search(),
    )?
    .ok_or_else(|| InterpError::Throw(type_error_value("RegExp @@search is missing")))?;
    interp
        .call_value(module, searcher, vec![Value::string(input)], regexp)
        .map(NativeResult::Value)
}
