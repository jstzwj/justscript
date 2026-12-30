//! RegExp 构造/exec/symbol 方法与替换辅助（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;

mod ordinary;
use ordinary::builtin_exec;

pub fn regexp_symbol_replace(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    regexp: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !regexp.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@replace receiver is not an object",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let replacement = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let replacement_is_function = interp.is_callable_value(&replacement)?;
    let replacement_text = if replacement_is_function {
        None
    } else {
        Some(string_value(interp, module, replacement.clone())?)
    };

    let flags = interp.get_property_value(module, regexp, &Value::string("flags"), regexp)?;
    let flags = string_value(interp, module, flags)?;
    let global = flags.as_str().contains('g');
    let full_unicode = flags.as_str().contains('u') || flags.as_str().contains('v');
    if global {
        set_regexp_last_index(interp, module, regexp, Value::integer(0))?;
    }

    if let Some(text) = &replacement_text {
        if let Some(value) = ordinary::replace(
            interp, module, regexp, &input, text, global, full_unicode,
        )? {
            return Ok(NativeResult::Value(Value::string(value)));
        }
    }

    // RegExp.prototype[@@replace] first collects every result. Replacer calls
    // and result-property coercions happen only after RegExpExec is exhausted.
    let mut results = Vec::new();
    loop {
        let result = regexp_exec_value(interp, module, regexp, &input)?;
        if result.is_null() {
            break;
        }
        if global {
            let matched =
                interp.get_property_value(module, &result, &Value::string("0"), &result)?;
            let matched = string_value(interp, module, matched)?;
            if matched.is_empty() {
                let last = interp.get_property_value(
                    module,
                    regexp,
                    &Value::string("lastIndex"),
                    regexp,
                )?;
                let last = interp.to_length_value(module, last)?;
                let next = advance_string_index(&input, last, full_unicode);
                set_regexp_last_index(interp, module, regexp, length_value(next))?;
            }
        }
        results.push(result);
        if !global {
            break;
        }
    }

    let mut output = Vec::new();
    let mut next_source_position = 0usize;
    for result in results {
        let matched = interp.get_property_value(module, &result, &Value::string("0"), &result)?;
        let matched_text = string_value(interp, module, matched.clone())?;
        let index = interp.get_property_value(module, &result, &Value::string("index"), &result)?;
        let position_utf16 = interp.to_length_value(module, index)?;
        let position = position_utf16.min(input.len());
        let length =
            interp.get_property_value(module, &result, &Value::string("length"), &result)?;
        let capture_count = interp.to_length_value(module, length)?.saturating_sub(1);
        let mut captures = Vec::new();
        captures.try_reserve(capture_count)
            .map_err(|_| InterpError::Throw(range_error_value("Too many captures")))?;
        for index in 1..=capture_count {
            let capture = interp.get_property_value(
                module,
                &result,
                &Value::string(index.to_string()),
                &result,
            )?;
            captures.push(if capture.is_undefined() {
                None
            } else {
                Some(string_value(interp, module, capture)?)
            });
        }
        let groups =
            interp.get_property_value(module, &result, &Value::string("groups"), &result)?;
        let groups = if replacement_is_function || groups.is_undefined() {
            groups
        } else {
            interp.to_object(&groups)?
        };
        if position < next_source_position {
            continue;
        }
        append_string_units(&mut output, &input.code_units()[next_source_position..position])?;
        if replacement_is_function {
            let mut args = vec![Value::string(matched_text.clone())];
            args.extend(captures.iter().map(|capture| {
                capture
                    .as_ref()
                    .map(|value| Value::string(value.clone()))
                    .unwrap_or_else(Value::undefined)
            }));
            args.push(Value::integer(position_utf16.min(i32::MAX as usize) as i32));
            args.push(Value::string(input.clone()));
            if !groups.is_undefined() {
                args.push(groups.clone());
            }
            let value = interp.call_value(module, replacement.clone(), args, Value::undefined())?;
            append_string_units(&mut output, string_value(interp, module, value)?.code_units())?;
        } else {
            let substituted = substitute_replacement_values(
                interp,
                module,
                replacement_text.as_ref().unwrap(),
                &input,
                position,
                &matched_text,
                &captures,
                &groups,
            )?;
            append_string_units(&mut output, substituted.code_units())?;
        }
        next_source_position = position.saturating_add(matched_text.len()).min(input.len());
    }
    append_string_units(&mut output, &input.code_units()[next_source_position..])?;
    Ok(NativeResult::Value(Value::string(
        JsString::from_code_units(output),
    )))
}

#[allow(clippy::too_many_arguments)]
pub fn substitute_replacement_values(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    replacement: &JsString,
    input: &JsString,
    position: usize,
    matched: &JsString,
    captures: &[Option<JsString>],
    groups: &Value,
) -> Result<JsString, InterpError> {
    let chars = replacement.code_units();
    let mut output = Vec::new();
    let mut cursor = 0usize;
    while cursor < chars.len() {
        if output.len() > MAX_STRING_CODE_UNITS {
            return Err(InterpError::Throw(range_error_value("Invalid string length")));
        }
        if chars[cursor] != b'$' as u16 || cursor + 1 == chars.len() {
            output.push(chars[cursor]);
            cursor += 1;
            continue;
        }
        match char::from_u32(u32::from(chars[cursor + 1])) {
            Some('$') => {
                output.push(b'$' as u16);
                cursor += 2;
            }
            Some('&') => {
                append_string_units(&mut output, matched.code_units())?;
                cursor += 2;
            }
            Some('`') => {
                append_string_units(&mut output, &input.code_units()[..position])?;
                cursor += 2;
            }
            Some('\'') => {
                append_string_units(
                    &mut output,
                    &input.code_units()[position.saturating_add(matched.len()).min(input.len())..],
                )?;
                cursor += 2;
            }
            Some('<') if !groups.is_undefined() => {
                let mut end = cursor + 2;
                while end < chars.len() && chars[end] != b'>' as u16 {
                    end += 1;
                }
                if end == chars.len() {
                    output.push(b'$' as u16);
                    cursor += 1;
                    continue;
                }
                let name = String::from_utf16_lossy(&chars[cursor + 2..end]);
                let value =
                    interp.get_property_value(module, groups, &Value::string(name), groups)?;
                if !value.is_undefined() {
                    append_string_units(&mut output, string_value(interp, module, value)?.code_units())?;
                }
                cursor = end + 1;
            }
            Some(digit) if digit.is_ascii_digit() => {
                let mut digit_count = usize::from(chars.get(cursor + 2).is_some_and(|unit| {
                    char::from_u32(u32::from(*unit)).is_some_and(|next| next.is_ascii_digit())
                })) + 1;
                let mut group = if digit_count == 2 {
                    (char::from_u32(u32::from(chars[cursor + 1]))
                        .unwrap()
                        .to_digit(10)
                        .unwrap()
                        * 10
                        + char::from_u32(u32::from(chars[cursor + 2]))
                            .unwrap()
                            .to_digit(10)
                            .unwrap()) as usize
                } else {
                    digit.to_digit(10).unwrap() as usize
                };
                if group > captures.len() && digit_count == 2 {
                    digit_count = 1;
                    group = digit.to_digit(10).unwrap() as usize;
                }
                if (1..=captures.len()).contains(&group) {
                    if let Some(value) = &captures[group - 1] {
                        append_string_units(&mut output, value.code_units())?;
                    }
                } else {
                    output.push(b'$' as u16);
                    append_string_units(&mut output, &chars[cursor + 1..cursor + 1 + digit_count])?;
                }
                cursor += 1 + digit_count;
            }
            _ => {
                output.push(b'$' as u16);
                cursor += 1;
            }
        }
    }
    if output.len() > MAX_STRING_CODE_UNITS {
        return Err(InterpError::Throw(range_error_value("Invalid string length")));
    }
    Ok(JsString::from_code_units(output))
}

