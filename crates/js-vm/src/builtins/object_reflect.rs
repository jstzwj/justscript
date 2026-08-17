//! Object 静态/原型、PropertyDescriptor 机制、Reflect（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// `Object.fromEntries(iterable)` (§20.1.2.4): build an ordinary object from
/// `[key, value]` pairs.
pub fn object_from_entries(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let source = args
        .first()
        .cloned()
        .unwrap_or_else(Value::undefined);
    let iterator = crate::interp::iterator_record_value(get_sync_iterator(
        interp, module, source,
    )?);
    let object = js_runtime::object::ObjectData::new_handle();
    if let Some(proto) = interp.object_prototype() {
        object.borrow_mut().proto = Some(proto);
    }
    let result = Value::object(object);
    loop {
        let entry_value = match interp.iterator_step(module, &iterator) {
            Ok(Some(step)) => match interp.iterator_value(module, &step) {
                Ok(value) => value,
                Err(error) => {
                    interp.iterator_close_on_abrupt(module, &iterator);
                    return Err(error);
                }
            },
            Ok(None) => break,
            Err(error) => {
                interp.iterator_close_on_abrupt(module, &iterator);
                return Err(error);
            }
        };
        // §20.4.1.9 step 5.c: an entry that is not an Object is a TypeError
        // (NOT ToObject — a primitive string must not be indexed), and the
        // iterator is closed first (IfAbruptCloseIterator).
        if !entry_value.is_object() {
            interp.iterator_close_on_abrupt(module, &iterator);
            return Err(InterpError::Throw(type_error_value(
                "Object.fromEntries entry must be an object",
            )));
        }
        let entry = entry_value;
        let define = (|| -> Result<(), InterpError> {
            let key =
                interp.get_property_value(module, &entry, &Value::string("0"), &entry)?;
            let value =
                interp.get_property_value(module, &entry, &Value::string("1"), &entry)?;
            let key = interp.to_property_key_value(module, key)?;
            let key = match key.data() {
                ValueData::String(s) => PropertyKey::String(s.to_string()),
                ValueData::Symbol(s) => PropertyKey::Symbol(s.clone()),
                // ToPropertyKey 的 Integer 直通形态(键来自 entry[0]):
                // 属性键的最终形态是十进制字符串。
                ValueData::Integer(i) => PropertyKey::String(i.to_string()),
                _ => unreachable!("ToPropertyKey produced a non-key"),
            };
            interp.create_data_property(module, &result, &key, value)
        })();
        if let Err(error) = define {
            interp.iterator_close_on_abrupt(module, &iterator);
            return Err(error);
        }
    }
    Ok(NativeResult::Value(result))
}

pub fn object_to_string_tag_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<String, InterpError> {
    // ECMA-262 §20.1.3.6 steps 1-2: undefined and null return their names
    // directly (ToObject would throw, and there is nothing to walk for
    // @@toStringTag — even `%ObjectPrototype%` has no such own tag).
    if this.is_undefined() {
        return Ok("Undefined".to_string());
    }
    if this.is_null() {
        return Ok("Null".to_string());
    }
    // Step 3-14 compute the builtin tag from INTERNAL SLOTS ONLY — never from
    // the VM's `class` name. A `class` carries virtual tags that are not slots
    // (Math, JSON, Map/Set, the iterators, Promise, the Temporal types, ...);
    // those classify via the observable `@@toStringTag` Get below, exactly like
    // user objects, so nulling or deleting their tag must fall back to
    // "Object". Only genuine spec internal slots (or their faithful engine
    // equivalents) map to a builtin tag:
    //   - Array exotic objects   -> "Array"     (IsArray unwraps proxies)
    //   - Callable objects       -> "Function"  (IsCallable unwraps proxies)
    //   - Arguments exotic       -> "Arguments" ([[ParameterMap]])
    //   - Error instances        -> their error class ([[ErrorData]])
    //   - primitive wrappers     -> "Number"/"String"/"Boolean"
    //                             ([[NumberData]]/[[StringData]]/[[BooleanData]])
    //   - Date                   -> "Date"      ([[DateValue]])
    //   - RegExp                 -> "RegExp"    ([[RegExpMatcher]] etc.)
    //   - everything else        -> "Object"
    // IsArray / IsCallable recurse through Proxy exotic objects to their
    // [[ProxyTarget]], but a Proxy has NO other internal slots (§10.5.1), so a
    // non-array/non-callable proxy reports "Object" no matter what its target
    // carries — matching node: `new Proxy(new Error(), {})` is "[object Object]".
    let builtin_tag = if interp.is_array_value(this)? {
        "Array".to_string()
    } else if interp.is_callable_value(this)? {
        "Function".to_string()
    } else {
        // A primitive receiver has no internal slots of its own; box it to the
        // family wrapper so the [[XxxData]] slot is readable. (Number/String/
        // Boolean wrappers carry the slot; Symbol/BigInt do not — their tag is
        // a data property observed through the Get below.)
        let object = match this.data() {
            ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(..) => {
                this.clone()
            }
            _ => match interp.to_object(this) {
                Ok(wrapper) => wrapper,
                Err(_) => return Ok("Object".to_string()),
            },
        };
        let Some(data) = crate::interp::obj_as_object(&object).map(|o| o.borrow()) else {
            return Ok("Object".to_string());
        };
        // Primitive wrappers: the boxed [[XxxData]] slot, not the class.
        if let Some(slot) = &data.primitive_slot() {
            match slot.brand {
                js_runtime::object::PrimitiveBrand::Number => "Number".to_string(),
                js_runtime::object::PrimitiveBrand::String => "String".to_string(),
                js_runtime::object::PrimitiveBrand::Boolean => "Boolean".to_string(),
                // Symbol / BigInt wrappers have NO internal slot (§6.1.6.x):
                // their tags are data properties on %SymbolPrototype% /
                // %BigIntPrototype%, observed through the Get below. If a user
                // nulls/deletes them, the builtin tag is "Object".
                js_runtime::object::PrimitiveBrand::Symbol
                | js_runtime::object::PrimitiveBrand::BigInt => "Object".to_string(),
            }
        } else if data.arguments().is_some() {
            "Arguments".to_string()
        } else if data.class.ends_with("Error") {
            // §20.1.3.6 step 8: `if O has an [[ErrorData]] internal slot, set
            // builtinTag to "Error"`. EVERY Error subtype (TypeError, RangeError,
            // AggregateError, ...) shares the [[ErrorData]] slot, so they all
            // classify as "Error" — NOT as their specific class name (matching
            // V8: `toString.call(new TypeError())` is "[object Error]").
            // `error_ctor` tags the instance class as the specific subtype
            // ("TypeError", "RangeError", ...) which all carry the [[ErrorData]]
            // slot; the builtin tag is "Error" regardless of the subtype.
            "Error".to_string()
        } else if data.date_value().is_some() {
            "Date".to_string()
        } else if data.regexp().is_some() {
            "RegExp".to_string()
        } else {
            "Object".to_string()
        }
    };
    // Step 15-17: an observable Get of @@toStringTag wins, and is evaluated on
    // EVERY receiver — including primitives, which box to their wrapper and
    // walk the CURRENT realm's family prototype (so a user write to
    // `Number.prototype[Symbol.toStringTag]` changes `toString.call(0)`). A
    // generator function's %GeneratorFunctionPrototype% carries
    // @@toStringTag = "GeneratorFunction", so `toString.call(function*(){})`
    // is "[object GeneratorFunction]" even though IsCallable is true. On a
    // Proxy the Get goes through the get trap / forwards to the target's
    // chain. Only if the tag is not a String is the builtin tag used.
    let tag = interp.get_property_value(
        module,
        this,
        &Value::symbol(js_runtime::value::JsSymbol::to_string_tag()),
        this,
    )?;
    if let ValueData::String(s) = tag.data() {
        Ok(s.as_str().to_string())
    } else {
        Ok(builtin_tag)
    }
}

#[derive(Clone, Copy)]
pub enum OwnKeyKind {
    Strings,
    Symbols,
    All,
}

pub fn descriptor_value(descriptor: PropertyDescriptor) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    let value = Value::object(object);
    match descriptor {
        PropertyDescriptor::Data { value: data, attr } => {
            crate::interp::set_property(&value, &Value::string("value"), data);
            crate::interp::set_property(
                &value,
                &Value::string("writable"),
                Value::boolean(attr.writable),
            );
            crate::interp::set_property(
                &value,
                &Value::string("enumerable"),
                Value::boolean(attr.enumerable),
            );
            crate::interp::set_property(
                &value,
                &Value::string("configurable"),
                Value::boolean(attr.configurable),
            );
        }
        PropertyDescriptor::Accessor { get, set, attr } => {
            crate::interp::set_property(
                &value,
                &Value::string("get"),
                get.unwrap_or_else(Value::undefined),
            );
            crate::interp::set_property(
                &value,
                &Value::string("set"),
                set.unwrap_or_else(Value::undefined),
            );
            crate::interp::set_property(
                &value,
                &Value::string("enumerable"),
                Value::boolean(attr.enumerable),
            );
            crate::interp::set_property(
                &value,
                &Value::string("configurable"),
                Value::boolean(attr.configurable),
            );
        }
    }
    value
}

pub fn object_prototype_query(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    enumerable: bool,
) -> Result<NativeResult, InterpError> {
    // §20.1.3.2 / §20.1.3.4: ToPropertyKey runs BEFORE ToObject(this), so a
    // throwing key conversion is observable even for a nullish receiver.
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let key = interp.to_property_key_value(module, key)?;
    let object = interp.to_object(this)?;
    let property_key = match key.data() {
        ValueData::Symbol(symbol) => PropertyKey::Symbol(symbol.clone()),
        _ => PropertyKey::String(crate::interp::prop_name(&key)),
    };
    let descriptor = interp.get_own_property(module, &object, &property_key)?;
    let result = if enumerable {
        descriptor.is_some_and(|descriptor| match descriptor {
            PropertyDescriptor::Data { attr, .. } | PropertyDescriptor::Accessor { attr, .. } => {
                attr.enumerable
            }
        })
    } else {
        descriptor.is_some()
    };
    Ok(NativeResult::Value(Value::boolean(result)))
}

pub fn object_has_own(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: Value,
    key: Value,
) -> Result<NativeResult, InterpError> {
    // Object.hasOwn performs ToObject before ToPropertyKey. Besides matching
    // the specified abrupt-completion order, this keeps a key conversion from
    // running when O is null or undefined.
    let object = interp.to_object(&object)?;
    let key = interp.to_property_key_value(module, key)?;
    let property_key = match key.data() {
        ValueData::Symbol(symbol) => PropertyKey::Symbol(symbol.clone()),
        _ => PropertyKey::String(crate::interp::prop_name(&key)),
    };
    let descriptor = interp.get_own_property(module, &object, &property_key)?;
    Ok(NativeResult::Value(Value::boolean(descriptor.is_some())))
}

