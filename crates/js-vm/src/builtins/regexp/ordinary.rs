//! Non-observable portions of RegExp algorithms. Always resolve live
//! descriptors after user code, including coercions and species construction.
use super::*;

pub(super) fn builtin_exec(interp: &Interpreter, exec: &Value) -> bool {
    same_builtin(interp, exec, id::REGEX_EXEC)
}

pub(super) fn same_builtin(interp: &Interpreter, exec: &Value, expected: u16) -> bool {
    exec.as_function().is_some_and(|f| {
        if f.native != Some(expected)
            || f.bound_target.is_some()
            || f.bound_this.is_some()
            || !f.bound_args.is_empty()
        {
            return false;
        }
        let object = f.object.borrow();
        object.proxy().is_none()
            && object
                .function_realm()
                .is_none_or(|id| *id == interp.current_realm_id())
    })
}

struct PlainExec {
    program: Rc<crate::regex::RegexProgram>,
    sticky: bool,
    global: bool,
}

/// Check the live method and lastIndex after all observable setup. A
/// successful check permits consecutive builtin calls only until the
/// next possible callback. Never cache the answer across JS operations.
fn plain_exec(interp: &Interpreter, value: &Value) -> Option<PlainExec> {
    let ValueData::Object(object) = value.data() else {
        return None;
    };
    let data = object.borrow();
    let regexp = data.regexp()?;
    if data.proxy().is_some() || !interp.can_inline_call() {
        return None;
    }
    let PropertyDescriptor::Data { attr, .. } = data.properties.get("lastIndex")? else {
        return None;
    };
    if !attr.writable {
        return None;
    }
    let is_exec = |desc: &PropertyDescriptor| matches!(desc, PropertyDescriptor::Data { value, .. } if builtin_exec(interp, value));
    let builtin = if let Some(desc) = data.properties.get("exec") {
        is_exec(desc)
    } else {
        let proto = obj_as_object(data.proto.as_ref()?)?;
        if !Gc::ptr_eq(proto, obj_as_object(&interp.regexp_prototype()?)?) {
            return None;
        }
        let parent = proto.borrow();
        is_exec(parent.properties.get("exec")?)
    };
    if !builtin {
        return None;
    }
    Some(PlainExec {
        program: regexp.cached_program.clone()?.downcast().ok()?,
        sticky: regexp.flags.contains('y'),
        global: regexp.flags.contains('g'),
    })
}

pub(super) const FLAGS: [(&str, char, u16); 8] = [
    ("hasIndices", 'd', id::REGEXP_PROTO_HAS_INDICES),
    ("global", 'g', id::REGEXP_PROTO_GLOBAL),
    ("ignoreCase", 'i', id::REGEXP_PROTO_IGNORE_CASE),
    ("multiline", 'm', id::REGEXP_PROTO_MULTILINE),
    ("dotAll", 's', id::REGEXP_PROTO_DOT_ALL),
    ("unicode", 'u', id::REGEXP_PROTO_UNICODE),
    ("unicodeSets", 'v', id::REGEXP_PROTO_UNICODE_SETS),
    ("sticky", 'y', id::REGEXP_PROTO_STICKY),
];

pub(super) fn flags(interp: &Interpreter, value: &Value) -> Option<JsString> {
    let ValueData::Object(object) = value.data() else {
        return None;
    };
    let data = object.borrow();
    let matcher = data.regexp()?;
    let prototype = obj_as_object(data.proto.as_ref()?)?;
    if data.proxy().is_some()
        || !Gc::ptr_eq(prototype, obj_as_object(&interp.regexp_prototype()?)?)
        || !interp.can_inline_call()
    {
        return None;
    }
    let parent = prototype.borrow();
    for (key, _, expected) in FLAGS {
        if data.properties.get(key).is_some() {
            return None;
        }
        let PropertyDescriptor::Accessor {
            get: Some(getter), ..
        } = parent.properties.get(key)?
        else {
            return None;
        };
        if !same_builtin(interp, getter, expected) {
            return None;
        }
    }
    // compile_regexp canonicalizes the order when installing the matcher.
    Some(JsString::from(matcher.flags.as_str()))
}