/// Which `get %RegExpPrototype%.<name>` slot a brand-checked getter exposes.
/// (`flags` is NOT here — it is the generic string-composition getter, see
/// [`regexp_flags_getter`], not a brand-checked internal-slot read.)
pub enum RegExpSlotField {
    Source,
    Global,
    HasIndices,
    IgnoreCase,
    Multiline,
    DotAll,
    Unicode,
    UnicodeSets,
    Sticky,
}

/// `EscapeRegExpPattern` (ECMA-262 22.2.5.4): escape `/` and LineTerminators so
/// that concatenating `/`, the result, and `/` re-parses as an equivalent
/// RegExp literal. `\` is NOT escaped — it is already a legal pattern escape in
/// `[[OriginalSource]]` and doubling it would change the matcher semantics.
/// Operates on UTF-16 code units (lone surrogates are copied verbatim).
pub fn escape_regexp_pattern(pattern: &JsString) -> JsString {
    let mut out: Vec<u16> = Vec::with_capacity(pattern.len());
    let mut escaped = false;
    let mut in_class = false;
    for &cu in pattern.code_units() {
        if escaped {
            escaped = false;
            if matches!(cu, 0x000a | 0x000d | 0x2028 | 0x2029) {
                out.pop();
            } else {
                out.push(cu);
                continue;
            }
        }
        match cu {
            0x005c => {
                out.push(cu);
                escaped = true;
            }
            0x005b => {
                out.push(cu);
                in_class = true;
            }
            0x005d => {
                out.push(cu);
                in_class = false;
            }
            0x002F if !in_class => out.extend_from_slice(&[0x005C, 0x002F]),
            0x000A => out.extend_from_slice(&[0x005C, b'n' as u16]),
            0x000D => out.extend_from_slice(&[0x005C, b'r' as u16]),
            0x2028 => out.extend_from_slice(&[
                0x005C,
                b'u' as u16,
                b'2' as u16,
                b'0' as u16,
                b'2' as u16,
                b'8' as u16,
            ]),
            0x2029 => out.extend_from_slice(&[
                0x005C,
                b'u' as u16,
                b'2' as u16,
                b'0' as u16,
                b'2' as u16,
                b'9' as u16,
            ]),
            c => out.push(c),
        }
    }
    JsString::from_code_units(out)
}

/// `RegExp.escape` and `EncodeForRegExpEscape` (ECMA-262 22.2.5.1).
/// Operates directly on UTF-16 so lone surrogates remain distinguishable from
/// supplementary code points represented by valid surrogate pairs.
pub fn regexp_escape(args: &[Value]) -> Result<Value, InterpError> {
    let Some(ValueData::String(string)) = args.first().map(Value::data) else {
        return Err(InterpError::Throw(type_error_value(
            "RegExp.escape requires a string",
        )));
    };
    let units = string.code_units();
    let mut output = Vec::with_capacity(units.len());
    let mut index = 0;
    let mut first = true;
    while index < units.len() {
        let unit = units[index];
        let pair = (0xd800..=0xdbff).contains(&unit)
            && units
                .get(index + 1)
                .is_some_and(|trail| (0xdc00..=0xdfff).contains(trail));
        if pair {
            output.push(unit);
            output.push(units[index + 1]);
            index += 2;
            first = false;
            continue;
        }

        if first
            && ((b'0' as u16..=b'9' as u16).contains(&unit)
                || (b'a' as u16..=b'z' as u16).contains(&unit)
                || (b'A' as u16..=b'Z' as u16).contains(&unit))
        {
            push_hex_escape(&mut output, unit);
        } else if matches!(
            unit,
            0x005e // ^
                | 0x0024 // $
                | 0x005c // \
                | 0x002e // .
                | 0x002a // *
                | 0x002b // +
                | 0x003f // ?
                | 0x0028 // (
                | 0x0029 // )
                | 0x005b // [
                | 0x005d // ]
                | 0x007b // {
                | 0x007d // }
                | 0x007c // |
                | 0x002f // /
        ) {
            output.extend_from_slice(&[0x005c, unit]);
        } else if let Some(control) = match unit {
            0x0009 => Some(b't'),
            0x000a => Some(b'n'),
            0x000b => Some(b'v'),
            0x000c => Some(b'f'),
            0x000d => Some(b'r'),
            _ => None,
        } {
            output.extend_from_slice(&[0x005c, u16::from(control)]);
        } else if matches!(
            unit,
            0x002c
                | 0x002d
                | 0x003d
                | 0x003c
                | 0x003e
                | 0x0023
                | 0x0026
                | 0x0021
                | 0x0025
                | 0x003a
                | 0x003b
                | 0x0040
                | 0x007e
                | 0x0027
                | 0x0060
                | 0x0022
        ) || regexp_escape_whitespace(unit)
            || (0xd800..=0xdfff).contains(&unit)
        {
            if unit <= 0x00ff {
                push_hex_escape(&mut output, unit);
            } else {
                push_unicode_escape(&mut output, unit);
            }
        } else {
            output.push(unit);
        }
        index += 1;
        first = false;
    }
    Ok(Value::string(JsString::from_code_units(output)))
}

pub fn push_hex_escape(output: &mut Vec<u16>, unit: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    output.extend_from_slice(&[
        0x005c,
        u16::from(b'x'),
        u16::from(HEX[((unit >> 4) & 0x0f) as usize]),
        u16::from(HEX[(unit & 0x0f) as usize]),
    ]);
}

pub fn push_unicode_escape(output: &mut Vec<u16>, unit: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    output.extend_from_slice(&[0x005c, u16::from(b'u')]);
    for shift in [12, 8, 4, 0] {
        output.push(u16::from(HEX[((unit >> shift) & 0x0f) as usize]));
    }
}

pub fn regexp_escape_whitespace(unit: u16) -> bool {
    matches!(
        unit,
        0x0009..=0x000d
            | 0x0020
            | 0x00a0
            | 0x1680
            | 0x2000..=0x200a
            | 0x2028
            | 0x2029
            | 0x202f
            | 0x205f
            | 0x3000
            | 0xfeff
    )
}