pub fn object_proto_is_prototype_of(
    interp: &mut Interpreter,
    this: &Value,
    value: Option<&Value>,
) -> Result<bool, InterpError> {
    // ES2022+ order: a non-Object argument returns false BEFORE the
    // ToObject(this) coercion (so `isPrototypeOf.call(null, undefined)` is
    // false, not a TypeError).
    let Some(mut current) = value.and_then(crate::interp::obj_as_object).cloned() else {
        return Ok(false);
    };
    let receiver = interp.to_object(this)?;
    let prototype = crate::interp::obj_as_object(&receiver)
        .expect("ToObject must return an object")
        .clone();
    let mut seen = HashSet::new();
    loop {
        let Some(parent) = current
            .borrow()
            .proto
            .as_ref()
            .and_then(crate::interp::obj_as_object)
            .cloned()
        else {
            return Ok(false);
        };
        if Gc::ptr_eq(&parent, &prototype) {
            return Ok(true);
        }
        let address = parent.addr();
        if !seen.insert(address) {
            return Ok(false);
        }
        current = parent;
    }
}

/// Annex B (B.2.2.1/2) `Object.prototype.__lookupGetter__/__lookupSetter__`:
/// ToObject(this), ToPropertyKey(P), then walk the prototype chain via the
/// observable `[[GetOwnProperty]]` / `[[GetPrototypeOf]]` internal methods
/// (so Proxy traps fire); an accessor descriptor yields its get/set half and
/// any data descriptor yields `undefined`.
pub fn object_lookup_accessor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    getter: bool,
) -> Result<Value, InterpError> {
    let object = interp.to_object(this)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let key_value = interp.to_property_key_value(module, key)?;
    let key = match key_value.data() {
        ValueData::Symbol(symbol) => PropertyKey::Symbol(symbol.clone()),
        _ => PropertyKey::String(crate::interp::prop_name(&key_value)),
    };
    let mut current = object;
    loop {
        if let Some(descriptor) = interp.get_own_property(module, &current, &key)? {
            return Ok(match descriptor {
                PropertyDescriptor::Accessor { get, set, .. } => {
                    if getter {
                        get.unwrap_or_else(Value::undefined)
                    } else {
                        set.unwrap_or_else(Value::undefined)
                    }
                }
                PropertyDescriptor::Data { .. } => Value::undefined(),
            });
        }
        current = interp.get_prototype_of_value(module, &current)?;
        if !current.is_object() {
            return Ok(Value::undefined());
        }
    }
}

/// Annex B (B.2.2.3/4) `Object.prototype.__defineGetter__/__defineSetter__`:
/// IsCallable(getter/setter) first (a TypeError before any key coercion),
/// then ToObject(this), ToPropertyKey(P), and DefinePropertyOrThrow of an
/// accessor descriptor { [[Get]]/[[Set]]: fn, [[Enumerable]]: true,
/// [[Configurable]]: true }.
pub fn object_define_accessor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    accessor: Value,
    getter: bool,
) -> Result<(), InterpError> {
    if !interp.is_callable_value(&accessor)? {
        return Err(InterpError::Throw(type_error_value(if getter {
            "Getter must be callable"
        } else {
            "Setter must be callable"
        })));
    }
    let object = interp.to_object(this)?;
    let key = args.first().cloned().unwrap_or_else(Value::undefined);
    let key_value = interp.to_property_key_value(module, key)?;
    let descriptor = if getter {
        PropertyDescriptor::Accessor {
            get: Some(accessor),
            set: None,
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: true,
            },
        }
    } else {
        PropertyDescriptor::Accessor {
            get: None,
            set: Some(accessor),
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: true,
            },
        }
    };
    let record = DescriptorRecord {
        descriptor,
        presence: Presence {
            value: false,
            writable: false,
            get: getter,
            set: !getter,
            enumerable: true,
            configurable: true,
        },
    };
    interp.ensure_deferred_namespace_for_key(module, &object, &key_value)?;
    object_define_property_record(interp, module, object, key_value, record, false)?;
    Ok(())
}

pub fn object_get_prototype(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let argument = args.first().cloned().unwrap_or_else(Value::undefined);
    let target = if reflect {
        reflect_require_object(&argument)?;
        argument
    } else {
        interp.to_object(&argument)?
    };
    interp
        .get_prototype_of_value(module, &target)
        .map(NativeResult::Value)
}

pub fn object_create(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let prototype = args.first().cloned().unwrap_or_else(Value::undefined);
    if !matches!(prototype.data(), ValueData::Null) && !prototype.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Object prototype may only be an object or null",
        )));
    }
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        if matches!(prototype.data(), ValueData::Null) {
            data.set_explicit_null_prototype(true);
        } else {
            data.proto = Some(prototype);
        }
    }
    let result = Value::object(object);
    if let Some(properties) = args.get(1).filter(|value| !value.is_undefined()) {
        object_define_properties(interp, module, &[result.clone(), properties.clone()])?;
    }
    Ok(NativeResult::Value(result))
}

pub fn object_set_prototype(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let prototype = args.get(1).cloned().unwrap_or_else(Value::undefined);
    if target.is_nullish() || (reflect && crate::interp::obj_as_object(&target).is_none()) {
        return Err(InterpError::Throw(type_error_value(
            "target is not an object",
        )));
    }
    if !prototype.is_null() && crate::interp::obj_as_object(&prototype).is_none() {
        return Err(InterpError::Throw(type_error_value(
            "prototype must be an object or null",
        )));
    }
    if crate::interp::obj_as_object(&target).is_none() {
        return Ok(NativeResult::Value(target));
    }
    let changed = interp.set_prototype_of_value(module, &target, prototype)?;
    if reflect {
        Ok(NativeResult::Value(Value::boolean(changed)))
    } else if changed {
        Ok(NativeResult::Value(target))
    } else {
        Err(InterpError::Throw(type_error_value(
            "object prototype cannot be changed",
        )))
    }
}

pub fn object_is_extensible(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if crate::interp::obj_as_object(&target).is_none() {
        if reflect {
            return Err(InterpError::Throw(type_error_value(
                "Reflect.isExtensible target is not an object",
            )));
        }
        return Ok(NativeResult::Value(Value::boolean(false)));
    }
    interp
        .is_extensible_value(module, &target)
        .map(|value| NativeResult::Value(Value::boolean(value)))
}

pub fn object_prevent_extensions(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if crate::interp::obj_as_object(&target).is_none() {
        return if reflect {
            Err(InterpError::Throw(type_error_value(
                "Reflect.preventExtensions target is not an object",
            )))
        } else {
            Ok(NativeResult::Value(target))
        };
    }
    let prevented = interp.prevent_extensions_value(module, &target)?;
    if reflect {
        Ok(NativeResult::Value(Value::boolean(prevented)))
    } else if prevented {
        Ok(NativeResult::Value(target))
    } else {
        Err(InterpError::Throw(type_error_value(
            "Object.preventExtensions could not prevent extensions",
        )))
    }
}

pub fn object_get_own_descriptor(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let property_key = match key.data() {
        ValueData::Symbol(symbol) => PropertyKey::Symbol(symbol.clone()),
        _ => PropertyKey::String(crate::interp::prop_name(&key)),
    };
    let value = match interp.get_own_property(module, &target, &property_key)? {
        Some(descriptor) => {
            let value = descriptor_value(descriptor);
            if let Some(object) = crate::interp::obj_as_object(&value) {
                object.borrow_mut().proto = interp.object_prototype();
            }
            value
        }
        None => Value::undefined(),
    };
    Ok(NativeResult::Value(value))
}

pub fn object_get_own_descriptors(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let target = interp.to_object(args.first().unwrap_or(&Value::undefined()))?;
    let keys = interp.own_property_keys(module, &target)?;

    let result = js_runtime::object::ObjectData::new_handle();
    result.borrow_mut().proto = interp.object_prototype();
    let result = Value::object(result);
    for key in keys {
        let key_value = match &key {
            PropertyKey::String(name) => Value::string(name.clone()),
            PropertyKey::Symbol(symbol) => Value::symbol(symbol.clone()),
        };
        if let Some(descriptor) = interp.get_own_property(module, &target, &key)? {
            let descriptor = descriptor_value(descriptor);
            if let Some(object) = crate::interp::obj_as_object(&descriptor) {
                object.borrow_mut().proto = interp.object_prototype();
            }
            crate::interp::set_property(&result, &key_value, descriptor);
        }
    }
    Ok(NativeResult::Value(result))
}