pub(super) fn split(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    splitter: &Value,
    input: &JsString,
    unicode: bool,
    limit: usize,
) -> Result<Option<Vec<Value>>, InterpError> {
    let Some(exec) = plain_exec(interp, splitter) else {
        return Ok(None);
    };
    if !exec.sticky || exec.program.unicode != unicode || exec.program.needs_backtrack {
        return Ok(None);
    }
    split_builtin(interp, module, splitter, &exec.program, input, limit).map(Some)
}

/// A real sticky splitter with ordinary writable lastIndex and built-in
/// exec has no observable operations between consecutive probes. A single
/// ordered unanchored search finds the first successful sticky position.
/// A species constructor may have retained the splitter, so publish the
/// last attempted position even on a miss or an early limit.
fn split_builtin(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    splitter: &Value,
    program: &crate::regex::RegexProgram,
    input: &JsString,
    limit: usize,
) -> Result<Vec<Value>, InterpError> {
    let mut values = Vec::new();
    let size = input.len();
    let address = obj_as_object(splitter).expect("ordinary splitter").addr();
    let mut p = 0;
    let mut q = 0;
    while q < size {
        let result = program.exec_cached(input, q, address, false);
        let Some((m, start, end)) = result.and_then(|m| {
            let (start, end) = m.full_match_utf16()?;
            (start < size).then_some((m, start, end))
        }) else {
            set_regexp_last_index(interp, module, splitter, Value::integer(0))?;
            break;
        };
        set_regexp_last_index(interp, module, splitter, length_value(end))?;
        remember_match(interp, input, &m);
        if end == p {
            q = advance_string_index(input, start, program.unicode);
            continue;
        }
        values.push(Value::string(capture_string(input, (p, start))));
        if values.len() == limit {
            return Ok(values);
        }
        for range in &m.captures_utf16[1..] {
            values.push(range.map_or_else(Value::undefined, |r| {
                Value::string(capture_string(input, r))
            }));
            if values.len() == limit {
                return Ok(values);
            }
        }
        p = end;
        q = end;
    }
    values.push(Value::string(capture_string(input, (p, size))));
    Ok(values)
}

/// With an immutable string replacement the substitution of builtin
/// captures has no callbacks. Stream ranges in order without allocating
/// match arrays. Custom exec and function replacers keep the two passes.
pub(super) fn replace(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    regexp: &Value,
    input: &JsString,
    replacement: &JsString,
    global: bool,
    unicode: bool,
) -> Result<Option<JsString>, InterpError> {
    let Some(exec) = plain_exec(interp, regexp) else {
        return Ok(None);
    };
    if exec.global != global || exec.program.unicode != unicode {
        return Ok(None);
    }
    let template = replacement.code_units().contains(&(b'$' as u16));
    let mut output = Vec::new();
    let mut cursor = 0;
    let mut changed = false;
    while let Some((_, program, m)) = regexp_builtin_exec(interp, module, regexp, input.clone())? {
        let (start, end) = m.full_match_utf16().expect("successful builtin match");
        if start >= cursor {
            if !changed {
                output.reserve(input.len());
                changed = true;
            }
            append_string_units(&mut output, &input.code_units()[cursor..start])?;
            if template {
                let captures: Vec<_> = m.captures_utf16[1..]
                    .iter()
                    .map(|range| range.map(|range| capture_string(input, range)))
                    .collect();
                let groups = regexp_groups(&program, &m, input);
                let matched = capture_string(input, (start, end));
                let substitution = substitute_replacement_values(
                    interp,
                    module,
                    replacement,
                    input,
                    start,
                    &matched,
                    &captures,
                    &groups,
                )?;
                append_string_units(&mut output, substitution.code_units())?;
            } else {
                append_string_units(&mut output, replacement.code_units())?;
            }
            cursor = end;
        }
        if !global {
            break;
        }
        if end == start {
            let next = advance_string_index(input, end, unicode);
            set_regexp_last_index(interp, module, regexp, length_value(next))?;
        }
    }
    if !changed {
        return Ok(Some(input.clone()));
    }
    append_string_units(&mut output, &input.code_units()[cursor..])?;
    Ok(Some(JsString::from_code_units(output)))
}