/// Brand-checked body of every `get %RegExpPrototype%.<name>` accessor except
/// `flags` (ECMA-262 22.2.5): read the receiver's `[[OriginalSource]]` /
/// `[[OriginalFlags]]` internal slot, throwing a TypeError for a non-RegExp
/// receiver — except `%RegExpPrototype%` itself, which returns the sentinel
/// (`"(?:)"` for source, `undefined` for the boolean flags).
pub fn regexp_slot_getter(
    interp: &Interpreter,
    this: &Value,
    field: RegExpSlotField,
) -> Result<Value, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp getter requires an object receiver",
        )));
    }
    if let ValueData::Object(object) = this.data() {
        if let Some(regexp) = &object.borrow().regexp() {
            let flags = &regexp.flags;
            return Ok(match field {
                RegExpSlotField::Source => Value::string(if regexp.pattern.is_empty() {
                    JsString::from("(?:)")
                } else {
                    escape_regexp_pattern(&regexp.pattern)
                }),
                RegExpSlotField::Global => Value::boolean(flags.contains('g')),
                RegExpSlotField::HasIndices => Value::boolean(flags.contains('d')),
                RegExpSlotField::IgnoreCase => Value::boolean(flags.contains('i')),
                RegExpSlotField::Multiline => Value::boolean(flags.contains('m')),
                RegExpSlotField::DotAll => Value::boolean(flags.contains('s')),
                RegExpSlotField::Unicode => Value::boolean(flags.contains('u')),
                RegExpSlotField::UnicodeSets => Value::boolean(flags.contains('v')),
                RegExpSlotField::Sticky => Value::boolean(flags.contains('y')),
            });
        }
    }
    if let Some(proto) = interp.regexp_prototype() {
        if same_object(this, &proto) {
            return Ok(match field {
                RegExpSlotField::Source => Value::string("(?:)"),
                _ => Value::undefined(),
            });
        }
    }
    Err(InterpError::Throw(type_error_value(
        "RegExp getter receiver has no [[OriginalFlags]] internal slot",
    )))
}

/// `get RegExp.prototype.flags` (ECMA-262 22.2.5.13): the GENERIC composition
/// getter. It performs no internal-slot brand check — only `Type(R) is Object`
/// — then reads `hasIndices`/`global`/`ignoreCase`/`multiline`/`dotAll`/
/// `unicode`/`sticky` via observable `Get` and concatenates the truthy ones in
/// that fixed order (`d g i m s u y`). This is what makes
/// `Object.defineProperty(RegExp.prototype, "flags", { get: … })` observable
/// inside `String.prototype.matchAll`, and lets `get.call({ dotAll: 1 })`
/// produce `"s"`.
pub fn regexp_flags_getter(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<Value, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp.prototype.flags getter requires an object receiver",
        )));
    }
    if let Some(flags) = ordinary::flags(interp, this) {
        return Ok(Value::string(flags));
    }
    let mut result = String::new();
    for (name, ch, _) in ordinary::FLAGS {
        let value = interp.get_property_value(module, this, &Value::string(name), this)?;
        if value.to_boolean() {
            result.push(ch);
        }
    }
    Ok(Value::string(result))
}

/// Read a boolean flag property off a RegExp object.
pub fn regex_flag(obj: &Value, name: &str) -> bool {
    if let ValueData::Object(object) = obj.data() {
        if let Some(regexp) = &object.borrow().regexp() {
            return match name {
                "global" => regexp.flags.contains('g'),
                "hasIndices" => regexp.flags.contains('d'),
                "ignoreCase" => regexp.flags.contains('i'),
                "multiline" => regexp.flags.contains('m'),
                "dotAll" => regexp.flags.contains('s'),
                "sticky" => regexp.flags.contains('y'),
                "unicode" => regexp.flags.contains('u') || regexp.flags.contains('v'),
                _ => false,
            };
        }
    }
    let v = crate::interp::get_property(obj, &Value::string(name));
    matches!(v.data(), ValueData::Boolean(true))
}

