//! JSON.parse/stringify/rawJSON（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// `JSON.rawJSON ( text )` (ES2025 json-parse-with-source): ToString(text)
/// must be valid JSON denoting a *primitive* (objects and arrays are
/// rejected); the result is a frozen null-prototype `{ rawJSON: text }`
/// object carrying the [[IsRawJSON]] slot.
pub fn json_raw_json(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let text = args.first().cloned().unwrap_or_else(Value::undefined);
    let json_string: String = match text.data() {
        ValueData::String(value) => value.as_str().to_string(),
        _ => {
            let primitive =
                interp.to_primitive(module, text, crate::interp::ToPrimitiveHint::String)?;
            crate::interp::to_string_of_primitive(&primitive)?
        }
    };
    // ES2025 §25.6.2: the text must be a JSONParseText with NO leading or
    // trailing whitespace (stricter than %JSON.parse%).
    if json_string.len() != json_string
        .trim_matches(js_runtime::value::is_str_white_space)
        .len()
    {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("JSON.rawJSON text must not be surrounded by whitespace")],
            "SyntaxError",
        )));
    }
    // Validate against the ECMA-404 grammar; reject objects and arrays.
    let is_primitive = parse_json_intrinsic(json_string.as_str(), None, None)
        .ok()
        .map(|parsed| {
            !parsed.is_object() && !matches!(parsed.data(), ValueData::Object(_))
        })
        .unwrap_or(false);
    if !is_primitive {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("not a valid JSON primitive")],
            "SyntaxError",
        )));
    }
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.set_is_raw_json(true);
        // OrdinaryObjectCreate(null) — no inherited members.
        data.set_explicit_null_prototype(true);
        // OrdinaryObjectCreate(null) + CreateDataPropertyOrThrow +
        // SetIntegrityLevel(frozen): writable/configurable false.
        data.insert_string_property(
            "rawJSON".into(),
            PropertyDescriptor::Data {
                value: Value::string(json_string),
                attr: Attribute {
                    writable: false,
                    enumerable: true,
                    configurable: false,
                },
            },
        );
    }
    Ok(NativeResult::Value(Value::object(object)))
}