/// Which fields a property-descriptor object actually carries. ECMA-262
/// ValidateAndApplyPropertyDescriptor treats an absent field as "inherit from
/// the current property" (step 9-12), which requires knowing presence — the
/// materialized `PropertyDescriptor` alone cannot distinguish
/// `defineProperty(o, "x", {configurable:false})` (inherit value/writable)
/// from `defineProperty(o, "x", {writable:false, configurable:false})`.
#[derive(Default, Clone, Copy, Debug)]
pub struct Presence {
    pub value: bool,
    pub writable: bool,
    pub get: bool,
    pub set: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

/// The engine representation of a specification Property Descriptor record.
/// `PropertyDescriptor` carries materialized values while `presence` preserves
/// which optional fields actually existed on the source object.
#[derive(Clone, Debug)]
pub struct DescriptorRecord {
    pub(crate) descriptor: PropertyDescriptor,
    pub(crate) presence: Presence,
}

pub fn descriptor_field(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    desc: &Value,
    name: &str,
) -> Result<Option<Value>, InterpError> {
    let key = Value::string(name);
    if !interp.has_property_observable(module, desc, &key)? {
        return Ok(None);
    }
    interp
        .get_property_value(module, desc, &key, desc)
        .map(Some)
}

pub fn object_define_property_record(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: Value,
    key_value: Value,
    record: DescriptorRecord,
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let Some(obj) = crate::interp::obj_as_object(&target) else {
        return Err(InterpError::Throw(type_error_value(
            "Object.defineProperty called on non-object",
        )));
    };
    let obj = obj.clone();
    let key = match key_value.data() {
        ValueData::Symbol(symbol) => PropertyKey::Symbol(symbol.clone()),
        _ => PropertyKey::String(crate::interp::prop_name(&key_value)),
    };

    if let Some(proxy) = interp.active_proxy(&target)? {
        let trap = interp.get_property_value(
            module,
            &proxy.handler,
            &Value::string("defineProperty"),
            &proxy.handler,
        )?;
        if trap.is_nullish() {
            return object_define_property_record(
                interp,
                module,
                proxy.target,
                key.to_value(),
                record,
                reflect,
            );
        }
        if !interp.is_callable_value(&trap)? {
            return Err(InterpError::Throw(type_error_value(
                "Proxy defineProperty trap is not callable",
            )));
        }
        let descriptor_object = descriptor_record_value(&record);
        let accepted = interp
            .call_value(
                module,
                trap,
                vec![proxy.target.clone(), key.to_value(), descriptor_object],
                proxy.handler,
            )?
            .to_boolean();
        if accepted {
            let target_descriptor = interp.get_own_property(module, &proxy.target, &key)?;
            let extensible = interp.is_extensible_value(module, &proxy.target)?;
            if !proxy_define_property_is_valid(extensible, &record, target_descriptor) {
                return Err(InterpError::Throw(type_error_value(
                    "Proxy defineProperty trap violated the target invariant",
                )));
            }
            return Ok(NativeResult::Value(if reflect {
                Value::boolean(true)
            } else {
                target
            }));
        }
        if reflect {
            return Ok(NativeResult::Value(Value::boolean(false)));
        }
        return Err(InterpError::Throw(type_error_value(
            "Proxy defineProperty trap returned false",
        )));
    }

    if obj.borrow().module_namespace_slot().is_some() {
        return define_property_namespace(&obj, target, &key, &record, reflect);
    }

    if let (Some(view), PropertyKey::String(name)) = (obj.borrow().typed_array().cloned(), &key) {
        let index = crate::interp::typed_array_index(&view, name);
        if !matches!(index, crate::interp::TypedArrayIndex::Ordinary) {
            return define_typed_array_property(
                interp, module, target, view, name, index, record, reflect,
            );
        }
    }

    let accepted = if obj.borrow().is_exotic_array() {
        array_define_own_property(interp, module, &obj, key, record)?
    } else {
        ordinary_define_own_property(&obj, key, record)?
    };
    if accepted {
        Ok(NativeResult::Value(if reflect {
            Value::boolean(true)
        } else {
            target
        }))
    } else if reflect {
        Ok(NativeResult::Value(Value::boolean(false)))
    } else {
        Err(InterpError::Throw(type_error_value(
            "Cannot define property",
        )))
    }
}

pub fn ordinary_define_own_property(
    object: &JsObject,
    key: PropertyKey,
    record: DescriptorRecord,
) -> Result<bool, InterpError> {
    let extensible = !object.borrow().non_extensible();
    match validate_and_apply_property_descriptor(
        object,
        key,
        record.descriptor,
        record.presence,
        extensible,
    ) {
        Ok(()) => Ok(true),
        Err(InterpError::Throw(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn array_length_descriptor(object: &JsObject) -> Result<(u32, Attribute), InterpError> {
    let borrowed = object.borrow();
    let Some(PropertyDescriptor::Data { value, attr }) = borrowed.properties.get("length") else {
        return Err(InterpError::Internal(
            "Array exotic object lost its length data property".into(),
        ));
    };
    let length = match value.data() {
        ValueData::Integer(value) if *value >= 0 => *value as u32,
        ValueData::Number(value)
            if value.is_finite()
                && *value >= 0.0
                && value.fract() == 0.0
                && *value <= u32::MAX as f64 =>
        {
            *value as u32
        }
        _ => {
            return Err(InterpError::Internal(
                "Array exotic length is not a uint32".into(),
            ));
        }
    };
    Ok((length, *attr))
}

pub fn array_length_number(value: &Value) -> Result<f64, InterpError> {
    match value.data() {
        ValueData::Integer(value) => Ok(f64::from(*value)),
        ValueData::Number(value) => Ok(*value),
        _ => Err(InterpError::Internal(
            "ToNumber returned a non-number for array length".into(),
        )),
    }
}

pub fn array_define_own_property(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    object: &JsObject,
    key: PropertyKey,
    mut record: DescriptorRecord,
) -> Result<bool, InterpError> {
    let PropertyKey::String(name) = &key else {
        return ordinary_define_own_property(object, key, record);
    };

    if name == "length" {
        if !record.presence.value {
            return ordinary_define_own_property(object, key, record);
        }

        let raw_value = match &record.descriptor {
            PropertyDescriptor::Data { value, .. } => value.clone(),
            PropertyDescriptor::Accessor { .. } => {
                return ordinary_define_own_property(object, key, record);
            }
        };
        let primitive =
            interp.to_primitive(module, raw_value, crate::interp::ToPrimitiveHint::Number)?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = array_length_number(&number)?;
        if !number.is_finite() || number < 0.0 || number.fract() != 0.0 || number > u32::MAX as f64
        {
            return Err(InterpError::Throw(range_error_value(
                "invalid array length",
            )));
        }
        let new_length = number as u32;
        if let PropertyDescriptor::Data { value, .. } = &mut record.descriptor {
            *value = Value::number(f64::from(new_length));
        }

        let (old_length, old_attr) = array_length_descriptor(object)?;
        if new_length >= old_length {
            // Growing the logical length never materializes elements
            // (`Object.defineProperty(a, "length", {value: 1e9})` must stay
            // lazy); only the `length` property value changes.
            return ordinary_define_own_property(object, key, record);
        }
        if !old_attr.writable {
            return Ok(false);
        }

        let new_writable = !record.presence.writable || record.descriptor.writable();
        if !new_writable {
            if let PropertyDescriptor::Data { attr, .. } = &mut record.descriptor {
                attr.writable = true;
            }
        }
        if !ordinary_define_own_property(object, key.clone(), record.clone())? {
            return Ok(false);
        }
        // Shrinking syncs the dense vector first: every dense slot is a
        // configurable default data property, so truncation matches the
        // per-index delete loop below (which only sees dictionary keys).
        if let Some(elements) = &mut object.borrow_mut().elements {
            elements.truncate(new_length as usize);
        }

        let mut index = old_length;
        while index > new_length {
            index -= 1;
            let property = index.to_string();
            let configurable = object
                .borrow()
                .properties
                .get(&property)
                .is_none_or(PropertyDescriptor::configurable);
            if !configurable {
                let restore = DescriptorRecord {
                    descriptor: PropertyDescriptor::Data {
                        value: Value::number(f64::from(index + 1)),
                        attr: Attribute {
                            writable: new_writable,
                            enumerable: false,
                            configurable: false,
                        },
                    },
                    presence: Presence {
                        value: true,
                        writable: true,
                        ..Presence::default()
                    },
                };
                let _ = ordinary_define_own_property(object, key, restore)?;
                return Ok(false);
            }
            object.borrow_mut().remove_string_property(&property);
        }

        if !new_writable {
            let freeze = DescriptorRecord {
                descriptor: PropertyDescriptor::Data {
                    value: Value::number(f64::from(new_length)),
                    attr: Attribute::read_only(),
                },
                presence: Presence {
                    writable: true,
                    ..Presence::default()
                },
            };
            let _ = ordinary_define_own_property(object, key, freeze)?;
        }
        return Ok(true);
    }

    let Some(index) = crate::interp::array_index(name) else {
        return ordinary_define_own_property(object, key, record);
    };
    let (old_length, old_attr) = array_length_descriptor(object)?;
    if index as u32 >= old_length && !old_attr.writable {
        return Ok(false);
    }
    if !ordinary_define_own_property(object, key, record)? {
        return Ok(false);
    }
    if index as u32 >= old_length {
        let mut borrowed = object.borrow_mut();
        let Some(PropertyDescriptor::Data { value, .. }) = borrowed.properties.get_mut("length")
        else {
            return Err(InterpError::Internal(
                "Array exotic object lost its length data property".into(),
            ));
        };
        *value = Value::number(index as f64 + 1.0);
    }
    Ok(true)
}

pub fn descriptor_record_value(record: &DescriptorRecord) -> Value {
    let object = Value::object(js_runtime::object::ObjectData::new_handle());
    let descriptor = &record.descriptor;
    if record.presence.value {
        let value = match descriptor {
            PropertyDescriptor::Data { value, .. } => value.clone(),
            PropertyDescriptor::Accessor { .. } => Value::undefined(),
        };
        crate::interp::set_property(&object, &Value::string("value"), value);
    }
    if record.presence.writable {
        crate::interp::set_property(
            &object,
            &Value::string("writable"),
            Value::boolean(descriptor.writable()),
        );
    }
    if record.presence.get {
        let get = match descriptor {
            PropertyDescriptor::Accessor { get, .. } => {
                get.clone().unwrap_or_else(Value::undefined)
            }
            PropertyDescriptor::Data { .. } => Value::undefined(),
        };
        crate::interp::set_property(&object, &Value::string("get"), get);
    }
    if record.presence.set {
        let set = match descriptor {
            PropertyDescriptor::Accessor { set, .. } => {
                set.clone().unwrap_or_else(Value::undefined)
            }
            PropertyDescriptor::Data { .. } => Value::undefined(),
        };
        crate::interp::set_property(&object, &Value::string("set"), set);
    }
    if record.presence.enumerable {
        crate::interp::set_property(
            &object,
            &Value::string("enumerable"),
            Value::boolean(descriptor.enumerable()),
        );
    }
    if record.presence.configurable {
        crate::interp::set_property(
            &object,
            &Value::string("configurable"),
            Value::boolean(descriptor.configurable()),
        );
    }
    object
}

pub fn object_define_property_value(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let key = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let requested = args.get(2).cloned().unwrap_or_else(Value::undefined);
    if !target.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Object.defineProperty called on non-object",
        )));
    }
    let key = interp.to_property_key_value(module, key)?;
    interp.ensure_deferred_namespace_for_key(module, &target, &key)?;
    let record = to_property_descriptor_record(interp, module, &requested)?;
    object_define_property_record(interp, module, target, key, record, reflect)
}

#[allow(clippy::too_many_arguments)]
pub fn define_typed_array_property(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: Value,
    view: TypedArrayData,
    name: &str,
    index: crate::interp::TypedArrayIndex,
    record: DescriptorRecord,
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let reject = |message: &str| {
        if reflect {
            Ok(NativeResult::Value(Value::boolean(false)))
        } else {
            Err(InterpError::Throw(type_error_value(message)))
        }
    };
    let crate::interp::TypedArrayIndex::Valid(index) = index else {
        return reject("Cannot define an invalid TypedArray index");
    };
    if view.storage.borrow().immutable {
        return reject("Cannot define an element on an immutable TypedArray");
    }
    if record.presence.get
        || record.presence.set
        || (record.presence.configurable && !record.descriptor.configurable())
        || (record.presence.enumerable && !record.descriptor.enumerable())
        || (record.presence.writable && !record.descriptor.writable())
    {
        return reject("Invalid TypedArray element descriptor");
    }
    if record.presence.value {
        let value = match record.descriptor {
            PropertyDescriptor::Data { value, .. } => value,
            PropertyDescriptor::Accessor { .. } => unreachable!("accessors rejected above"),
        };
        let numeric = coerce_typed_array_element(interp, module, view.kind, value)?;
        // Value conversion may resize or detach the buffer. IntegerIndexedElementSet
        // silently performs no store if the index is no longer valid.
        if matches!(
            crate::interp::typed_array_index(&view, name),
            crate::interp::TypedArrayIndex::Valid(current) if current == index
        ) {
            let _ = write_typed_array_element(&view, index, &numeric);
        }
    }
    Ok(NativeResult::Value(if reflect {
        Value::boolean(true)
    } else {
        target
    }))
}

pub fn object_define_properties(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if crate::interp::obj_as_object(&target).is_none() {
        return Err(InterpError::Throw(type_error_value(
            "Object.defineProperties called on non-object",
        )));
    }
    let descriptors = interp.to_object(args.get(1).unwrap_or(&Value::undefined()))?;
    let keys = interp.own_property_keys(module, &descriptors)?;
    // Collect and convert every enumerable descriptor before mutating the
    // target, as required by Object.defineProperties.
    let mut definitions = Vec::new();
    for key in keys {
        let Some(own) = interp.get_own_property(module, &descriptors, &key)? else {
            continue;
        };
        if !own.enumerable() {
            continue;
        }
        let key_value = key.to_value();
        let descriptor_obj =
            interp.get_property_value(module, &descriptors, &key_value, &descriptors)?;
        let record = to_property_descriptor_record(interp, module, &descriptor_obj)?;
        definitions.push((key_value, record));
    }
    for (key, record) in definitions {
        object_define_property_record(interp, module, target.clone(), key, record, false)?;
    }
    Ok(NativeResult::Value(target))
}

/// ECMA-262 Module Namespace Exotic `[[DefineOwnProperty]]`
/// (sec-module-namespace-exotic-objects-defineownproperty-p-desc). Namespace
/// exports and own symbols are non-configurable and immutable, so a define is
/// accepted only when it requests no incompatible change. Compatibility is
/// judged from the requested descriptor's *actual* fields (an absent field
/// imposes no constraint), not from a materialized descriptor — a materialized
/// descriptor turns absent fields into `false`, which would reject a no-change
/// `defineProperty(ns, 'exported', {})` against the export's
/// {writable:true, enumerable:true, configurable:false} descriptor.
pub fn define_property_namespace(
    obj: &JsObject,
    target: Value,
    key: &PropertyKey,
    record: &DescriptorRecord,
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let reject = |reflect: bool| -> Result<NativeResult, InterpError> {
        if reflect {
            Ok(NativeResult::Value(Value::boolean(false)))
        } else {
            Err(InterpError::Throw(type_error_value(
                "cannot define a new property on a module namespace exotic object",
            )))
        }
    };
    // A namespace is non-extensible: it admits no new own properties.
    let Some(current) = read_own_descriptor(obj, key) else {
        return reject(reflect);
    };
    let PropertyDescriptor::Data { value, attr } = &current else {
        // This engine never installs an accessor on a namespace; reject.
        return reject(reflect);
    };
    let compatible = !record.presence.get
        && !record.presence.set
        && (!record.presence.value
            || matches!(&record.descriptor, PropertyDescriptor::Data { value: new, .. } if same_value(new, value)))
        && (!record.presence.writable || record.descriptor.writable() == attr.writable)
        && (!record.presence.enumerable || record.descriptor.enumerable() == attr.enumerable)
        && (!record.presence.configurable || record.descriptor.configurable() == attr.configurable);
    if compatible {
        Ok(NativeResult::Value(if reflect {
            Value::boolean(true)
        } else {
            target
        }))
    } else {
        reject(reflect)
    }
}

pub fn object_own_keys(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    kind: OwnKeyKind,
    reflect: bool,
) -> Result<NativeResult, InterpError> {
    let argument = args.first().cloned().unwrap_or_else(Value::undefined);
    let target = if reflect {
        reflect_require_object(&argument)?;
        argument
    } else {
        interp.to_object(&argument)?
    };
    let keys = interp
        .own_property_keys(module, &target)?
        .into_iter()
        .filter(|key| {
            matches!(
                (kind, key),
                (OwnKeyKind::Strings, PropertyKey::String(_))
                    | (OwnKeyKind::Symbols, PropertyKey::Symbol(_))
                    | (OwnKeyKind::All, _)
            )
        })
        .map(|key| key.to_value())
        .collect();
    Ok(NativeResult::Value(crate::interp::make_array(
        keys,
        interp.array_prototype(),
    )))
}

/// §20.1.2.5 Object.freeze / §20.1.2.17 Object.seal — SetIntegrityLevel with
/// fully observable internal-method calls: [[PreventExtensions]] (trap),
/// [[OwnPropertyKeys]] (trap), [[GetOwnProperty]] + [[DefineOwnProperty]] per
/// key (traps). A `false` [[PreventExtensions]] surfaces as a TypeError.
pub fn object_freeze(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    freeze: bool,
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if !target.is_object() {
        // Freeze/seal return a non-Object argument unchanged.
        return Ok(NativeResult::Value(target));
    }
    let ok = set_integrity_level(interp, module, &target, freeze)?;
    if !ok {
        return Err(InterpError::Throw(type_error_value(
            "cannot freeze or seal: extensions could not be prevented",
        )));
    }
    Ok(NativeResult::Value(target))
}

/// §8.1.2.2 SetIntegrityLevel ( O, level ). `freeze` selects "frozen" over
/// "sealed" (sealed keeps data properties writable).
pub fn set_integrity_level(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: &Value,
    freeze: bool,
) -> Result<bool, InterpError> {
    if crate::interp::obj_as_object(target).is_some_and(|object| {
        object
            .borrow()
            .module_namespace_slot()
            .as_ref()
            .is_some_and(|namespace| !namespace.is_empty())
    }) {
        return Ok(false);
    }
    // Step 1: [[PreventExtensions]] — a Proxy trap runs; a `false` result
    // fails the whole operation.
    if !interp.prevent_extensions_value(module, target)? {
        return Ok(false);
    }
    // ES2025: a TypedArray over a resizable ArrayBuffer refuses the frozen
    // integrity level outright (its indexed width is not fixed, even at zero
    // length) — Object.freeze observes a TypeError.
    if freeze {
        if let Some(view) = crate::interp::obj_as_object(target)
            .and_then(|object| object.borrow().typed_array().cloned())
        {
            if view.storage.borrow().max_byte_length.is_some() {
                return Ok(false);
            }
        }
    }
    // Step 3: [[OwnPropertyKeys]] — a Proxy's ownKeys trap runs (and its
    // returned order drives the per-key defineProperty trap order).
    let keys = interp.own_property_keys(module, target)?;
    for key in keys {
        let key_value = match &key {
            PropertyKey::String(name) => Value::string(name.clone()),
            PropertyKey::Symbol(symbol) => Value::symbol(symbol.clone()),
        };
        // Freeze consults [[GetOwnProperty]] to know whether to clear
        // writability; seal defines {configurable:false} unconditionally.
        let descriptor = if freeze {
            interp.get_own_property(module, target, &key)?
        } else {
            None
        };
        let record = DescriptorRecord {
            descriptor: PropertyDescriptor::Data {
                value: descriptor
                    .as_ref()
                    .map(|d| match d {
                        PropertyDescriptor::Data { value, .. } => value.clone(),
                        PropertyDescriptor::Accessor { .. } => Value::undefined(),
                    })
                    .unwrap_or_else(Value::undefined),
                attr: Attribute {
                    writable: false,
                    enumerable: descriptor
                        .as_ref()
                        .is_some_and(|d| d.enumerable()),
                    configurable: false,
                },
            },
            presence: Presence {
                value: false,
                writable: freeze && descriptor.as_ref().is_some_and(|d| d.is_data()),
                get: false,
                set: false,
                enumerable: false,
                configurable: true,
            },
        };
        // [[DefineOwnProperty]] with the partial record — a Proxy's
        // defineProperty trap observes each key in order.
        object_define_property_record(interp, module, target.clone(), key_value, record, true)?;
    }
    Ok(true)
}

/// §20.1.2.12 Object.isFrozen / §20.1.2.19 Object.isSealed — TestIntegrityLevel
/// with observable [[IsExtensible]]/[[OwnPropertyKeys]]/[[GetOwnProperty]].
pub fn object_is_frozen(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    frozen: bool,
) -> bool {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    if !target.is_object() {
        // A non-Object argument is vacuously frozen/sealed.
        return true;
    }
    test_integrity_level(interp, module, &target, frozen)
        .unwrap_or(false)
}

/// §8.1.2.3 TestIntegrityLevel. An abrupt completion from a trap propagates
/// through the caller as a throw (the boolean entry point surfaces Ok only).
pub fn test_integrity_level(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: &Value,
    frozen: bool,
) -> Result<bool, InterpError> {
    // Step 2: extensible ⇒ neither frozen nor sealed. [[IsExtensible]] is
    // observable through a Proxy trap.
    if interp.is_extensible_value(module, target)? {
        return Ok(false);
    }
    // Step 3: every own property must be non-configurable (sealed) and, for
    // frozen, data properties must also be non-writable.
    let keys = interp.own_property_keys(module, target)?;
    for key in keys {
        let Some(descriptor) = interp.get_own_property(module, target, &key)? else {
            continue;
        };
        if descriptor.configurable() {
            return Ok(false);
        }
        if frozen {
            if let PropertyDescriptor::Data { attr, .. } = &descriptor {
                if attr.writable {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

/// The Reflect operations (§27.1) throw TypeError if `target` is not an
/// Object — and they do so BEFORE `ToPropertyKey(key)`, so a throwing key
/// conversion is never observed for a bad target.
pub fn reflect_require_object(target: &Value) -> Result<(), InterpError> {
    if crate::interp::obj_as_object(target).is_none() {
        return Err(InterpError::Throw(error_ctor(
            &Value::undefined(),
            &[Value::string("Reflect: first argument must be an object")],
            "TypeError",
        )));
    }
    Ok(())
}

// ---- helpers --------------------------------------------------------------

#[derive(Clone, Copy)]
pub enum EnumerableOwnKind {
    Keys,
    Values,
    Entries,
}

/// EnumerableOwnProperties: snapshot `[[OwnPropertyKeys]]`, then re-read each
/// string key's current own descriptor before optionally performing `Get`.
/// This ordering is observable when an earlier getter deletes a later key or
/// changes its enumerability.
pub fn enumerable_own_properties(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
    kind: EnumerableOwnKind,
) -> Result<NativeResult, InterpError> {
    let argument = args.first().cloned().unwrap_or_else(Value::undefined);
    let target = interp.to_object(&argument)?;
    let keys = interp.own_property_keys(module, &target)?;
    let mut result = Vec::new();
    for key in keys {
        let PropertyKey::String(name) = key else {
            continue;
        };
        let property_key = PropertyKey::String(name.clone());
        let Some(descriptor) = interp.get_own_property(module, &target, &property_key)? else {
            continue;
        };
        if !descriptor.enumerable() {
            continue;
        }
        match kind {
            EnumerableOwnKind::Keys => result.push(Value::string(name)),
            EnumerableOwnKind::Values => result.push(interp.get_property_value(
                module,
                &target,
                &Value::string(name),
                &target,
            )?),
            EnumerableOwnKind::Entries => {
                let value = interp.get_property_value(
                    module,
                    &target,
                    &Value::string(name.clone()),
                    &target,
                )?;
                result.push(make_array(
                    vec![Value::string(name), value],
                    interp.array_prototype(),
                ));
            }
        }
    }
    Ok(NativeResult::Value(make_array(
        result,
        interp.array_prototype(),
    )))
}

pub fn object_assign(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let target = args.first().cloned().unwrap_or_else(Value::undefined);
    let target = interp.to_object(&target)?;

    for source in args.iter().skip(1) {
        if source.is_nullish() {
            continue;
        }
        let source = interp.to_object(source)?;
        let keys = interp.own_property_keys(module, &source)?;
        for key in keys {
            let Some(descriptor) = interp.get_own_property(module, &source, &key)? else {
                continue;
            };
            if !descriptor.enumerable() {
                continue;
            }
            let key = key.to_value();
            let value = interp.get_property_value(module, &source, &key, &source)?;
            if !interp.set_property_value(module, &target, &key, value, &target)? {
                return Err(InterpError::Throw(type_error_value(
                    "Object.assign could not set target property",
                )));
            }
        }
    }

    Ok(NativeResult::Value(target))
}

/// Convert a Value to its object handle, matching `crate::interp::obj_as_object`
/// but accessible from builtins (which imports interp only loosely).
pub fn obj_as_object_value(v: &Value) -> Option<&js_runtime::object::JsObject> {
    match v.data() {
        ValueData::Object(o) => Some(o),
        // 阶段 6:object 身份经 as_immutable 逃逸(包装后句柄冻结)。
        ValueData::Function(f) => Some(&unsafe { f.as_immutable() }.object),
        ValueData::Generator(g) => Some(&unsafe { g.as_immutable() }.object),
        _ => None,
    }
}

// ---- test262 harness natives ----------------------------------------------
//
// The runtime conformance runner (`js-test262 --execute`) drives programs that
// call the test262 assertion API. Rather than evaluate the upstream `assert.js`
// (which leans on features this engine lacks), the core API is implemented
// directly as natives: `assert.sameValue` / `assert.notSameValue` /
// `assert.throws`, the `Test262Error` constructor, and `$DONE`.

pub fn define_data_property_or_throw(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    target: &Value,
    key: &str,
    value: Value,
) -> Result<(), InterpError> {
    // `CreateDataPropertyOrThrow` — observable [[DefineOwnProperty]] (Proxy
    // defineProperty traps fire; a rejected definition throws).
    interp
        .create_data_property(
            module,
            target,
            &PropertyKey::from_str(key),
            value,
        )
        .map_err(|_| {
            InterpError::Throw(type_error_value("cannot define the property"))
        })
}

pub fn object_inherits_from(value: &Value, prototype: &JsObject) -> bool {
    let mut current = obj_as_object(value).cloned();
    let mut seen = HashSet::new();
    while let Some(object) = current {
        let identity = object.addr();
        if !seen.insert(identity) {
            return false;
        }
        if Gc::ptr_eq(&object, prototype) {
            return true;
        }
        current = object
            .borrow()
            .proto
            .as_ref()
            .and_then(obj_as_object)
            .cloned();
    }
    false
}

/// Install the prototype methods on `%NumberPrototype%` / `%BooleanPrototype%`
/// / `%SymbolPrototype%` / `%BigIntPrototype%` and wire each constructor's
/// `prototype` property to the matching proto.
///
/// The four primitive prototypes are created (as bare objects inheriting from
/// `%ObjectPrototype%`) in `Interpreter::new`; this function fills in the
/// per-family surface so wrappers resolve `valueOf` / `toString` /
/// `constructor` through the real prototype chain. It must run after the
/// interpreter bootstrap (which creates the proto handles and installs the
/// Number/Boolean/Symbol globals).
///
/// `valueOf` and `toString` resolve to the per-family `*_PROTO_VALUE_OF` /
/// `*_PROTO_TO_STRING` natives — each performs the brand-checked
/// `ThisXxxValue` against the receiver's non-reflectable `primitive_slot` (the
/// slot `box_primitive` writes on every wrapper). They are installed as
/// `{writable:true, enumerable:false, configurable:true}` data properties,
/// mirroring `%ObjectPrototype%`'s own method posture.
///
/// The constructor `prototype` link reuses the property `JsFunction::new`
/// already installs on every callable (a fresh, non-configurable data
/// property); we overwrite its `value` with the realm's proto handle so
/// `Number.prototype === realm.number_proto` holds by identity. `%BigInt%` is
/// wired the same way even though it is callable-only (never constructible).
///
/// This function lives in js-vm (not js-runtime) because the method natives
/// are js-vm ids; js-runtime cannot depend on js-vm. It takes a `&mut Realm`
/// so the caller — the interpreter bootstrap in `interp.rs` — can invoke it
/// directly after creating the proto handles.
pub fn install_wrapper_prototype_methods(realm: &mut js_runtime::realm::Realm) {
    use id::*;
    use js_runtime::object::PrimitiveBrand;
    // (proto handle, @@toStringTag, global ctor name to rewire, family brand,
    //  per-family valueOf/toString native ids, and the family's zero primitive
    //  installed as the proto's OWN `primitive_slot` so
    //  `Number.prototype.valueOf()` is `0`, not a throw). Per spec
    //  `%SymbolPrototype%` / `%BigIntPrototype%` are ORDINARY objects (no
    //  internal slot), so their `valueOf`/`toString` throw on the proto itself —
    //  they carry `None` for the zero.
    #[allow(clippy::type_complexity)]
    let entries: Vec<(
        Option<JsObject>,
        &'static str,
        Option<&'static str>,
        PrimitiveBrand,
        u16,
        u16,
        Option<Value>,
    )> = vec![
        (
            realm.number_proto.as_ref().cloned(),
            "Number",
            Some("Number"),
            PrimitiveBrand::Number,
            NUMBER_PROTO_VALUE_OF,
            NUMBER_PROTO_TO_STRING,
            Some(Value::integer(0)),
        ),
        (
            realm.boolean_proto.as_ref().cloned(),
            "Boolean",
            Some("Boolean"),
            PrimitiveBrand::Boolean,
            BOOLEAN_PROTO_VALUE_OF,
            BOOLEAN_PROTO_TO_STRING,
            Some(Value::boolean(false)),
        ),
        (
            realm.symbol_proto.as_ref().cloned(),
            "Symbol",
            Some("Symbol"),
            PrimitiveBrand::Symbol,
            SYMBOL_PROTO_VALUE_OF,
            SYMBOL_PROTO_TO_STRING,
            None,
        ),
        (
            realm.string_proto.as_ref().cloned(),
            "String",
            Some("String"),
            PrimitiveBrand::String,
            STRING_PROTO_VALUE_OF,
            STRING_PROTO_TO_STRING,
            Some(Value::string("")),
        ),
        (
            realm.bigint_proto.as_ref().cloned(),
            "BigInt",
            Some("BigInt"),
            PrimitiveBrand::BigInt,
            BIGINT_PROTO_VALUE_OF,
            BIGINT_PROTO_TO_STRING,
            None,
        ),
    ];

    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };

    for (proto, tag, ctor_global, brand, value_of_id, to_string_id, proto_zero) in entries {
        let Some(proto) = proto else {
            continue;
        };
        // Per-family `valueOf` / `toString`: brand-checked `ThisXxxValue`.
        // `Number.prototype.toString.length` is 1 (the `radix` argument); every
        // other family's toString/valueOf is length 0.
        let to_string_length: u16 = if brand == PrimitiveBrand::Number {
            1
        } else {
            0
        };
        let mut value_of = JsFunction::new("valueOf", 0, 0);
        value_of.native = Some(value_of_id);
        let mut to_string_fn = JsFunction::new("toString", 0, to_string_length);
        to_string_fn.native = Some(to_string_id);
        {
            let mut b = proto.borrow_mut();
            // The prototype's builtin `[[Class]]` name: `%ObjectPrototype%.toString`
            // derives "[object Number]" / "[object Boolean]" / ... from this (NOT
            // from an own @@toStringTag — only Symbol/BigInt carry one, below).
            b.class = tag;
            b.properties.insert(
                "valueOf".into(),
                PropertyDescriptor::Data {
                    value: Value::function(value_of),
                    attr: method_attr,
                },
            );
            b.properties.insert(
                "toString".into(),
                PropertyDescriptor::Data {
                    value: Value::function(to_string_fn),
                    attr: method_attr,
                },
            );
            if matches!(
                brand,
                PrimitiveBrand::Number | PrimitiveBrand::String | PrimitiveBrand::BigInt
            ) {
                let mut to_locale_string = JsFunction::new("toLocaleString", 0, 0);
                to_locale_string.native = Some(to_string_id);
                b.properties.insert(
                    "toLocaleString".into(),
                    PropertyDescriptor::Data {
                        value: Value::function(to_locale_string),
                        attr: method_attr,
                    },
                );
            }
            // `@@toStringTag` — ONLY `%SymbolPrototype%` / `%BigIntPrototype%`
            // own it (§19.4.3 / §21.x), as a NON-writable, non-enumerable,
            // CONFIGURABLE data property. Number/Boolean/String.prototype do
            // NOT carry one: their wrappers classify via the builtin brand
            // (`class` above), so a wrapper has no @@toStringTag property at
            // all — `(new Number(1))[Symbol.toStringTag] === undefined`.
            if matches!(brand, PrimitiveBrand::Symbol | PrimitiveBrand::BigInt) {
                let sym = js_runtime::value::JsSymbol::to_string_tag();
                b.insert_symbol_property(
                    sym.id,
                    PropertyDescriptor::Data {
                        value: Value::string(tag),
                        attr: Attribute {
                            writable: false,
                            enumerable: false,
                            configurable: true,
                        },
                    },
                );
            }
            // `%NumberPrototype%` / `%StringPrototype%` / `%BooleanPrototype%`
            // ARE wrappers carrying the family's zero internal slot, so
            // `Number.prototype.valueOf()` is `0` (not a throw). The slot is
            // non-reflectable and brand-checked, so a plain `{}` receiver (no
            // slot) does NOT inherit a value — its `valueOf()` throws.
            if let Some(zero) = proto_zero {
                b.set_primitive_slot(Some(js_runtime::object::PrimitiveSlot { brand, value: zero }));
            }
            match brand {
                PrimitiveBrand::Number => {
                    b.insert_string_property(
                        "toFixed".into(),
                        PropertyDescriptor::Data {
                            value: native_fn_with_length("toFixed", NUM_TO_FIXED, 1),
                            attr: method_attr,
                        },
                    );
                    b.insert_string_property(
                        "toExponential".into(),
                        PropertyDescriptor::Data {
                            value: native_fn_with_length(
                                "toExponential",
                                NUMBER_PROTO_TO_EXPONENTIAL,
                                1,
                            ),
                            attr: method_attr,
                        },
                    );
                    b.insert_string_property(
                        "toPrecision".into(),
                        PropertyDescriptor::Data {
                            value: native_fn_with_length(
                                "toPrecision",
                                NUMBER_PROTO_TO_PRECISION,
                                1,
                            ),
                            attr: method_attr,
                        },
                    );
                }
                PrimitiveBrand::String => {
                    for (name, native, length) in [
                        ("at", STR_AT, 1),
                        ("charAt", STR_CHAR_AT, 1),
                        ("charCodeAt", STR_CHAR_CODE_AT, 1),
                        ("codePointAt", STR_CODE_POINT_AT, 1),
                        ("concat", STR_CONCAT, 1),
                        ("endsWith", STR_ENDS_WITH, 1),
                        ("includes", STR_INCLUDES, 1),
                        ("indexOf", STR_INDEX_OF, 1),
                        ("isWellFormed", STR_IS_WELL_FORMED, 0),
                        ("lastIndexOf", STR_LAST_INDEX_OF, 1),
                        ("match", STR_MATCH, 1),
                        ("matchAll", STR_MATCH_ALL, 1),
                        ("normalize", STR_NORMALIZE, 0),
                        ("padEnd", STR_PAD_END, 1),
                        ("padStart", STR_PAD_START, 1),
                        ("replace", STR_REPLACE, 2),
                        ("replaceAll", STR_REPLACE_ALL, 2),
                        ("repeat", STR_REPEAT, 1),
                        ("search", STR_SEARCH, 1),
                        ("slice", STR_SLICE, 2),
                        ("split", STR_SPLIT, 2),
                        ("startsWith", STR_STARTS_WITH, 1),
                        ("substring", STR_SUBSTRING, 2),
                        ("toLowerCase", STR_LOWER, 0),
                        ("toLocaleLowerCase", STR_LOWER, 0),
                        ("toLocaleUpperCase", STR_UPPER, 0),
                        ("localeCompare", STR_LOCALE_COMPARE, 1),
                        ("toWellFormed", STR_TO_WELL_FORMED, 0),
                        ("toUpperCase", STR_UPPER, 0),
                        ("trim", STR_TRIM, 0),
                        ("trimEnd", STR_TRIM_END, 0),
                        ("trimStart", STR_TRIM_START, 0),
                        // Annex B B.2.3 HTML-tagging methods.
                        ("anchor", STR_ANCHOR, 1),
                        ("big", STR_BIG, 0),
                        ("blink", STR_BLINK, 0),
                        ("bold", STR_BOLD, 0),
                        ("fixed", STR_FIXED, 0),
                        ("fontcolor", STR_FONTCOLOR, 1),
                        ("fontsize", STR_FONTSIZE, 1),
                        ("italics", STR_ITALICS, 0),
                        ("link", STR_LINK, 1),
                        ("small", STR_SMALL, 0),
                        ("strike", STR_STRIKE, 0),
                        ("sub", STR_SUB, 0),
                        ("sup", STR_SUP, 0),
                        ("substr", STR_SUBSTR, 2),
                    ] {
                        b.insert_string_property(
                            name.into(),
                            PropertyDescriptor::Data {
                                value: native_fn_with_length(name, native, length),
                                attr: method_attr,
                            },
                        );
                    }
                    b.insert_string_property(
                        "length".into(),
                        PropertyDescriptor::Data {
                            value: Value::integer(0),
                            attr: Attribute::read_only(),
                        },
                    );
                    // Annex B: `trimLeft`/`trimRight` are aliases sharing the
                    // SAME function object as `trimStart`/`trimEnd`
                    // (B.2.3.17/B.2.3.14 reference identity).
                    for (alias, target) in
                        [("trimLeft", "trimStart"), ("trimRight", "trimEnd")]
                    {
                        if let Some(descriptor) = b.properties.get(target).cloned() {
                            b.insert_string_property(alias.into(), descriptor);
                        }
                    }
                }
                _ => {}
            }
        }

        // Rewire the constructor's `prototype` property to this proto handle,
        // and install `constructor` on the proto pointing back at the ctor.
        // `JsFunction::new` already created the prototype slot as a writable,
        // non-configurable data property holding a fresh ordinary object; we
        // overwrite its `value` with the realm's proto handle (the spec allows
        // this because the slot stays writable), so
        // `Number.prototype === realm.number_proto` holds by identity.
        if let Some(global_name) = ctor_global {
            if let Some(ctor_value) = realm.globals.get(global_name).cloned() {
                if let Some(ctor_obj) = crate::interp::obj_as_object(&ctor_value).cloned() {
                    let already_wired = ctor_obj
                        .borrow()
                        .properties
                        .get("prototype")
                        .and_then(|d| match d {
                            PropertyDescriptor::Data { value, .. } => match value.data() {
                                ValueData::Object(o) => Some(o.clone()),
                                _ => None,
                            },
                            _ => None,
                        })
                        .map(|current| Gc::ptr_eq(&current, &proto))
                        .unwrap_or(false);
                    if !already_wired {
                        ctor_obj.borrow_mut().properties.insert(
                            "prototype".into(),
                            PropertyDescriptor::Data {
                                value: Value::object(proto.clone()),
                                attr: Attribute::read_only(),
                            },
                        );
                    }
                    proto.borrow_mut().properties.insert(
                        "constructor".into(),
                        PropertyDescriptor::Data {
                            value: ctor_value,
                            attr: method_attr,
                        },
                    );
                    if global_name == "Number" {
                        let constant_attr = Attribute {
                            writable: false,
                            enumerable: false,
                            configurable: false,
                        };
                        let constants = [
                            ("EPSILON", f64::EPSILON),
                            ("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0),
                            ("MAX_VALUE", f64::MAX),
                            ("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0),
                            ("MIN_VALUE", f64::from_bits(1)),
                            ("NaN", f64::NAN),
                            ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
                            ("POSITIVE_INFINITY", f64::INFINITY),
                        ];
                        let mut constructor = ctor_obj.borrow_mut();
                        for (name, number) in constants {
                            constructor.properties.insert(
                                name.into(),
                                PropertyDescriptor::Data {
                                    value: Value::number(number),
                                    attr: constant_attr,
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    // `%SymbolPrototype%[Symbol.toPrimitive]` — present ONLY on
    // Symbol.prototype (not the other wrapper protos). §19.4.3.4.1:
    // `ThisSymbolValue` returns the symbol for a Symbol primitive OR a Symbol
    // wrapper (it does NOT throw on a wrapper), so `Object(s)[@@toPrimitive]()`
    // === s; `String(Object(Symbol()))` still throws, but at the later
    // `ToString(symbol)` — not here. Installed length 1 (the `hint`),
    // non-writable, non-enumerable, CONFIGURABLE.
    if let Some(symbol_proto) = realm.symbol_proto.clone() {
        let mut to_prim = JsFunction::new("[Symbol.toPrimitive]", 0, 1);
        to_prim.native = Some(SYMBOL_TO_PRIMITIVE);
        symbol_proto.borrow_mut().insert_symbol_property(
            js_runtime::value::JsSymbol::to_primitive().id,
            PropertyDescriptor::Data {
                value: Value::function(to_prim),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
        // `%SymbolPrototype%.description` — an own accessor whose getter's
        // `.name` is "get description" (prop-desc assertions check it).
        let mut getter = JsFunction::new("get description", 0, 0);
        getter.native = Some(SYMBOL_PROTO_DESCRIPTION);
        if let Some(function_proto) = realm.function_proto.clone() {
            getter.object.borrow_mut().proto = Some(function_proto);
        }
        symbol_proto.borrow_mut().insert_string_property(
            "description".into(),
            PropertyDescriptor::Accessor {
                get: Some(Value::function(getter)),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
}

/// ValidateAndApplyPropertyDescriptor (ECMA-262 §7.3.3) — the core of
/// `[[DefineOwnProperty]]`.
///
/// `descriptor` is the already-`ToPropertyDescriptor`-converted record. `key`
/// is the property name. `extensible` is `O.[[Extensible]]`. The current own
/// property is read from `obj` via the ordinary `[[GetOwnProperty]]`.
///
/// Returns `Ok(())` when the descriptor is compatible (and has been applied),
/// or `Err(Throw(TypeError))` when it violates an invariant. The two notable
/// behaviours the legacy `object_define_property` got wrong, both fixed here:
///
/// - `current == None` and `extensible` → the property is created (the legacy
///   code returned `compatible = false` for every absent property, rejecting
///   `Object.defineProperty({}, 'x', {value:1})`).
/// - accessor ↔ data transitions and the non-configurable invariants are
///   honoured.
/// ECMA-262 7.3.4 ValidateAndApplyPropertyDescriptor, presence-aware: a
/// descriptor object's absent fields must inherit from the current property
/// (step 9-12). `presence` records which fields the caller's descriptor
/// actually specified. The descriptor-object entry (`..._requested`) computes
/// it from the raw object; CreateDataProperty (a fully-specified descriptor)
/// passes all-present.
pub fn validate_and_apply_property_descriptor(
    obj: &JsObject,
    key: PropertyKey,
    descriptor: PropertyDescriptor,
    presence: Presence,
    extensible: bool,
) -> Result<(), InterpError> {
    let desc_is_accessor = presence.get || presence.set;
    let desc_is_data = (presence.value || presence.writable) && !desc_is_accessor;

    // Arguments Exotic Object [[DefineOwnProperty]] (sec-arguments-exotic-
    // objects-defineownproperty-p-desc): determine whether `P` is a mapped
    // index BEFORE the ordinary define, and apply the post-define mapping
    // effects after it.
    let arg_index = match (&key, obj.borrow().arguments()) {
        (PropertyKey::String(name), Some(args)) => crate::interp::array_index(name).and_then(|i| {
            if args.mapped
                && i < args.parameter_cells.len()
                && args.parameter_cells[i].is_some()
                && !args.deleted.get(i).copied().unwrap_or(true)
            {
                Some(i)
            } else {
                None
            }
        }),
        _ => None,
    };

    // 1. Read O.[[GetOwnProperty]](P) as `current`.
    let current = read_own_descriptor(obj, &key);

    // 2. current == None case.
    let Some(current) = current else {
        if !extensible {
            return Err(InterpError::Throw(type_error_value(
                "Cannot define property: object is not extensible",
            )));
        }
        // 7.3.3 step 3: create a fresh property from `descriptor`, filling
        // attribute defaults (false) for any unspecified attribute.
        write_own_descriptor(obj, &key, descriptor);
        return Ok(());
    };

    // 3. If the descriptor carries no field, return without writing.
    if !(presence.value
        || presence.writable
        || presence.get
        || presence.set
        || presence.enumerable
        || presence.configurable)
    {
        return Ok(());
    }

    let current_configurable = current.configurable();

    // 4. Non-configurable invariants.
    if !current_configurable {
        // 4.a. [[Configurable]] may not transition to true.
        if presence.configurable && descriptor.configurable() {
            return Err(InterpError::Throw(type_error_value(
                "Cannot redefine property: non-configurable property cannot become configurable",
            )));
        }
        // 4.b. [[Enumerable]] may not change.
        if presence.enumerable && descriptor.enumerable() != current.enumerable() {
            return Err(InterpError::Throw(type_error_value(
                "Cannot redefine property: cannot change enumerability of a non-configurable property",
            )));
        }
    }

    // 5. Data ↔ accessor transitions against a non-configurable current.
    if !current_configurable {
        if current.is_data() && desc_is_accessor {
            return Err(InterpError::Throw(type_error_value(
                "Cannot redefine property: cannot convert data property to accessor",
            )));
        }
        if current.is_accessor() && desc_is_data {
            return Err(InterpError::Throw(type_error_value(
                "Cannot redefine property: cannot convert accessor to data property",
            )));
        }
    }

    // 6. Same-category refinements (only present fields constrain).
    if let PropertyDescriptor::Data {
        value: cur_val,
        attr: cur_attr,
    } = &current
    {
        if desc_is_data && !cur_attr.configurable && !cur_attr.writable {
            // 6.a [[Writable]] may transition true→false, not false→true.
            if presence.writable && descriptor.writable() {
                return Err(InterpError::Throw(type_error_value(
                    "Cannot redefine property: non-writable property cannot become writable",
                )));
            }
            // 6.b If current is non-writable, value may not change (SameValue).
            if presence.value {
                let new_val = match &descriptor {
                    PropertyDescriptor::Data { value, .. } => value,
                    _ => unreachable!("desc_is_data implies Data"),
                };
                if !same_value(new_val, cur_val) {
                    return Err(InterpError::Throw(type_error_value(
                        "Cannot redefine property: cannot change value of a non-writable property",
                    )));
                }
            }
        }
    }
    if let PropertyDescriptor::Accessor {
        get: cur_get,
        set: cur_set,
        ..
    } = &current
    {
        if desc_is_accessor && !current_configurable {
            let new_get = match &descriptor {
                PropertyDescriptor::Accessor { get, .. } => get,
                _ => unreachable!("desc_is_accessor implies Accessor"),
            };
            let new_set = match &descriptor {
                PropertyDescriptor::Accessor { set, .. } => set,
                _ => unreachable!("desc_is_accessor implies Accessor"),
            };
            if (presence.get && !same_value_opt(new_get, cur_get))
                || (presence.set && !same_value_opt(new_set, cur_set))
            {
                return Err(InterpError::Throw(type_error_value(
                    "Cannot redefine property: cannot change get/set of a non-configurable accessor",
                )));
            }
        }
    }

    // 7. Apply — merge present fields over the current property. Extract what
    //    the arguments post-define step needs BEFORE `descriptor` is moved.
    let arg_forward_value = arg_index
        .filter(|_| presence.value)
        .and_then(|_| match &descriptor {
            PropertyDescriptor::Data { value, .. } => Some(value.clone()),
            _ => Some(Value::undefined()),
        });
    let arg_break_for_nonwritable = presence.writable && !descriptor.writable();
    let merged = merge_descriptors(current, descriptor, presence);
    write_own_descriptor(obj, &key, merged);

    // 8. Arguments post-define mapping effects (sec-arguments-exotic-objects-
    //    defineownproperty-p-desc):
    //    a. `[[Value]]` present → forward the value to the shared parameter
    //       cell FIRST (so the formal parameter sees it even when the mapping
    //       is about to be broken — spec step "Set mappedValue to
    //       Desc.[[Value]]" then writes it back into the map).
    //    b. Accessor descriptor OR `[[Writable]]` present-and-false → break the
    //       parameter mapping (the live value was already baked into the own
    //       property via the merge above, so the property keeps it).
    if let Some(i) = arg_index {
        let mut data = obj.borrow_mut();
        if let Some(args_rc) = data.arguments_mut() {
            let args_mut = std::rc::Rc::make_mut(args_rc);
            if i < args_mut.deleted.len() {
                if let Some(v) = arg_forward_value {
                    if let Some(cell) = &args_mut.parameter_cells[i] {
                        let _ = cell.set_mutable(v);
                    }
                }
                if desc_is_accessor || arg_break_for_nonwritable {
                    args_mut.deleted[i] = true;
                }
            }
        }
    }
    Ok(())
}

/// Read an ordinary own property descriptor for `key` from `obj` (string or
/// symbol storage). Returns `None` when the property is absent. Mirrors
/// `[[GetOwnProperty]]` for ordinary objects.
pub fn read_own_descriptor(obj: &JsObject, key: &PropertyKey) -> Option<PropertyDescriptor> {
    let borrowed = obj.borrow();
    // Module namespace exotic [[GetOwnProperty]]: an exported string key has
    // the immutable descriptor { [[Writable]]: true, [[Enumerable]]: true,
    // [[Configurable]]: false } (its value is the live indirect binding, which
    // `ValidateAndApplyPropertyDescriptor` never inspects for a no-change
    // define). A non-exported string key has no own property, so a define is
    // rejected (the namespace is non-extensible). Symbol keys fall through to
    // the ordinary `symbol_properties` table (e.g. `Symbol.toStringTag`).
    if let (Some(namespace), PropertyKey::String(name)) = (&borrowed.module_namespace_slot(), key) {
        if namespace.contains_key(name.as_str()) {
            return Some(PropertyDescriptor::Data {
                value: Value::undefined(),
                attr: Attribute {
                    writable: true,
                    enumerable: true,
                    configurable: false,
                },
            });
        }
        return None;
    }
    match key {
        PropertyKey::String(name) => {
            // Dense elements carry default attributes; a same-index dictionary
            // key would be stale shadowed state, so the vector wins.
            if let Some(elements) = borrowed.elements.as_deref() {
                if let Some(index) = crate::interp::array_index(name) {
                    if let Some(slot) = elements.get(index) {
                        if !slot.is_array_hole() {
                            return Some(PropertyDescriptor::data(slot.clone()));
                        }
                    }
                }
            }
            let descriptor = borrowed.properties.get(name).cloned()?;
            // Arguments Exotic [[GetOwnProperty]]: a live mapped index's
            // [[Value]] is the shared parameter cell's CURRENT value, not the
            // call-entry snapshot. ValidateAndApplyPropertyDescriptor reads
            // `current` through this path, so a `defineProperty(arguments, i,
            // {value: v})`-style no-change check against a non-writable property
            // must compare against the live value.
            if let Some(args) = &borrowed.arguments() {
                if let Some(index) = crate::interp::array_index(name) {
                    if args.mapped
                        && index < args.parameter_cells.len()
                        && args.parameter_cells[index].is_some()
                        && !args.deleted.get(index).copied().unwrap_or(true)
                    {
                        if let PropertyDescriptor::Data { attr, .. } = &descriptor {
                            let live = args.parameter_cells[index]
                                .as_ref()
                                .and_then(|c| c.get().ok())
                                .unwrap_or_else(|| Value::undefined());
                            return Some(PropertyDescriptor::Data {
                                value: live,
                                attr: *attr,
                            });
                        }
                    }
                }
            }
            Some(descriptor)
        }
        PropertyKey::Symbol(symbol) => borrowed.symbol_properties.get(&symbol.id).cloned(),
    }
}

/// Write (insert/replace) an own property descriptor for `key` on `obj`, keeping
/// `property_order` / `symbol_order` consistent with `OrdinaryOwnPropertyKeys`.
pub fn write_own_descriptor(obj: &JsObject, key: &PropertyKey, descriptor: PropertyDescriptor) {
    // A module namespace exotic object's own properties are immutable: its
    // exported bindings and `Symbol.toStringTag` never change.
    // `validate_and_apply_property_descriptor` still validates a descriptor
    // against the current one, but applying it here is a no-op.
    if obj.borrow().module_namespace_slot().is_some() {
        let _ = (key, descriptor);
        return;
    }
    let mut borrowed = obj.borrow_mut();
    match key {
        PropertyKey::String(name) => borrowed.insert_string_property(name.clone(), descriptor),
        PropertyKey::Symbol(symbol) => borrowed.insert_symbol_property(symbol.id, descriptor),
    }
}

/// Merge a requested `descriptor` over the `current` property. ECMA-262
/// ValidateAndApplyPropertyDescriptor step 9-12: unspecified fields inherit
/// from the current property, and a specified field replaces it. Presence is
/// threaded from the raw descriptor object so an absent field (e.g. `writable`
/// in `defineProperty(o, "x", {configurable:false})`) leaves the current value
/// untouched instead of materializing to `false`.
pub fn merge_descriptors(
    current: PropertyDescriptor,
    descriptor: PropertyDescriptor,
    presence: Presence,
) -> PropertyDescriptor {
    // Spec step 9-12 field inheritance:
    //   If Desc.[[Configurable]] is absent → keep current's.
    //   If Desc.[[Enumerable]]  is absent → keep current's.
    //   If Desc is a data descriptor: absent [[Value]] → current value;
    //       absent [[Writable]] → current writable.
    //   If Desc is an accessor descriptor: absent get/set → current get/set.
    let current_attr = current.attr();
    let new_attr = descriptor.attr();
    let attr = Attribute {
        writable: if presence.writable {
            new_attr.writable
        } else {
            current_attr.writable
        },
        enumerable: if presence.enumerable {
            new_attr.enumerable
        } else {
            current_attr.enumerable
        },
        configurable: if presence.configurable {
            new_attr.configurable
        } else {
            current_attr.configurable
        },
    };
    let desc_is_accessor = presence.get || presence.set;
    let desc_is_data = presence.value || presence.writable;
    if desc_is_accessor {
        let (new_get, new_set) = match descriptor {
            PropertyDescriptor::Accessor { get, set, .. } => (get, set),
            _ => (None, None),
        };
        let (cur_get, cur_set) = match current {
            PropertyDescriptor::Accessor { get, set, .. } => (get, set),
            _ => (None, None),
        };
        PropertyDescriptor::Accessor {
            get: if presence.get { new_get } else { cur_get },
            set: if presence.set { new_set } else { cur_set },
            attr,
        }
    } else if desc_is_data {
        let new_value = match &descriptor {
            PropertyDescriptor::Data { value, .. } => value.clone(),
            _ => Value::undefined(),
        };
        let value = if presence.value {
            new_value
        } else {
            match &current {
                PropertyDescriptor::Data { value, .. } => value.clone(),
                _ => Value::undefined(),
            }
        };
        PropertyDescriptor::Data { value, attr }
    } else {
        // A descriptor containing only [[Enumerable]] / [[Configurable]] is
        // generic. It updates attributes without changing the current
        // property's data/accessor category or its value/get/set fields.
        match current {
            PropertyDescriptor::Data { value, .. } => PropertyDescriptor::Data { value, attr },
            PropertyDescriptor::Accessor { get, set, .. } => {
                PropertyDescriptor::Accessor { get, set, attr }
            }
        }
    }
}

/// `SameValue` extended to `Option<Value>`: two `None`s are equal, a value vs
/// `None` is not, otherwise SameValue.
pub fn same_value_opt(a: &Option<Value>, b: &Option<Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => same_value(x, y),
        _ => false,
    }
}


pub fn to_property_descriptor_record(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    desc: &Value,
) -> Result<DescriptorRecord, InterpError> {
    if !desc.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Property description must be an object",
        )));
    }

    let enumerable = descriptor_field(interp, module, desc, "enumerable")?;
    let configurable = descriptor_field(interp, module, desc, "configurable")?;
    let value = descriptor_field(interp, module, desc, "value")?;
    let writable = descriptor_field(interp, module, desc, "writable")?;
    let get = descriptor_field(interp, module, desc, "get")?;
    if let Some(getter) = &get {
        if !getter.is_undefined() && !interp.is_callable_value(getter)? {
            return Err(InterpError::Throw(type_error_value(
                "Getter must be callable or undefined",
            )));
        }
    }
    let set = descriptor_field(interp, module, desc, "set")?;
    if let Some(setter) = &set {
        if !setter.is_undefined() && !interp.is_callable_value(setter)? {
            return Err(InterpError::Throw(type_error_value(
                "Setter must be callable or undefined",
            )));
        }
    }

    let presence = Presence {
        value: value.is_some(),
        writable: writable.is_some(),
        get: get.is_some(),
        set: set.is_some(),
        enumerable: enumerable.is_some(),
        configurable: configurable.is_some(),
    };
    if (presence.value || presence.writable) && (presence.get || presence.set) {
        return Err(InterpError::Throw(type_error_value(
            "Invalid property descriptor: cannot specify both value/writable and get/set",
        )));
    }

    let attr = Attribute {
        writable: writable.as_ref().is_some_and(is_truthy),
        enumerable: enumerable.as_ref().is_some_and(is_truthy),
        configurable: configurable.as_ref().is_some_and(is_truthy),
    };
    let descriptor = if presence.get || presence.set {
        PropertyDescriptor::Accessor {
            get: get.filter(|value| !value.is_undefined()),
            set: set.filter(|value| !value.is_undefined()),
            attr,
        }
    } else {
        PropertyDescriptor::Data {
            value: value.unwrap_or_else(Value::undefined),
            attr,
        }
    };
    Ok(DescriptorRecord {
        descriptor,
        presence,
    })
}

pub fn complete_property_descriptor_record(
    mut record: DescriptorRecord,
) -> DescriptorRecord {
    record.presence = match record.descriptor {
        PropertyDescriptor::Accessor { .. } => Presence {
            get: true,
            set: true,
            enumerable: true,
            configurable: true,
            ..Presence::default()
        },
        PropertyDescriptor::Data { .. } => Presence {
            value: true,
            writable: true,
            enumerable: true,
            configurable: true,
            ..Presence::default()
        },
    };
    record
}

pub fn is_compatible_property_descriptor(
    extensible: bool,
    record: &DescriptorRecord,
    current: Option<PropertyDescriptor>,
) -> bool {
    let object = js_runtime::object::ObjectData::new_handle();
    object.borrow_mut().set_non_extensible(!extensible);
    let key = PropertyKey::String("proxy compatibility".into());
    if let Some(current) = current {
        write_own_descriptor(&object, &key, current);
    }
    validate_and_apply_property_descriptor(
        &object,
        key,
        record.descriptor.clone(),
        record.presence,
        extensible,
    )
    .is_ok()
}

#[cfg(test)]
mod validate_and_apply_tests {
    use super::*;
    use js_runtime::object::ObjectData;

    fn fresh_obj() -> JsObject {
        ObjectData::new_handle()
    }

    /// Tests use fully-specified data descriptors: every data/attribute field
    /// present, no get/set (which would make `desc_is_accessor` true).
    fn all_present() -> Presence {
        Presence {
            value: true,
            writable: true,
            get: false,
            set: false,
            enumerable: true,
            configurable: true,
        }
    }

    #[test]
    fn define_new_data_property_succeeds() {
        // The legacy bug: defining a brand-new property returned "incompatible".
        let obj = fresh_obj();
        let desc = PropertyDescriptor::Data {
            value: Value::integer(1),
            attr: Attribute::writable(),
        };
        validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("x"),
            desc,
            Presence {
                value: true,
                writable: true,
                get: false,
                set: false,
                enumerable: true,
                configurable: true,
            },
            true,
        )
        .unwrap();
        let b = obj.borrow();
        let installed = b.properties.get("x").cloned();
        assert!(matches!(installed, Some(PropertyDescriptor::Data { .. })));
    }

    #[test]
    fn define_new_on_non_extensible_throws() {
        let obj = fresh_obj();
        obj.borrow_mut().set_non_extensible(true);
        let desc = PropertyDescriptor::data(Value::integer(1));
        let res = validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("x"),
            desc,
            Presence {
                value: true,
                writable: true,
                get: false,
                set: false,
                enumerable: true,
                configurable: true,
            },
            false,
        );
        assert!(matches!(res, Err(InterpError::Throw(_))));
    }

    #[test]
    fn redefine_non_configurable_value_with_same_value_ok() {
        let obj = fresh_obj();
        let initial = PropertyDescriptor::Data {
            value: Value::integer(1),
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: false,
            },
        };
        validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            initial,
            all_present(),
            true,
        )
        .unwrap();
        // Same value, same attrs -> OK.
        let same = PropertyDescriptor::Data {
            value: Value::integer(1),
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: false,
            },
        };
        let res = validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            same,
            all_present(),
            true,
        );
        assert!(res.is_ok());
    }

    #[test]
    fn change_non_configurable_value_throws() {
        let obj = fresh_obj();
        let initial = PropertyDescriptor::Data {
            value: Value::integer(1),
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: false,
            },
        };
        validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            initial,
            all_present(),
            true,
        )
        .unwrap();
        let attempt = PropertyDescriptor::Data {
            value: Value::integer(2),
            attr: Attribute {
                writable: false,
                enumerable: true,
                configurable: false,
            },
        };
        let res = validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            attempt,
            all_present(),
            true,
        );
        assert!(matches!(res, Err(InterpError::Throw(_))));
    }

    #[test]
    fn data_to_accessor_transition_on_configurable_ok() {
        let obj = fresh_obj();
        let initial = PropertyDescriptor::data(Value::integer(1));
        validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            initial,
            all_present(),
            true,
        )
        .unwrap();
        let accessor = PropertyDescriptor::accessor(Some(Value::undefined()), None);
        let res = validate_and_apply_property_descriptor(
            &obj,
            PropertyKey::from_str("k"),
            accessor,
            Presence {
                get: true,
                set: true,
                enumerable: true,
                configurable: true,
                ..Presence::default()
            },
            true,
        );
        assert!(res.is_ok());
        assert!(obj.borrow().properties.get("k").unwrap().is_accessor());
    }
}

#[cfg(test)]
mod define_property_tests {
    use super::*;
    use js_runtime::object::ObjectData;

    fn fully_specified_data() -> Presence {
        Presence {
            value: true,
            writable: true,
            get: false,
            set: false,
            enumerable: true,
            configurable: true,
        }
    }

    #[test]
    fn object_define_property_defines_new_property() {
        let handle = ObjectData::new_handle();
        validate_and_apply_property_descriptor(
            &handle,
            PropertyKey::String("x".into()),
            PropertyDescriptor::Data {
                value: Value::integer(7),
                attr: Attribute::writable(),
            },
            fully_specified_data(),
            true,
        )
        .unwrap();
        assert!(handle.borrow().properties.contains_key("x"));
    }

    #[test]
    fn new_property_rejects_non_extensible_target() {
        let target = ObjectData::new_handle();
        let result = validate_and_apply_property_descriptor(
            &target,
            PropertyKey::String("y".into()),
            PropertyDescriptor::Data {
                value: Value::integer(1),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
            Presence {
                value: true,
                ..Presence::default()
            },
            false,
        );
        assert!(matches!(result, Err(InterpError::Throw(_))));
    }

    #[test]
    fn generic_descriptor_preserves_accessor_category() {
        let target = js_runtime::object::ObjectData::new_handle();
        let getter = native_fn("get x", id::OBJECT_PROTO_VALUE_OF);
        target.borrow_mut().insert_string_property(
            "x".into(),
            PropertyDescriptor::Accessor {
                get: Some(getter.clone()),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
        validate_and_apply_property_descriptor(
            &target,
            PropertyKey::String("x".into()),
            PropertyDescriptor::Data {
                value: Value::undefined(),
                attr: Attribute {
                    writable: false,
                    enumerable: true,
                    configurable: false,
                },
            },
            Presence {
                enumerable: true,
                ..Presence::default()
            },
            true,
        )
        .unwrap();
        let descriptor = target.borrow().properties.get("x").cloned().unwrap();
        assert!(descriptor.enumerable());
        match descriptor {
            PropertyDescriptor::Accessor { get: Some(get), .. } => {
                assert!(same_value(&get, &getter));
            }
            _ => panic!("generic descriptor changed accessor into data property"),
        }
    }
}