/// Expand `$`-escapes in a replacement string against a single match.
/// Supports: `$$`, `$&` (whole match), `` $` `` (before), `$'` (after),
/// `$1`..`$9` (capture groups, two-digit aware), `$<name>` (named group).
pub fn substitute_replacement(
    repl: &str,
    input: &str,
    m: &crate::regex::RegexMatch,
    program: Option<&crate::regex::RegexProgram>,
) -> String {
    let chars: Vec<char> = repl.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if i + 1 >= chars.len() {
            out.push('$');
            i += 1;
            continue;
        }
        let n = chars[i + 1];
        match n {
            '$' => {
                out.push('$');
                i += 2;
            }
            '&' => {
                if let Some((s, e)) = m.full_match() {
                    out.push_str(&input[s..e]);
                }
                i += 2;
            }
            '`' => {
                if let Some((s, _)) = m.full_match() {
                    out.push_str(&input[..s]);
                }
                i += 2;
            }
            '\'' => {
                if let Some((_, e)) = m.full_match() {
                    out.push_str(&input[e..]);
                }
                i += 2;
            }
            '<' => {
                if program.is_none() {
                    out.push('$');
                    out.push('<');
                    i += 2;
                    continue;
                }
                // named group $<name>
                let mut j = i + 2;
                let mut name = String::new();
                while j < chars.len() && chars[j] != '>' {
                    name.push(chars[j]);
                    j += 1;
                }
                if j < chars.len() {
                    if let Some(g) =
                        program.and_then(|program| program.matched_named_group(m, &name))
                    {
                        if let Some((s, e)) = m.captures.get(g).copied().flatten() {
                            out.push_str(&input[s..e]);
                        }
                    }
                    i = j + 1;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            d if d.is_ascii_digit() => {
                let capture_count = m.captures.len().saturating_sub(1);
                let mut digit_count =
                    usize::from(chars.get(i + 2).is_some_and(char::is_ascii_digit)) + 1;
                let mut index = if digit_count == 2 {
                    (chars[i + 1].to_digit(10).unwrap() * 10 + chars[i + 2].to_digit(10).unwrap())
                        as usize
                } else {
                    d.to_digit(10).unwrap() as usize
                };
                if index > capture_count && digit_count == 2 {
                    digit_count = 1;
                    index = d.to_digit(10).unwrap() as usize;
                }
                if (1..=capture_count).contains(&index) {
                    if let Some((start, end)) = m.captures.get(index).copied().flatten() {
                        out.push_str(&input[start..end]);
                    }
                } else {
                    out.push('$');
                    out.extend(chars[i + 1..i + 1 + digit_count].iter());
                }
                i += 1 + digit_count;
            }
            _ => {
                out.push('$');
                out.push(n);
                i += 2;
            }
        }
    }
    out
}

pub fn is_regexp_object(value: &Value) -> bool {
    matches!(value.data(), ValueData::Object(object) if object.borrow().class == "RegExp")
}

/// ECMA-262 `IsRegExp`: an explicit `@@match` property overrides the internal
/// RegExp slot, and reading it is observable (including accessor/proxy throws).
pub fn is_regexp(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<bool, InterpError> {
    if !value.is_object() {
        return Ok(false);
    }
    let matcher = interp.get_property_value(
        module,
        value,
        &Value::symbol(js_runtime::value::JsSymbol::r#match()),
        value,
    )?;
    if !matcher.is_undefined() {
        return Ok(matcher.to_boolean());
    }
    Ok(is_regexp_object(value))
}

pub fn regexp_constructor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    new_target: Option<&Value>,
    called_function: Option<&JsFunction>,
) -> Result<Value, InterpError> {
    let pattern_arg = args.first().cloned().unwrap_or_else(Value::undefined);
    let flags_arg = args.get(1).cloned().unwrap_or_else(Value::undefined);
    // IsRegExp reads @@match even if the internal matcher exists.
    let pattern_is_regexp = is_regexp(interp, module, &pattern_arg)?;
    if pattern_is_regexp && flags_arg.is_undefined() {
        if let Some(called_function) = called_function {
            let constructor = interp.get_property_value(
                module,
                &pattern_arg,
                &Value::string("constructor"),
                &pattern_arg,
            )?;
            if constructor.as_function().is_some_and(|constructor| {
                Gc::ptr_eq(&constructor.object, &called_function.object)
            }) {
                return Ok(pattern_arg);
            }
        }
    }
    // Actual RegExp instances use their original source and flags. Only
    // RegExp-like objects consult public properties, before RegExpAlloc.
    let original = obj_as_object(&pattern_arg).and_then(|obj| {
        obj.borrow().regexp().map(|re| (re.pattern.clone(), re.flags.clone()))
    });
    let (source, flags) = if let Some((pattern, flags)) = original {
        let flags = if flags_arg.is_undefined() { Value::string(flags) } else { flags_arg };
        (Value::string(pattern), flags)
    } else if pattern_is_regexp {
        let source = interp.get_property_value(
            module, &pattern_arg, &Value::string("source"), &pattern_arg,
        )?;
        let flags = if flags_arg.is_undefined() {
            interp.get_property_value(module, &pattern_arg, &Value::string("flags"), &pattern_arg)?
        } else {
            flags_arg
        };
        (source, flags)
    } else {
        (pattern_arg, flags_arg)
    };
    // An observable newTarget.prototype lookup precedes ToString in
    // RegExpInitialize, including when that conversion throws.
    let prototype = if let Some(target) = new_target {
        let proto = interp.get_property_value(module, target, &Value::string("prototype"), target)?;
        if proto.is_object() {
            Some(proto)
        } else {
            interp.function_realm_regexp_prototype(target)?
        }
    } else {
        interp.regexp_prototype()
    };
    let pattern = if source.is_undefined() {
        JsString::default()
    } else {
        string_value(interp, module, source)?
    };
    let flags = if flags.is_undefined() {
        String::new()
    } else {
        string_value(interp, module, flags)?.to_string()
    };
    let mut data = compile_regexp(pattern, flags)?;
    data.legacy_realm = Some(interp.current_realm_id());
    Ok(instantiate_regexp(data, prototype))
}

/// Annex B RegExp.prototype.compile replaces the internal matcher before
/// performing the final, observable Set(lastIndex, 0, true).
pub fn regexp_compile(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let invalid = || InterpError::Throw(type_error_value(
        "RegExp.prototype.compile requires a local legacy RegExp",
    ));
    let realm = interp.current_realm_id();
    let receiver = obj_as_object(this).ok_or_else(invalid)?;
    if receiver.borrow().regexp().and_then(|data| data.legacy_realm) != Some(realm) {
        return Err(invalid());
    }
    let pattern = args.first().cloned().unwrap_or_else(Value::undefined);
    let flags = args.get(1).cloned().unwrap_or_else(Value::undefined);
    // Read original slots without consulting @@match, source or flags,
    // even for re.compile(re). No object borrow may span user coercion.
    let original = obj_as_object(&pattern).and_then(|object| object.borrow().regexp().cloned());
    let mut data = if let Some(original) = original {
        if !flags.is_undefined() {
            return Err(InterpError::Throw(type_error_value(
                "flags must be undefined when compiling from a RegExp",
            )));
        }
        original
    } else {
        let source = if pattern.is_undefined() {
            JsString::default()
        } else {
            string_value(interp, module, pattern)?
        };
        let flags = if flags.is_undefined() {
            String::new()
        } else {
            string_value(interp, module, flags)?.to_string()
        };
        compile_regexp(source, flags)?
    };
    data.legacy_realm = Some(realm);
    receiver.borrow_mut().set_regexp(Some(data));
    set_regexp_last_index(interp, module, this, Value::integer(0))?;
    Ok(NativeResult::Value(this.clone()))
}

pub fn regexp_object(
    pattern: js_runtime::value::JsString,
    flags: String,
    prototype: Option<Value>,
) -> Result<Value, InterpError> {
    Ok(instantiate_regexp(
        compile_regexp(pattern, flags)?,
        prototype,
    ))
}

fn compile_regexp(
    pattern: js_runtime::value::JsString,
    flags: String,
) -> Result<js_runtime::object::RegExpData, InterpError> {
    let mut seen = HashSet::new();
    if flags.chars().any(|flag| {
        !matches!(flag, 'd' | 'g' | 'i' | 'm' | 's' | 'u' | 'v' | 'y') || !seen.insert(flag)
    }) || (flags.contains('u') && flags.contains('v'))
    {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("invalid regular expression flags")],
            "SyntaxError",
        )));
    }
    let flags: String = "dgimsuvy"
        .chars()
        .filter(|flag| flags.contains(*flag))
        .collect();
    let program = crate::regex::compile_js_string(&pattern, &flags).map_err(|message| {
        InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string(message)],
            "SyntaxError",
        ))
    })?;

    Ok(js_runtime::object::RegExpData {
        legacy_realm: None,
        pattern,
        flags,
        cached_program: Some(std::rc::Rc::new(program)),
    })
}

/// Keep at most one compiled literal per interpreter. Compare UTF-16 input
/// (including flag order), never a borrowed module address. Only immutable
/// matcher state is shared. Each evaluation gets its own lastIndex and prototype.
#[derive(Default)]
pub(crate) struct RegExpLiteralCache {
    recent: Option<(Vec<u16>, js_runtime::object::RegExpData)>,
}

impl RegExpLiteralCache {
    pub(crate) fn trace(&self, visitor: &mut dyn js_runtime::gc::Visitor) {
        if let Some((_, data)) = &self.recent {
            visitor.visit_js_string(&data.pattern);
        }
    }

    /// Compute only the unobservable part of a test on a fresh literal.
    /// No RegExp object exists yet. Both properties must be live data
    /// descriptors in this realm and the argument must already be a string.
    /// The caller publishes any legacy match record only at commit.
    pub(crate) fn literal_test(
        &self,
        vm: &Interpreter,
        pattern: &[u16],
        flags: &[u16],
        subject: &JsString,
    ) -> Option<Option<crate::regex::RegexMatch>> {
        let (key, data) = self.recent.as_ref()?;
        if !vm.can_inline_call() || key != flags || data.pattern.code_units() != pattern {
            return None;
        }
        let prototype = vm.regexp_prototype()?;
        let parent = obj_as_object(&prototype)?.borrow();
        if parent.proxy().is_some() {
            return None;
        }
        for (key, native) in [("test", id::REGEX_TEST), ("exec", id::REGEX_EXEC)] {
            let PropertyDescriptor::Data { value, .. } = parent.properties.get(key)? else {
                return None;
            };
            if !ordinary::same_builtin(vm, value, native) {
                return None;
            }
        }
        let program = data.cached_program.as_ref()?.downcast_ref::<crate::regex::RegexProgram>()?;
        let sticky = data.flags.contains('y');
        Some(program.exec_cached(subject, 0, 0, sticky).filter(|m| {
            !sticky || m.full_match_utf16().is_some_and(|(start, _)| start == 0)
        }))
    }

    pub(crate) fn instantiate(
        &mut self,
        pattern: &[u16],
        flags: &[u16],
        prototype: Option<Value>,
        realm: js_runtime::code::RealmId,
    ) -> Result<Value, InterpError> {
        if let Some((key, data)) = &self.recent {
            if key == flags && data.pattern.code_units() == pattern {
                let mut data = data.clone();
                data.legacy_realm = Some(realm);
                return Ok(instantiate_regexp(data, prototype));
            }
        }
        let mut data = compile_regexp(
            js_runtime::value::JsString::from_code_units(pattern.to_vec()),
            String::from_utf16_lossy(flags),
        )?;
        data.legacy_realm = Some(realm);
        self.recent = Some((flags.to_vec(), data.clone()));
        Ok(instantiate_regexp(data, prototype))
    }
}