pub fn json_stringify(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let replacer = args.get(1).cloned().unwrap_or_else(Value::undefined);
    // 25.5.2.1 steps 3–4: a callable replacer, or an array-shaped one that
    // supplies an ordered duplicate-free property list.
    let (replacer_function, property_list) = if replacer.is_object() {
        let is_array = interp.is_array_value(&replacer)?;
        if interp.is_callable_value(&replacer)? {
            (Some(replacer.clone()), None)
        } else if is_array {
            (
                None,
                Some(json_replacer_property_list(interp, module, &replacer)?),
            )
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    // Steps 5–8: the gap — a number clamps to ≤10 spaces, a string to its
    // first 10 characters (with String/Number wrapper unwrapping).
    let mut space = args.get(2).cloned().unwrap_or_else(Value::undefined);
    if let ValueData::Object(object) = space.data() {
        // Step 7: ONLY String/Number wrapper objects unwrap, OBSERVABLY
        // (ToNumber / ToString run the user's valueOf / toString); any other
        // object leaves the gap empty WITHOUT running user conversion.
        let slot = object.borrow().primitive_slot().cloned();
        match slot {
            Some(slot) if slot.brand == js_runtime::object::PrimitiveBrand::Number => {
                space = to_number_observable(interp, module, space.clone())?
            }
            Some(slot) if slot.brand == js_runtime::object::PrimitiveBrand::String => {
                let prim = interp.to_primitive(
                    module,
                    space.clone(),
                    crate::interp::ToPrimitiveHint::String,
                )?;
                space = Value::string(crate::interp::to_string_of_primitive(&prim)?);
            }
            _ => {}
        }
    }
    let gap = match space.data() {
        ValueData::Integer(n) => " ".repeat((*n).clamp(0, 10) as usize),
        ValueData::Number(n) => " ".repeat((n.trunc().clamp(0.0, 10.0)) as usize),
        ValueData::String(text) => text.as_str().chars().take(10).collect(),
        _ => String::new(),
    };
    // Step 9: serialize through the «"" → value» wrapper so the top-level
    // value observes the same replacer/toJSON pipeline as nested ones.
    let object_proto = interp.object_prototype();
    let mut context = JsonStringifyContext {
        interp,
        module,
        stack: Vec::new(),
        property_list,
        replacer_function,
        gap,
        indent: String::new(),
    };
    let wrapper = js_runtime::object::ObjectData::new_handle();
    wrapper.borrow_mut().proto = object_proto;
    wrapper.borrow_mut().insert_string_property(
        "".into(),
        PropertyDescriptor::Data {
            value,
            attr: Attribute::writable(),
        },
    );
    let wrapper = Value::object(wrapper);
    Ok(NativeResult::Value(
        match context.serialize_property(&wrapper, "")? {
            Some(serialized) => Value::string(serialized),
            None => Value::undefined(),
        },
    ))
}

pub struct JsonStringifyContext<'a, 'm> {
    interp: &'a mut Interpreter,
    module: &'a BytecodeGraph<'m>,
    /// Active ancestors only: repeated sibling references are not cycles.
    stack: Vec<js_runtime::object::JsObject>,
    /// Ordered, duplicate-free names supplied by an array replacer.
    property_list: Option<Vec<String>>,
    /// A callable replacer invoked as `Call(replacer, holder, «key, value»)`
    /// before unwrapping.
    replacer_function: Option<Value>,
    /// The indentation unit from the `space` argument ("" disables pretty
    /// printing).
    gap: String,
    /// Current indentation (gap repeated by nesting depth).
    indent: String,
}

pub fn json_replacer_property_list(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    replacer: &Value,
) -> Result<Vec<String>, InterpError> {
    let length_value =
        interp.get_property_value(module, replacer, &Value::string("length"), replacer)?;
    let length = interp.to_length_value(module, length_value)?;
    let mut names = Vec::new();
    for index in 0..length {
        let item = interp.get_property_value(
            module,
            replacer,
            &Value::string(index.to_string()),
            replacer,
        )?;
        let name = match item.data() {
            ValueData::String(_) | ValueData::Integer(_) | ValueData::Number(_) => {
                Some(crate::interp::to_string_of_primitive(&item)?)
            }
            ValueData::Object(object) => {
                let brand = object.borrow().primitive_slot().map(|slot| slot.brand);
                match brand {
                    Some(js_runtime::object::PrimitiveBrand::String)
                    | Some(js_runtime::object::PrimitiveBrand::Number) => {
                        let prim = interp.to_primitive(
                            module,
                            item.clone(),
                            crate::interp::ToPrimitiveHint::String,
                        )?;
                        Some(crate::interp::to_string_of_primitive(&prim)?)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(name) = name {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    Ok(names)
}

impl JsonStringifyContext<'_, '_> {
    /// `SerializeJSONProperty(state, key, holder)` — the observable Get of
    /// `holder[key]`, then the shared value pipeline.
    fn serialize_property(
        &mut self,
        holder: &Value,
        key: &str,
    ) -> Result<Option<String>, InterpError> {
        let value = self.interp.get_property_value(
            self.module,
            holder,
            &Value::string(key),
            holder,
        )?;
        self.serialize_value(holder, key, &value)
    }

    /// SerializeJSONProperty steps 2–10: the `toJSON` hook (invoked WITH the
    /// property key), the replacer function, primitive unwrapping, and the
    /// type dispatch.
    fn serialize_value(
        &mut self,
        holder: &Value,
        key: &str,
        value: &Value,
    ) -> Result<Option<String>, InterpError> {
        // Step 2: a `toJSON` on an Object or BigInt runs first, with the key.
        // Date.prototype.toJSON routes through this — it performs a
        // number-hint ToPrimitive on the receiver before returning
        // toISOString(), so the user hook observes the conversion order.
        let value = match value.data() {
            ValueData::Object(_) | ValueData::BigInt(_) => {
                let to_json = self.interp.get_property_value(
                    self.module,
                    value,
                    &Value::string("toJSON"),
                    value,
                )?;
                if to_json.is_function() {
                    self.interp.call_value(
                        self.module,
                        to_json,
                        vec![Value::string(key)],
                        value.clone(),
                    )?
                } else {
                    value.clone()
                }
            }
            _ => value.clone(),
        };
        // Step 3: the replacer function observes (key, value) with the holder
        // as its receiver.
        let value = match &self.replacer_function {
            Some(replacer) => self.interp.call_value(
                self.module,
                replacer.clone(),
                vec![Value::string(key), value.clone()],
                holder.clone(),
            )?,
            None => value,
        };
        // Step 4: unwrap wrapper objects OBSERVABLY — [[NumberData]] runs
        // ToNumber (valueOf first), [[StringData]] runs ToString (toString
        // first); a plain Boolean wrapper keeps its slot value unconverted.
        let value = if let ValueData::Object(object) = value.data() {
            let slot = object.borrow().primitive_slot().cloned();
            match slot {
                Some(slot) if slot.brand == js_runtime::object::PrimitiveBrand::Number => {
                    crate::builtins::to_number_observable(
                        self.interp,
                        self.module,
                        value.clone(),
                    )?
                }
                Some(slot) if slot.brand == js_runtime::object::PrimitiveBrand::String => {
                    let prim = self.interp.to_primitive(
                        self.module,
                        value.clone(),
                        crate::interp::ToPrimitiveHint::String,
                    )?;
                    Value::string(crate::interp::to_string_of_primitive(&prim)?)
                }
                Some(slot) => slot.value,
                None => value,
            }
        } else {
            value
        };
        // ES2025 json-parse-with-source: an [[IsRawJSON]] object serializes
        // verbatim as its `rawJSON` string (the only way a BigInt can appear
        // in JSON.stringify output).
        if let ValueData::Object(handle) = value.data() {
            if handle.borrow().is_raw_json() {
                let raw = self.interp.get_property_value(
                    self.module,
                    &value,
                    &Value::string("rawJSON"),
                    &value,
                )?;
                if let ValueData::String(raw) = raw.data() {
                    return Ok(Some(raw.to_string()));
                }
            }
        }
        Ok(match value.data() {
            ValueData::Null => Some("null".to_string()),
            ValueData::Boolean(value) => Some(value.to_string()),
            ValueData::Integer(value) => Some(value.to_string()),
            ValueData::Number(value) => Some(if value.is_nan() || value.is_infinite() {
                "null".to_string()
            } else {
                json_number(*value)
            }),
            ValueData::String(value) => Some(json_quote_units(value.code_units())),
            ValueData::BigInt(_) => {
                // Step 8: a BigInt that did not come from rawJSON throws.
                return Err(InterpError::Throw(error_ctor(
                    &Value::undefined(),
                    &[Value::string("Do not know how to serialize a BigInt")],
                    "TypeError",
                )));
            }
            ValueData::Undefined | ValueData::Function(..) | ValueData::Symbol(_) => None,
            ValueData::Generator(..) => None,
            ValueData::Object(_) => {
                let object = crate::interp::obj_as_object(&value)
                    .expect("Object branch holds an object")
                    .clone();
                let is_array = self.interp.is_array_value(&value)?;
                Some(self.serialize_object_ex(object, is_array)?)
            }
        })
    }

    fn serialize_object_ex(
        &mut self,
        object: js_runtime::object::JsObject,
        is_array: bool,
    ) -> Result<String, InterpError> {
        if self
            .stack
            .iter()
            .any(|ancestor| Gc::ptr_eq(ancestor, &object))
        {
            return Err(InterpError::Throw(error_ctor(
                &Value::undefined(),
                &[Value::string("Converting circular structure to JSON")],
                "TypeError",
            )));
        }
        self.stack.push(object.clone());
        let result = if is_array {
            self.serialize_array(&object)
        } else {
            self.serialize_ordinary_object(&object)
        };
        self.stack.pop();
        result
    }

    fn serialize_array(
        &mut self,
        object: &js_runtime::object::JsObject,
    ) -> Result<String, InterpError> {
        let receiver = Value::object(object.clone());
        // Observable `Get(array, "length")` + ToLength (a Proxy's handler or
        // a length accessor runs here).
        let length_value = self.interp.get_property_value(
            self.module,
            &receiver,
            &Value::string("length"),
            &receiver,
        )?;
        let length = self.interp.to_length_value(self.module, length_value)?;
        let saved_indent = self.indent.clone();
        self.indent = format!("{}{}", self.indent, self.gap);
        let mut parts = Vec::with_capacity(length);
        for index in 0..length {
            let key = index.to_string();
            let element = self.interp.get_property_value(
                self.module,
                &receiver,
                &Value::string(key.clone()),
                &receiver,
            )?;
            parts.push(
                self.serialize_value(&receiver, &key, &element)?
                    .unwrap_or_else(|| "null".to_string()),
            );
        }
        self.indent = saved_indent;
        Ok(if parts.is_empty() {
            "[]".to_string()
        } else if self.gap.is_empty() {
            format!("[{}]", parts.join(","))
        } else {
            let step = format!("{}{}", self.indent, self.gap);
            format!(
                "[\n{}\n{}]",
                parts
                    .iter()
                    .map(|part| format!("{step}{part}"))
                    .collect::<Vec<_>>()
                    .join(",\n"),
                self.indent
            )
        })
    }

    fn serialize_ordinary_object(
        &mut self,
        object: &js_runtime::object::JsObject,
    ) -> Result<String, InterpError> {
        let uses_property_list = self.property_list.is_some();
        let receiver = Value::object(object.clone());
        let keys = match &self.property_list {
            Some(property_list) => property_list.clone(),
            None => {
                // EnumerableOwnPropertyNames(value, key) through the
                // observable [[OwnPropertyKeys]] / [[GetOwnProperty]] pair —
                // a Proxy's traps run.
                let all_keys = self.interp.own_property_keys(self.module, &receiver)?;
                let mut keys = Vec::new();
                for key in all_keys {
                    let PropertyKey::String(name) = key else { continue };
                    let is_enumerable = self
                        .interp
                        .get_own_property(self.module, &receiver, &PropertyKey::String(name.clone()))?
                        .is_some_and(|descriptor| descriptor.enumerable());
                    if is_enumerable {
                        keys.push(name);
                    }
                }
                keys
            }
        };
        let saved_indent = self.indent.clone();
        self.indent = format!("{}{}", self.indent, self.gap);
        let mut parts = Vec::new();
        for name in keys {
            let _ = uses_property_list;
            let property = self.interp.get_property_value(
                self.module,
                &receiver,
                &Value::string(name.as_str()),
                &receiver,
            )?;
            if let Some(serialized) = self.serialize_value(&receiver, &name, &property)? {
                // With a non-empty gap the key/value separator is ": ".
                let separator = if self.gap.is_empty() { ":" } else { ": " };
                parts.push(format!("{}{}{}", json_quote(&name), separator, serialized));
            }
        }
        self.indent = saved_indent;
        Ok(if parts.is_empty() {
            "{}".to_string()
        } else if self.gap.is_empty() {
            format!("{{{}}}", parts.join(","))
        } else {
            let step = format!("{}{}", self.indent, self.gap);
            format!(
                "{{\n{}\n{}}}",
                parts
                    .iter()
                    .map(|part| format!("{step}{part}"))
                    .collect::<Vec<_>>()
                    .join(",\n"),
                self.indent
            )
        })
    }
}

pub fn json_quote(s: &str) -> String {
    json_quote_units(&s.encode_utf16().collect::<Vec<u16>>())
}

/// QuoteJSONString over the string's UTF-16 code units (ES2025): named
/// escapes for \b \t \n \f \r, \uXXXX for every other C0 control and U+007F,
/// and — the well-formed-stringify rule — an UNPAIRED surrogate is escaped
/// as `\udXXX` instead of being emitted raw. A paired surrogate is combined
/// and printed as its scalar.
pub fn json_quote_units(units: &[u16]) -> String {
    let mut out = String::from("\"");
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x09 => out.push_str("\\t"),
            0x0A => out.push_str("\\n"),
            0x0C => out.push_str("\\f"),
            0x0D => out.push_str("\\r"),
            0xD800..=0xDBFF
                if i + 1 < units.len() && (0xDC00..=0xDFFF).contains(&units[i + 1]) =>
            {
                let scalar = 0x10000
                    + ((u as u32 - 0xD800) << 10)
                    + (units[i + 1] as u32 - 0xDC00);
                out.push(char::from_u32(scalar).expect("paired surrogate is a scalar"));
                i += 2;
                continue;
            }
            0xD800..=0xDFFF => out.push_str(&format!("\\u{u:04x}")),
            u if u < 0x20 || u == 0x7F => out.push_str(&format!("\\u{u:04x}")),
            u => out.push(char::from_u32(u as u32).unwrap_or('\u{FFFD}')),
        }
        i += 1;
    }
    out.push('"');
    out
}

pub fn json_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e21 {
        format!("{}", n as i64)
    } else {
        format!("{}", n)
    }
}

// ---- Error constructors ---------------------------------------------------

pub fn json_parse(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let input = args.first().cloned().unwrap_or_else(Value::undefined);
    let primitive = interp.to_primitive(module, input, crate::interp::ToPrimitiveHint::String)?;
    let source = crate::interp::to_string_of_primitive(&primitive)?;
    let unfiltered = parse_json_intrinsic(
        &source,
        interp.array_prototype(),
        interp.object_prototype(),
    )
    .map_err(|error| {
        InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string(error)],
            "SyntaxError",
        ))
    })?;
    // 25.5.2.2 step 4: a callable reviver runs InternalizeJSONProperty over
    // the «"" → unfiltered» wrapper. json-parse-with-source: the reviver
    // receives a third `context` argument carrying each primitive's original
    // source text.
    let reviver = args.get(1).cloned().unwrap_or_else(Value::undefined);
    if !reviver.is_function() {
        return Ok(NativeResult::Value(unfiltered));
    }
    let (_unfiltered_unused, source_tree) = parse_json_with_source_tree(
        &source,
        interp.array_prototype(),
        interp.object_prototype(),
    )
    .map_err(|error| {
        InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string(error)],
            "SyntaxError",
        ))
    })?;
    let object_proto = interp.object_prototype();
    let root = js_runtime::object::ObjectData::new_handle();
    root.borrow_mut().proto = object_proto;
    root.borrow_mut().insert_string_property(
        "".into(),
        PropertyDescriptor::Data {
            value: unfiltered,
            attr: Attribute::writable(),
        },
    );
    let root = Value::object(root);
    let internalized =
        internalize_json_property(interp, module, &root, "", &reviver, &source_tree)?;
    Ok(NativeResult::Value(internalized))
}