fn instantiate_regexp(matcher: js_runtime::object::RegExpData, prototype: Option<Value>) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "RegExp";
        data.proto = prototype;
        data.set_regexp(Some(matcher));
        data.insert_string_property(
            "lastIndex".into(),
            PropertyDescriptor::Data {
                value: Value::integer(0),
                attr: Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    Value::object(object)
}

/// Extract source+flags from a RegExp object and compile.
pub fn compile_regex_obj(obj: &Value) -> Option<crate::regex::RegexProgram> {
    if let ValueData::Object(object) = obj.data() {
        if let Some(regexp) = &object.borrow().regexp() {
            return crate::regex::compile_js_string(&regexp.pattern, &regexp.flags).ok();
        }
    }
    let src = match crate::interp::get_property(obj, &Value::string("source"))
        .data()
        .clone()
    {
        ValueData::String(s) => s.as_str().to_string(),
        _ => return None,
    };
    let flags = match crate::interp::get_property(obj, &Value::string("flags"))
        .data()
        .clone()
    {
        ValueData::String(s) => s.as_str().to_string(),
        _ => String::new(),
    };
    crate::regex::compile(&src, &flags).ok()
}

pub fn regex_test(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp.prototype.test requires an object receiver",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    // Get exec exactly once, after string conversion. Only the original
    // same-realm builtin can discard the result array. RegExpBuiltinExec
    // still updates lastIndex, captures and the legacy match record.
    let exec = interp.get_property_value(module, this, &Value::string("exec"), this)?;
    let builtin = builtin_exec(interp, &exec);
    let matched = if builtin {
        regexp_builtin_exec(interp, module, this, input)?.is_some()
    } else {
        !exec_with_method(interp, module, this, &input, exec)?.is_null()
    };
    Ok(NativeResult::Value(Value::boolean(matched)))
}

pub fn regexp_builtin_exec(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    input: JsString,
) -> Result<
    Option<(
        JsString,
        std::rc::Rc<crate::regex::RegexProgram>,
        crate::regex::RegexMatch,
    )>,
    InterpError,
> {
    let invalid = || InterpError::Throw(type_error_value(
        "RegExp.prototype.exec requires a RegExp receiver",
    ));
    let object = obj_as_object(this).ok_or_else(invalid)?;
    let raw = {
        let data = object.borrow();
        data.regexp().ok_or_else(invalid)?;
        match data.properties.get("lastIndex") {
            Some(PropertyDescriptor::Data { value, .. }) if data.proxy().is_none() => {
                Some(value.clone())
            }
            _ => None,
        }
    };
    let raw = match raw {
        Some(value) => value,
        None => interp.get_property_value(module, this, &Value::string("lastIndex"), this)?,
    };
    // ToLength can run script, even for a non-global matcher. Re-read the
    // active matcher after coercion before choosing the start position.
    let last_index = match raw.data() {
        ValueData::Integer(i) => (*i).max(0) as usize,
        _ => interp.to_length_value(module, raw)?,
    };
    let (stateful, sticky, cached) = {
        let data = object.borrow();
        let regexp = data.regexp().ok_or_else(invalid)?;
        let sticky = regexp.flags.contains('y');
        (sticky || regexp.flags.contains('g'), sticky, regexp.cached_program.clone())
    };
    let start_utf16 = if stateful { last_index } else { 0 };
    if start_utf16 > input.len() {
        if stateful {
            set_regexp_last_index(interp, module, this, Value::integer(0))?;
        }
        return Ok(None);
    }

    let cached = match cached {
        Some(program) => program,
        None => {
            let mut data = object.borrow_mut();
            let regexp = data.regexp_mut().ok_or_else(invalid)?;
            let program = crate::regex::compile_js_string(&regexp.pattern, &regexp.flags)
                .map_err(|message| {
                    InterpError::Throw(error_ctor(
                        &Value::undefined(),
                        &[Value::string(message)],
                        "SyntaxError",
                    ))
                })?;
            let program = std::rc::Rc::new(program);
            regexp.cached_program = Some(program.clone());
            program
        }
    };
    let program = cached
        .downcast::<crate::regex::RegexProgram>()
        .expect("cached program has the declared type");
    let matched = program.exec_cached(&input, start_utf16, object.addr(), sticky);
    let matched = matched.filter(|result| {
        !sticky
            || result
                .full_match_utf16()
                .is_some_and(|(start, _)| start == start_utf16)
    });
    let Some(result) = matched else {
        if stateful {
            set_regexp_last_index(interp, module, this, Value::integer(0))?;
        }
        return Ok(None);
    };
    if stateful {
        let end = result
            .full_match_utf16()
            .map_or(start_utf16, |(_, end)| end);
        set_regexp_last_index(interp, module, this, length_value(end))?;
    }
    // An abrupt lastIndex update must leave the previous match intact.
    remember_match(interp, &input, &result);
    Ok(Some((input, program, result)))
}

pub(crate) fn remember_match(interp: &Interpreter, input: &JsString, result: &crate::regex::RegexMatch) {
    let (index, end) = result.full_match_utf16().expect("successful match");
    interp.with_legacy_regexp_statics_mut(|statics| {
        statics.input = input.clone();
        let mut groups = statics.match_record.take().map(|r| r.groups).unwrap_or_default();
        groups.clear();
        groups.extend_from_slice(&result.captures_utf16[1..]);
        statics.match_record = Some(js_runtime::realm::LegacyRegExpMatch {
            subject: input.clone(),
            index,
            end,
            groups,
        });
    });
}

fn capture_string(input: &JsString, (start, end): (usize, usize)) -> JsString {
    if start == 0 && end == input.len() {
        input.clone()
    } else if start == end {
        JsString::default()
    } else {
        JsString::from_code_units(input.code_units()[start..end].to_vec())
    }
}

/// The shared getter behind every legacy RegExp static accessor. The property
/// being read is encoded in the accessor function's own name ("get $1" …
/// "get rightContext"), which this native strips to find the slot.
pub fn regexp_legacy_getter(
    interp: &mut Interpreter,
    this: &Value,
    f: &JsFunction,
) -> Result<NativeResult, InterpError> {
    let property = f.name.strip_prefix("get ").unwrap_or("");
    // GetLegacyRegExpStaticProperty: only the current realm's %RegExp% is a
    // valid receiver (SameValue check); subclass and cross-realm constructors
    // throw TypeError.
    let current = interp.regexp_constructor().ok_or_else(|| {
        InterpError::Internal("RegExp global is not installed".into())
    })?;
    if !value_eq_strict(this, &current) {
        return Err(InterpError::Throw(type_error_value(
            "RegExp legacy accessor getters require the %RegExp% receiver",
        )));
    }
    let value = interp.with_legacy_regexp_statics(|statics| {
        if matches!(property, "input" | "$_") {
            return statics.input.clone();
        }
        let Some(record) = &statics.match_record else {
            return JsString::default();
        };
        let range = match property {
            "lastMatch" | "$&" => Some((record.index, record.end)),
            "lastParen" | "$+" => record.groups.last().copied().flatten(),
            "leftContext" | "$`" => Some((0, record.index)),
            "rightContext" | "$'" => Some((record.end, record.subject.len())),
            digits => digits
                .strip_prefix('$')
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|n| (1..=9).contains(n))
                .and_then(|n| record.groups.get(n - 1).copied().flatten()),
        };
        range.map_or_else(JsString::default, |range| capture_string(&record.subject, range))
    });
    Ok(NativeResult::Value(Value::string(value)))
}

/// The `RegExp.input` / `RegExp.$_` setter: ToString the value into the
/// realm's [[RegExpInput]] slot (the last-match record stays stale, as in the
/// spec's per-slot model).
pub fn regexp_legacy_input_setter(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
    f: &JsFunction,
) -> Result<NativeResult, InterpError> {
    if !f.name.starts_with("set ") {
        return Err(InterpError::Internal(format!(
            "unknown legacy RegExp setter name {:?}",
            f.name
        )));
    }
    let current = interp.regexp_constructor().ok_or_else(|| {
        InterpError::Internal("RegExp global is not installed".into())
    })?;
    if !value_eq_strict(this, &current) {
        return Err(InterpError::Throw(type_error_value(
            "RegExp legacy accessor setters require the %RegExp% receiver",
        )));
    }
    let value = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    interp.with_legacy_regexp_statics_mut(|statics| statics.input = value);
    Ok(NativeResult::Value(Value::undefined()))
}

/// RegExpExec(R, S): honor an observable callable `exec`, validate its result,
/// and otherwise fall back to RegExpBuiltinExec only for a real matcher.
pub fn regexp_exec_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    regexp: &Value,
    input: &JsString,
) -> Result<Value, InterpError> {
    let exec = interp.get_property_value(module, regexp, &Value::string("exec"), regexp)?;
    exec_with_method(interp, module, regexp, input, exec)
}

fn exec_with_method(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    regexp: &Value,
    input: &JsString,
    exec: Value,
) -> Result<Value, InterpError> {
    if interp.can_inline_call() && builtin_exec(interp, &exec) {
        let prototype = interp.array_prototype();
        return match regex_exec(interp, module, regexp, &[Value::string(input.clone())], prototype)? {
            NativeResult::Value(result) => Ok(result),
            _ => Err(InterpError::Internal("RegExpBuiltinExec unexpectedly suspended".into())),
        };
    }
    if interp.is_callable_value(&exec)? {
        let result = interp.call_value(
            module,
            exec,
            vec![Value::string(input.clone())],
            regexp.clone(),
        )?;
        if result.is_null() || result.is_object() {
            return Ok(result);
        }
        return Err(InterpError::Throw(type_error_value(
            "RegExp exec must return an object or null",
        )));
    }
    let array_prototype = interp.array_prototype();
    match regex_exec(
        interp,
        module,
        regexp,
        &[Value::string(input.clone())],
        array_prototype,
    )? {
        NativeResult::Value(result) => Ok(result),
        _ => Err(InterpError::Internal(
            "RegExpBuiltinExec unexpectedly suspended".into(),
        )),
    }
}

pub fn advance_string_index(input: &JsString, index: usize, unicode: bool) -> usize {
    if !unicode {
        return index.saturating_add(1);
    }
    let units = input.code_units();
    if units
        .get(index)
        .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
        && units
            .get(index + 1)
            .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit))
    {
        index.saturating_add(2)
    } else {
        index.saturating_add(1)
    }
}

pub fn regexp_groups(
    program: &crate::regex::RegexProgram,
    matched: &crate::regex::RegexMatch,
    input: &JsString,
) -> Value {
    if program.names.is_empty() {
        return Value::undefined();
    }
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.set_explicit_null_prototype(true);
        for name in program.capture_names() {
            let value = program
                .matched_named_group(matched, name)
                .and_then(|group| matched.captures_utf16.get(group).copied().flatten())
                .map(|(start, end)| {
                    Value::string(JsString::from_code_units(
                        input.code_units()[start..end].to_vec(),
                    ))
                })
                .unwrap_or_else(Value::undefined);
            data.insert_string_property(name.into(), PropertyDescriptor::data(value));
        }
    }
    Value::object(object)
}

pub fn regexp_indices(
    program: &crate::regex::RegexProgram,
    matched: &crate::regex::RegexMatch,
    array_proto: Option<Value>,
) -> Value {
    let values: Vec<Value> = matched
        .captures_utf16
        .iter()
        .map(|capture| {
            capture.map_or_else(Value::undefined, |(start, end)| {
                make_array(
                    vec![Value::integer(start as i32), Value::integer(end as i32)],
                    array_proto.clone(),
                )
            })
        })
        .collect();
    let indices = make_array(values.clone(), array_proto);
    let groups = if program.names.is_empty() {
        Value::undefined()
    } else {
        let object = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.set_explicit_null_prototype(true);
            for name in program.capture_names() {
                let value = program
                    .matched_named_group(matched, name)
                    .and_then(|group| values.get(group).cloned())
                    .unwrap_or_else(Value::undefined);
                data.insert_string_property(name.into(), PropertyDescriptor::data(value));
            }
        }
        Value::object(object)
    };
    crate::interp::set_property(&indices, &Value::string("groups"), groups);
    indices
}

pub fn regexp_to_string(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp.prototype.toString requires an object receiver",
        )));
    }
    let source = interp.get_property_value(module, this, &Value::string("source"), this)?;
    let source = interp.to_primitive(module, source, crate::interp::ToPrimitiveHint::String)?;
    let source = crate::interp::to_string_of_primitive(&source)?;

    let flags = interp.get_property_value(module, this, &Value::string("flags"), this)?;
    let flags = interp.to_primitive(module, flags, crate::interp::ToPrimitiveHint::String)?;
    let flags = crate::interp::to_string_of_primitive(&flags)?;

    Ok(NativeResult::Value(Value::string(format!(
        "/{source}/{flags}"
    ))))
}

pub fn regex_exec(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    array_proto: Option<Value>,
) -> Result<NativeResult, InterpError> {
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    match regexp_builtin_exec(interp, module, this, input)? {
        Some((input, program, m)) => {
            // Build result array: [fullMatch, group1, group2, ...]
            let mut items = Vec::with_capacity(m.captures_utf16.len());
            for cap in &m.captures_utf16 {
                if let Some(range) = cap {
                    items.push(Value::string(capture_string(&input, *range)));
                } else {
                    items.push(Value::undefined());
                }
            }
            // Set .index and .input on the result array.
            let arr = make_array(items, array_proto.clone());
            if let Some((start, _)) = m.full_match_utf16() {
                crate::interp::set_property(
                    &arr,
                    &Value::string("index"),
                    Value::integer(start as i32),
                );
            }
            crate::interp::set_property(
                &arr,
                &Value::string("input"),
                Value::string(input.clone()),
            );
            crate::interp::set_property(
                &arr,
                &Value::string("groups"),
                regexp_groups(&program, &m, &input),
            );
            if regex_flag(this, "hasIndices") {
                crate::interp::set_property(
                    &arr,
                    &Value::string("indices"),
                    regexp_indices(&program, &m, array_proto),
                );
            }
            Ok(NativeResult::Value(arr))
        }
        None => Ok(NativeResult::Value(Value::null())),
    }
}