/// InternalizeJSONProperty (25.5.2.2.1): a post-order walk. Children are
/// internalized first (deleting keys whose reviver returned `undefined`),
/// then the reviver itself observes each `(name, value)` pair with the
/// holder as receiver.
pub fn internalize_json_property(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    holder: &Value,
    name: &str,
    reviver: &Value,
    node: &std::rc::Rc<JsonSourceNode>,
) -> Result<Value, InterpError> {
    let value = interp.get_property_value(module, holder, &Value::string(name), holder)?;
    let value = if value.is_object() {
        let is_array = interp.is_array_value(&value)?;
        if is_array {
            // Observable length read + ToLength (Proxy handlers run).
            let length_value = interp.get_property_value(
                module,
                &value,
                &Value::string("length"),
                &value,
            )?;
            let length = interp.to_length_value(module, length_value)?;
            let mut index = 0usize;
            while index < length {
                let key = index.to_string();
                let child_node = node
                    .children
                    .iter()
                    .find(|(child, _)| *child == key)
                    .map(|(_, child)| child.clone())
                    .unwrap_or_else(|| {
                        std::rc::Rc::new(JsonSourceNode { source: None, children: Vec::new() })
                    });
                let new_element = internalize_json_property(
                    interp,
                    module,
                    &value,
                    &key,
                    reviver,
                    &child_node,
                )?;
                if new_element.is_undefined() {
                    // `Perform ? val.[[Delete]](P)` — a `false` result (a
                    // non-configurable property) is silently ignored.
                    let _ = interp.delete_property_value(
                        module,
                        &value,
                        &Value::string(key.clone()),
                    )?;
                } else {
                    // `Perform ? CreateDataProperty(val, P, newElement)` — no
                    // OrThrow: a rejected definition (a non-configurable
                    // existing property) is silently ignored.
                    let rejected = interp
                        .get_own_property(module, &value, &PropertyKey::from_str(key.as_str()))?
                        .is_some_and(|descriptor| !descriptor.configurable());
                    if !rejected {
                        let _ = interp.create_data_property(
                            module,
                            &value,
                            &PropertyKey::from_str(key.as_str()),
                            new_element,
                        )?;
                    }
                }
                index += 1;
            }
        } else {
            // EnumerableOwnPropertyNames(value, key): the shared Proxy-aware
            // [[OwnPropertyKeys]] (an `ownKeys` trap runs, and its throws
            // propagate — reviver-object-own-keys-err), snapshot-filtered to
            // ENUMERABLE OWN properties UP FRONT — a reviver that deletes or
            // adds properties mid-walk cannot change the walk (a deleted key
            // stays in the list, and its Get falls through to the prototype
            // chain, per node's observable behavior).
            let keys = interp
                .own_property_keys(module, &value)?
                .into_iter()
                .filter_map(|key| match key {
                    PropertyKey::String(name) => Some(name),
                    PropertyKey::Symbol(_) => None,
                })
                .filter(|key| {
                    matches!(
                        interp.get_own_property(
                            module,
                            &value,
                            &PropertyKey::from_str(key.as_str()),
                        ),
                        Ok(Some(descriptor)) if descriptor.enumerable()
                    )
                })
                .collect::<Vec<_>>();
            for key in keys {
                let child_node = node
                    .children
                    .iter()
                    .find(|(child, _)| *child == key)
                    .map(|(_, child)| child.clone())
                    .unwrap_or_else(|| {
                        std::rc::Rc::new(JsonSourceNode { source: None, children: Vec::new() })
                    });
                let new_element = internalize_json_property(
                    interp,
                    module,
                    &value,
                    &key,
                    reviver,
                    &child_node,
                )?;
                if new_element.is_undefined() {
                    // `Perform ? val.[[Delete]](P)` — a `false` result (a
                    // non-configurable property) is silently ignored.
                    let _ = interp.delete_property_value(
                        module,
                        &value,
                        &Value::string(key.clone()),
                    )?;
                } else {
                    // `Perform ? CreateDataProperty(val, P, newElement)` — no
                    // OrThrow: a rejected definition (a non-configurable
                    // existing property) is silently ignored.
                    let rejected = interp
                        .get_own_property(module, &value, &PropertyKey::from_str(key.as_str()))?
                        .is_some_and(|descriptor| !descriptor.configurable());
                    if !rejected {
                        let _ = interp.create_data_property(
                            module,
                            &value,
                            &PropertyKey::from_str(key.as_str()),
                            new_element,
                        )?;
                    }
                }
            }
        }
        value
    } else {
        value
    };
    // json-parse-with-source: the reviver's third argument carries the
    // primitive's original source text (containers get an empty context).
    let context = js_runtime::object::ObjectData::new_handle();
    context.borrow_mut().proto = interp.object_prototype();
    // The source is reported ONLY while the parsed value is still in place:
    // a reviver that overwrites `this[key]` (Set) replaces the property's
    // value, and the replacement carries no source (node: forward-modified
    // properties see `context.source === undefined`). Value equality against
    // a re-parse of the source text decides this without threading parsed
    // Values (which the GC cannot track) through the source tree.
    let source_still_valid = node
        .source
        .as_ref()
        .and_then(|source| parse_json_intrinsic(source, None, None).ok())
        .is_some_and(|parsed| crate::interp::same_value_runtime(&parsed, &value));
    if let Some(source) = node.source.as_ref().filter(|_| source_still_valid) {
        context.borrow_mut().insert_string_property(
            "source".into(),
            PropertyDescriptor::Data {
                value: Value::string(source.clone()),
                attr: Attribute::writable(),
            },
        );
    }
    interp.call_value(
        module,
        reviver.clone(),
        vec![Value::string(name), value, Value::object(context)],
        holder.clone(),
    )
}