pub fn regexp_symbol_match(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@match receiver is not an object",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let flags = interp.get_property_value(module, this, &Value::string("flags"), this)?;
    let flags = string_value(interp, module, flags)?;
    let global = flags.as_str().contains('g');
    if !global {
        return regexp_exec_value(interp, module, this, &input).map(NativeResult::Value);
    }
    let full_unicode = flags.as_str().contains('u') || flags.as_str().contains('v');
    set_regexp_last_index(interp, module, this, Value::integer(0))?;
    let mut matches = Vec::new();
    loop {
        let result = regexp_exec_value(interp, module, this, &input)?;
        if result.is_null() {
            break;
        }
        let matched = interp.get_property_value(module, &result, &Value::string("0"), &result)?;
        let matched = string_value(interp, module, matched)?;
        matches.push(Value::string(matched.clone()));
        if matched.is_empty() {
            let last =
                interp.get_property_value(module, this, &Value::string("lastIndex"), this)?;
            let last = interp.to_length_value(module, last)?;
            let next = advance_string_index(&input, last, full_unicode);
            set_regexp_last_index(interp, module, this, length_value(next))?;
        }
    }
    Ok(NativeResult::Value(if matches.is_empty() {
        Value::null()
    } else {
        make_array(matches, interp.array_prototype())
    }))
}

/// ECMA-262 `SpeciesConstructor(O, %RegExp%)` for the RegExp family. Mirrors
/// the observable steps: `Get(O, "constructor")` (abrupt/getter observable),
/// the undefined/non-object/`@@species` null-undefined falls back to
/// `%RegExp%`, and a non-constructor species throws a TypeError.
pub fn regexp_species_constructor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    source: &Value,
) -> Result<Value, InterpError> {
    let default = interp
        .regexp_constructor()
        .ok_or_else(|| InterpError::Throw(type_error_value("missing %RegExp% intrinsic")))?;
    let constructor =
        interp.get_property_value(module, source, &Value::string("constructor"), source)?;
    if constructor.is_undefined() {
        return Ok(default);
    }
    if !constructor.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp constructor property is not an object",
        )));
    }
    let species = interp.get_property_value(
        module,
        &constructor,
        &Value::symbol(js_runtime::value::JsSymbol::species()),
        &constructor,
    )?;
    if species.is_null() || species.is_undefined() {
        return Ok(default);
    }
    if !species
        .as_function()
        .is_some_and(|function| function.is_constructor)
    {
        return Err(InterpError::Throw(type_error_value(
            "RegExp species is not a constructor",
        )));
    }
    Ok(species)
}

pub fn regexp_symbol_match_all(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    // 1. Let R be the this value.
    // 2. If Type(R) is not Object, throw a TypeError exception.
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@matchAll receiver is not an object",
        )));
    }
    // 3. Let S be ? ToString(string).
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    // 4. Let C be ? SpeciesConstructor(R, %RegExp%).
    let constructor = regexp_species_constructor(interp, module, this)?;
    // 5. Let flags be ? ToString(? Get(R, "flags")).
    let flags = interp.get_property_value(module, this, &Value::string("flags"), this)?;
    let flags = string_value(interp, module, flags)?;
    // 6. Let matcher be ? Construct(C, « R, flags »). Constructing the species
    // (or %RegExp%) runs its own observable IsRegExp(pattern) step.
    let matcher = interp.construct_value(
        module,
        constructor.clone(),
        vec![this.clone(), Value::string(flags.clone())],
        constructor,
    )?;
    // 7. Let lastIndex be ? ToLength(? Get(R, "lastIndex")).
    let last_index = interp.get_property_value(module, this, &Value::string("lastIndex"), this)?;
    let last_index = interp.to_length_value(module, last_index)?;
    // 8. Perform ? Set(matcher, "lastIndex", lastIndex, true).
    set_regexp_last_index(interp, module, &matcher, length_value(last_index))?;
    // 9-12. global / fullUnicode derive from `flags` (never `Get(matcher, ...)`).
    let global = flags.as_str().contains('g');
    let unicode = flags.as_str().contains('u') || flags.as_str().contains('v');

    let iterator = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = iterator.borrow_mut();
        data.class = "RegExp String Iterator";
        data.proto = interp.regexp_string_iterator_prototype();
        data.set_regexp_string_iterator(Some(js_runtime::object::RegExpStringIteratorData {
            regexp: matcher,
            string: input,
            global,
            unicode,
            done: false,
        }));
    }
    Ok(NativeResult::Value(Value::object(iterator)))
}

pub fn regexp_string_iterator_next(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let iterator = obj_as_object(this)
        .cloned()
        .ok_or_else(|| InterpError::Throw(type_error_value("invalid RegExp string iterator")))?;
    let state = iterator
        .borrow()
        .regexp_string_iterator()
        .cloned()
        .ok_or_else(|| InterpError::Throw(type_error_value("invalid RegExp string iterator")))?;
    if state.done {
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }

    let result = regexp_exec_value(interp, module, &state.regexp, &state.string)?;
    if result.is_null() {
        iterator
            .borrow_mut()
            .regexp_string_iterator_mut()
            .unwrap()
            .done = true;
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    if !result.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp exec must return an object or null",
        )));
    }
    if !state.global {
        iterator
            .borrow_mut()
            .regexp_string_iterator_mut()
            .unwrap()
            .done = true;
        return Ok(NativeResult::Value(crate::interp::iter_result(
            result, false,
        )));
    }

    let matched = interp.get_property_value(module, &result, &Value::string("0"), &result)?;
    let matched = string_value(interp, module, matched)?;
    if matched.is_empty() {
        let last_index = interp.get_property_value(
            module,
            &state.regexp,
            &Value::string("lastIndex"),
            &state.regexp,
        )?;
        let last_index = interp.to_length_value(module, last_index)?;
        let next = advance_string_index(&state.string, last_index, state.unicode);
        set_regexp_last_index(interp, module, &state.regexp, length_value(next))?;
    }
    Ok(NativeResult::Value(crate::interp::iter_result(
        result, false,
    )))
}

pub fn regexp_symbol_search(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@search receiver is not an object",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let previous = interp.get_property_value(module, this, &Value::string("lastIndex"), this)?;
    if !crate::interp::same_value_runtime(&previous, &Value::integer(0)) {
        set_regexp_last_index(interp, module, this, Value::integer(0))?;
    }
    let result = regexp_exec_value(interp, module, this, &input)?;
    let current = interp.get_property_value(module, this, &Value::string("lastIndex"), this)?;
    if !crate::interp::same_value_runtime(&current, &previous) {
        set_regexp_last_index(interp, module, this, previous)?;
    }
    if result.is_null() {
        Ok(NativeResult::Value(Value::integer(-1)))
    } else {
        interp
            .get_property_value(module, &result, &Value::string("index"), &result)
            .map(NativeResult::Value)
    }
}

pub fn split_limit(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    value: Option<&Value>,
) -> Result<usize, InterpError> {
    let Some(value) = value.filter(|value| !value.is_undefined()) else {
        return Ok(u32::MAX as usize);
    };
    let primitive = interp.to_primitive(
        module,
        (*value).clone(),
        crate::interp::ToPrimitiveHint::Number,
    )?;
    let number = crate::interp::to_number_of_primitive(&primitive)?;
    let number = match number.data() {
        ValueData::Integer(value) => *value as f64,
        ValueData::Number(value) => *value,
        _ => unreachable!("ToNumber returned a non-number"),
    };
    Ok(if !number.is_finite() || number == 0.0 {
        0
    } else {
        number.trunc().rem_euclid(4_294_967_296.0) as usize
    })
}