/// Parse a JSON text into a [`Value`] using the engine's intrinsic JSON parser
/// (`%JSON.parse%` semantics, minus the realm-global lookup). Host module
/// loading calls this so a synthetic JSON Module Record's default export is
/// produced by the intrinsic, never by a runtime `JSON.parse(...)` property
/// access a dependency could have mutated (`ParseJSONModule`). `array_proto` /
/// `object_proto` link the result to the realm's own prototypes. Mirrors
/// `%JSON.parse%`: a trailing non-whitespace character is an error.
pub fn parse_json_intrinsic(
    source: &str,
    array_proto: Option<Value>,
    object_proto: Option<Value>,
) -> Result<Value, String> {
    let mut parser = JsonParser {
        chars: source.chars().collect(),
        pos: 0,
        array_proto,
        object_proto,
    };
    parser.skip_ws();
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos < parser.chars.len() {
        return Err("trailing content".into());
    }
    Ok(value)
}

pub struct JsonParser {
    chars: Vec<char>,
    pos: usize,
    /// `%ArrayPrototype%` linked onto parsed arrays.
    array_proto: Option<Value>,
    /// `%ObjectPrototype%` linked onto parsed objects.
    object_proto: Option<Value>,
}

/// A node of the json-parse-with-source parallel tree: the parsed value's
/// original source text (primitives only) plus named children.
pub struct JsonSourceNode {
    source: Option<String>,
    children: Vec<(String, std::rc::Rc<JsonSourceNode>)>,
}

/// Parse `source` into `(value, source_node)` — the value tree is built by
/// the ordinary parser; the source tree records each primitive's literal
/// text and each container's named children, in document order, so a
/// reviver's `context` argument can expose `source`.
pub fn parse_json_with_source_tree(
    source: &str,
    array_proto: Option<Value>,
    object_proto: Option<Value>,
) -> Result<(Value, std::rc::Rc<JsonSourceNode>), String> {
    let mut parser = JsonParser {
        chars: source.chars().collect(),
        pos: 0,
        array_proto,
        object_proto,
    };
    let node = parser.parse_source_node()?;
    parser.skip_ws();
    if parser.pos != parser.chars.len() {
        return Err("unexpected trailing characters".into());
    }
    // The value tree must come from the ordinary parser over the SAME text;
    // rebuild by running parse_json_intrinsic (positions already validated).
    let value = parse_json_intrinsic(
        source,
        parser.array_proto.clone(),
        parser.object_proto.clone(),
    )?;
    Ok((value, node))
}

impl JsonParser {
    fn parse_source_node(&mut self) -> Result<std::rc::Rc<JsonSourceNode>, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => {
                self.bump();
                let mut children = Vec::new();
                self.skip_ws();
                if self.peek() == Some('}') {
                    self.bump();
                    return Ok(std::rc::Rc::new(JsonSourceNode {
                        source: None,
                        children,
                    }));
                }
                loop {
                    self.skip_ws();
                    let name = self.parse_string()?;
                    self.skip_ws();
                    if self.bump() != Some(':') {
                        return Err("expected ':'".into());
                    }
                    let child = self.parse_source_node()?;
                    children.push((name, child));
                    self.skip_ws();
                    match self.bump() {
                        Some(',') => continue,
                        Some('}') => break,
                        _ => return Err("expected ',' or '}'".into()),
                    }
                }
                Ok(std::rc::Rc::new(JsonSourceNode {
                    source: None,
                    children,
                }))
            }
            Some('[') => {
                self.bump();
                let mut children = Vec::new();
                self.skip_ws();
                if self.peek() == Some(']') {
                    self.bump();
                    return Ok(std::rc::Rc::new(JsonSourceNode {
                        source: None,
                        children,
                    }));
                }
                let mut index = 0usize;
                loop {
                    let child = self.parse_source_node()?;
                    children.push((index.to_string(), child));
                    index += 1;
                    self.skip_ws();
                    match self.bump() {
                        Some(',') => continue,
                        Some(']') => break,
                        _ => return Err("expected ',' or ']'".into()),
                    }
                }
                Ok(std::rc::Rc::new(JsonSourceNode {
                    source: None,
                    children,
                }))
            }
            Some('"') => {
                let start = self.pos;
                let value = self.parse_string()?;
                let _ = value;
                Ok(std::rc::Rc::new(JsonSourceNode {
                    source: Some(self.chars[start..self.pos].iter().collect()),
                    children: Vec::new(),
                }))
            }
            Some('t') => self.source_lit("true"),
            Some('f') => self.source_lit("false"),
            Some('n') => self.source_lit("null"),
            Some(c) if c == '-' || c.is_ascii_digit() => {
                let start = self.pos;
                let value = self.parse_number()?;
                let _ = value;
                Ok(std::rc::Rc::new(JsonSourceNode {
                    source: Some(self.chars[start..self.pos].iter().collect()),
                    children: Vec::new(),
                }))
            }
            _ => Err("unexpected token".into()),
        }
    }

    fn source_lit(&mut self, lit: &str) -> Result<std::rc::Rc<JsonSourceNode>, String> {
        let start = self.pos;
        let value = self.parse_lit(lit, Value::undefined())?;
        let _ = value;
        Ok(std::rc::Rc::new(JsonSourceNode {
            source: Some(self.chars[start..self.pos].iter().collect()),
            children: Vec::new(),
        }))
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }
    fn skip_ws(&mut self) {
        while matches!(
            self.peek(),
            Some(' ') | Some('\t') | Some('\n') | Some('\r')
        ) {
            self.pos += 1;
        }
    }
    fn parse_value(&mut self) -> Result<Value, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('"') => self.parse_string().map(Value::string),
            Some('t') => self.parse_lit("true", Value::boolean(true)),
            Some('f') => self.parse_lit("false", Value::boolean(false)),
            Some('n') => self.parse_lit("null", Value::null()),
            Some(c) if c == '-' || c.is_ascii_digit() => self.parse_number(),
            _ => Err("unexpected token".into()),
        }
    }
    fn parse_lit(&mut self, lit: &str, val: Value) -> Result<Value, String> {
        for lc in lit.chars() {
            if self.bump() != Some(lc) {
                return Err(format!("expected {}", lit));
            }
        }
        Ok(val)
    }
    fn parse_number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.bump();
        }
        if self.peek() == Some('.') {
            self.bump();
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.bump();
            }
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<f64>()
            .map(|n| {
                // -0 must survive (SameValue-observable); the Integer tag
                // cannot encode its sign.
                if n == 0.0 {
                    Value::number(n)
                } else if n.fract() == 0.0 && n.is_finite() && n.abs() < i32::MAX as f64 {
                    Value::integer(n as i32)
                } else {
                    Value::number(n)
                }
            })
            .map_err(|_| "invalid number".into())
    }
    fn parse_string(&mut self) -> Result<String, String> {
        self.bump(); // opening quote
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err("unterminated string".into()),
                Some('"') => break,
                Some('\\') => match self.bump() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\u{0008}'),
                    Some('f') => out.push('\u{000C}'),
                    Some('u') => {
                        let mut code = 0u32;
                        for _ in 0..4 {
                            let c = self.bump().ok_or("bad unicode escape")?;
                            code = code * 16 + c.to_digit(16).ok_or("bad hex")?;
                        }
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    _ => return Err("bad escape".into()),
                },
                // ECMA-404 JSONString: a raw code unit below 0x20 must be
                // escaped; a literal control character is a syntax error.
                Some(c) if (c as u32) < 0x20 => {
                    return Err("unescaped control character in string".into())
                }
                Some(c) => out.push(c),
            }
        }
        Ok(out)
    }
    fn parse_array(&mut self) -> Result<Value, String> {
        self.bump(); // [
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(make_array(items, self.array_proto.clone()));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.bump() {
                Some(',') => {
                    self.skip_ws();
                }
                Some(']') => break,
                _ => return Err("expected , or ]".into()),
            }
        }
        Ok(make_array(items, self.array_proto.clone()))
    }
    fn parse_object(&mut self) -> Result<Value, String> {
        self.bump(); // {
        self.skip_ws();
        let handle = js_runtime::object::ObjectData::new_handle();
        handle.borrow_mut().proto = self.object_proto.clone();
        let obj = Value::object(handle);
        if self.peek() == Some('}') {
            self.bump();
            return Ok(obj);
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump() != Some(':') {
                return Err("expected :".into());
            }
            let val = self.parse_value()?;
            crate::interp::set_property(&obj, &Value::string(key), val);
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some('}') => break,
                _ => return Err("expected , or }".into()),
            }
        }
        Ok(obj)
    }
}

// ---- Number prototype + statics ----