pub fn regexp_symbol_split(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    regexp: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !regexp.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "RegExp @@split receiver is not an object",
        )));
    }
    let input = string_value(
        interp,
        module,
        args.first().cloned().unwrap_or_else(Value::undefined),
    )?;
    let constructor = regexp_species_constructor(interp, module, regexp)?;
    let flags = interp.get_property_value(module, regexp, &Value::string("flags"), regexp)?;
    let flags = string_value(interp, module, flags)?;
    let full_unicode = flags.as_str().contains('u') || flags.as_str().contains('v');
    let new_flags = if flags.as_str().contains('y') {
        flags.clone()
    } else {
        JsString::from(format!("{}y", flags.as_str()))
    };
    let splitter = interp.construct_value(
        module,
        constructor.clone(),
        vec![regexp.clone(), Value::string(new_flags)],
        constructor,
    )?;
    let limit = split_limit(interp, module, args.get(1))?;
    let array_proto = interp.array_prototype();
    if limit == 0 {
        return Ok(NativeResult::Value(make_array(Vec::new(), array_proto)));
    }
    let size = input.len();
    if size == 0 {
        let result = regexp_exec_value(interp, module, &splitter, &input)?;
        let values = if result.is_null() {
            vec![Value::string(input)]
        } else {
            Vec::new()
        };
        return Ok(NativeResult::Value(make_array(values, array_proto)));
    }

    if let Some(values) = ordinary::split(interp, module, &splitter, &input, full_unicode, limit)? {
        return Ok(NativeResult::Value(make_array(values, array_proto)));
    }

    let mut values = Vec::new();
    let mut p = 0usize;
    let mut q = 0usize;
    while q < size {
        set_regexp_last_index(interp, module, &splitter, length_value(q))?;
        let result = regexp_exec_value(interp, module, &splitter, &input)?;
        if result.is_null() {
            q = advance_string_index(&input, q, full_unicode);
            continue;
        }
        let end =
            interp.get_property_value(module, &splitter, &Value::string("lastIndex"), &splitter)?;
        let end = interp.to_length_value(module, end)?.min(size);
        if end == p {
            q = advance_string_index(&input, q, full_unicode);
            continue;
        }
        values.push(Value::string(JsString::from_code_units(
            input.code_units()[p..q].to_vec(),
        )));
        if values.len() == limit {
            return Ok(NativeResult::Value(make_array(values, array_proto)));
        }
        p = end;
        let length =
            interp.get_property_value(module, &result, &Value::string("length"), &result)?;
        let captures = interp.to_length_value(module, length)?.saturating_sub(1);
        for index in 1..=captures {
            let capture = interp.get_property_value(
                module,
                &result,
                &Value::string(index.to_string()),
                &result,
            )?;
            values.push(capture);
            if values.len() == limit {
                return Ok(NativeResult::Value(make_array(values, array_proto)));
            }
        }
        q = p;
    }
    values.push(Value::string(JsString::from_code_units(
        input.code_units()[p..size].to_vec(),
    )));
    Ok(NativeResult::Value(make_array(values, array_proto)))
}

// ============================================================================
// CopyDataProperties — shared runtime helper for object spread and object rest
// ============================================================================
//
// ECMA-262 reference: `CopyDataProperties ( target, source, excludedItems )`.
//
// Both object-spread (`{ ...x }`) and object-rest (`{ a, ...rest }`) lower to
// the same opcode, which calls this helper. The handler in `interp.rs` is
// responsible for creating a fresh ordinary object whose `[[Prototype]]` is the
// current realm's `%ObjectPrototype%`; this function only writes the copied
// properties onto that target.
//
// Stack contract consumed by the `CopyDataProperties` opcode:
//     [target, source, excluded]  ->  [target]
// where `excluded` is an `Array` whose elements are the already-evaluated
// property keys (strings or symbols) to omit from the rest.


pub fn wire_regexp_constructor(realm: &mut js_runtime::Realm) {
    let Some(constructor) = realm.globals.get("RegExp").cloned() else {
        return;
    };
    install_native_static_methods(&constructor, &[("escape", id::REGEXP_ESCAPE, 1)]);
    if let Some(function) = constructor.as_function() {
        function.object.borrow_mut().insert_symbol_property(
            js_runtime::value::JsSymbol::species().id,
            PropertyDescriptor::Accessor {
                get: Some(native_fn_with_length(
                    "get [Symbol.species]",
                    id::ARRAY_BUFFER_SPECIES,
                    0,
                )),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    let prototype = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = prototype.borrow_mut();
        data.class = "Object";
        data.proto = realm.object_proto.clone().map(Value::object);
        let attr = Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        };
        for (name, native, length) in [
            ("compile", id::REGEXP_COMPILE, 2),
            ("exec", id::REGEX_EXEC, 1),
            ("test", id::REGEX_TEST, 1),
            ("toString", id::REGEX_TO_STRING, 0),
        ] {
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: native_fn_with_length(name, native, length),
                    attr,
                },
            );
        }
        for (symbol, name, native, length) in [
            (
                js_runtime::value::JsSymbol::r#match(),
                "[Symbol.match]",
                id::REGEXP_SYMBOL_MATCH,
                1,
            ),
            (
                js_runtime::value::JsSymbol::match_all(),
                "[Symbol.matchAll]",
                id::REGEXP_SYMBOL_MATCH_ALL,
                1,
            ),
            (
                js_runtime::value::JsSymbol::search(),
                "[Symbol.search]",
                id::REGEXP_SYMBOL_SEARCH,
                1,
            ),
            (
                js_runtime::value::JsSymbol::replace(),
                "[Symbol.replace]",
                id::REGEXP_SYMBOL_REPLACE,
                2,
            ),
            (
                js_runtime::value::JsSymbol::split(),
                "[Symbol.split]",
                id::REGEXP_SYMBOL_SPLIT,
                2,
            ),
        ] {
            data.insert_symbol_property(
                symbol.id,
                PropertyDescriptor::Data {
                    value: native_fn_with_length(name, native, length),
                    attr,
                },
            );
        }
        data.insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor.clone(),
                attr,
            },
        );
        // `%RegExpPrototype%` carries the `source`/`flags`/flag getters as
        // ACCESSOR properties (ECMA-262 22.2.5): each getter brand-checks the
        // receiver against the `[[OriginalSource]]`/`[[OriginalFlags]]` internal
        // slot and returns the sentinel only for `%RegExpPrototype%` itself.
        // Installing them as accessors (not data properties) is what makes a
        // user `Object.defineProperty(re, "flags", …)` observable: the ordinary
        // Get walks the receiver's own properties first, then invokes this
        // getter — whose `Get(R, "flags")` inside `String.prototype.matchAll`
        // must surface the user's accessor returning `undefined` (→ TypeError).
        let getter_attr = Attribute {
            writable: false,
            enumerable: false,
            configurable: true,
        };
        for (name, native) in [
            ("source", id::REGEXP_PROTO_SOURCE),
            ("flags", id::REGEXP_PROTO_FLAGS),
            ("global", id::REGEXP_PROTO_GLOBAL),
            ("hasIndices", id::REGEXP_PROTO_HAS_INDICES),
            ("ignoreCase", id::REGEXP_PROTO_IGNORE_CASE),
            ("multiline", id::REGEXP_PROTO_MULTILINE),
            ("dotAll", id::REGEXP_PROTO_DOT_ALL),
            ("unicode", id::REGEXP_PROTO_UNICODE),
            ("unicodeSets", id::REGEXP_PROTO_UNICODE_SETS),
            ("sticky", id::REGEXP_PROTO_STICKY),
        ] {
            data.insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(native_fn_with_length(&format!("get {name}"), native, 0)),
                    set: None,
                    attr: getter_attr,
                },
            );
        }
    }
    if let Some(object) = crate::interp::obj_as_object(&constructor) {
        object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(prototype.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    realm.regexp_proto = Some(prototype);
}
