//! ShadowRealm 与 wrapped function（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


pub fn install_shadow_realm_intrinsics(realm: &mut js_runtime::realm::Realm) {
    use id::*;
    let shadow_realm_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = shadow_realm_proto.borrow_mut();
        prototype.class = "ShadowRealm";
        prototype.proto = realm.object_proto.clone().map(Value::object);
        let method_attr = Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        };
        for (name, native, length) in [
            ("evaluate", SHADOW_REALM_EVALUATE, 1),
            ("importValue", SHADOW_REALM_IMPORT_VALUE, 2),
        ] {
            let method = native_fn_with_length(name, native, length);
            if let Some(function) = method.as_function() {
                function.object.borrow_mut().proto = realm.function_proto.clone();
            }
            prototype.insert_string_property(
                name.into(),
                PropertyDescriptor::Data {
                    value: method,
                    attr: method_attr,
                },
            );
        }
        prototype.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("ShadowRealm"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    let ctor = native_fn("ShadowRealm", SHADOW_REALM_CTOR);
    if let Some(function) = ctor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(shadow_realm_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
        function.object.borrow_mut().proto = realm.function_proto.clone();
    }
    shadow_realm_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: ctor.clone(),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        },
    );
    realm.globals.insert("ShadowRealm".into(), ctor);
    realm.shadow_realm_proto = Some(shadow_realm_proto);
}

// ---- ShadowRealm implementation --------------------------------------------

pub fn shadow_realm_ctor(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    _this: &Value,
    _args: Vec<Value>,
    is_construct: bool,
    new_target: Option<Value>,
) -> Result<NativeResult, InterpError> {
    if !is_construct {
        return Err(InterpError::Throw(type_error_value(
            "ShadowRealm must be called with new",
        )));
    }
    let prototype = interp.function_realm_shadow_realm_prototype(
        new_target.as_ref().unwrap_or(&Value::undefined()),
    )?;
    // Bootstrap a fresh realm via the same machinery as `$262.createRealm`.
    let (context, ctor_realm_id) = interp.create_shadow_realm()?;
    let instance = js_runtime::object::ObjectData::new_handle();
    {
        let mut object = instance.borrow_mut();
        object.class = "ShadowRealm";
        object.proto = prototype;
        object.set_shadow_realm(Some(js_runtime::object::ShadowRealmData {
            realm: context,
            ctor_realm_id,
        }));
    }
    Ok(NativeResult::Value(Value::object(instance)))
}

pub fn shadow_realm_data(this: &Value) -> Result<js_runtime::object::ShadowRealmData, InterpError> {
    crate::interp::obj_as_object(this)
        .and_then(|object| object.borrow().shadow_realm().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "ShadowRealm method called on incompatible receiver",
            ))
        })
}

/// `%WrappedFunction%` creation (ES §F.1.1): a callable whose `[[Call]]`
/// activates the wrapped target realm, converts arguments via
/// GetWrappedValue, calls the target, and wraps the result for the caller.
/// Stored as `native = WRAPPED_FUNCTION_CALL`, `wrapped_target = target`,
/// non-constructor. The caller realm is recovered at call time from the
/// wrapper's `[[Realm]]` (`function_realm`), which `invoke_native_function`
/// sets before dispatch.
pub fn wrapped_function_create(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    target: Value,
) -> Result<Value, InterpError> {
    wrapped_function_create_in(interp, modules, target, interp.current_realm_id())
}

/// Internal worker: mint a `%WrappedFunction%` around `target` whose
/// `[[Realm]]` and `%Function.prototype%` come from `realm_id`.
pub fn wrapped_function_create_in(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    target: Value,
    realm_id: js_runtime::code::RealmId,
) -> Result<Value, InterpError> {
    if !interp.is_callable_value(&target)? {
        // GetWrappedValue: non-callable object → TypeError in the CALLER realm.
        return Err(InterpError::Throw(type_error_value(
            "only callable values can be wrapped",
        )));
    }
    // Activate `realm_id` so the `%Function.prototype%` read below resolves to
    // that realm's intrinsic (arguments cross into the TARGET realm; results
    // come back into the caller realm).
    let prior = interp.current_realm_id();
    if prior != realm_id {
        interp.activate_realm_public(realm_id)?;
    }
    let mut function = JsFunction::new("", 0, 0);
    function.native = Some(id::WRAPPED_FUNCTION_CALL);
    function.object.borrow_mut().set_wrapped_target(Some(Box::new(target.clone())));
    // Wrapped functions are never constructors.
    function.is_constructor = false;
    let function_proto = interp.function_prototype();
    {
        let mut object = function.object.borrow_mut();
        object.set_function_realm(Some(realm_id));
        object.proto = function_proto.or(object.proto.clone());
    }
    // CopyNameAndLength: Get(Target, "name") then HasOwnProperty+Get of
    // "length". ANY abrupt completion during these reads (a throwing accessor,
    // a revoked proxy, a throwing getOwnPropertyDescriptor trap) collapses to a
    // TypeError minted from `realm_id` (already active) — WrappedFunctionCreate
    // step 8.
    // On any abrupt read below: restore the prior realm, then surface a
    // wrapper TypeError.
    macro_rules! wrap_read {
        () => {
            return Err({
                // A getter or proxy trap may have switched realms before
                // throwing. Create the wrapper error in its own realm.
                let error = ctor_realm_error(
                    interp, modules, realm_id, "TypeError", "CopyNameAndLength failed",
                );
                if interp.current_realm_id() != prior {
                    let _ = interp.activate_realm_public(prior);
                }
                error
            })
        };
    }
    let name = match interp.get_property_value(modules, &target, &Value::string("name"), &target) {
        Ok(value) => match value.data() {
            ValueData::String(value) => value.clone(),
            _ => js_runtime::value::JsString::from(""),
        },
        Err(InterpError::Throw(_)) => wrap_read!(),
        Err(other) => return Err(other),
    };
    // CopyNameAndLength: HasOwnProperty(Target, "length"); a non-Number
    // (or absent) length is 0; ±∞ clamps to +∞ / 0. The length property on a
    // function is always a number in practice, but a user `Object.defineProperty`
    // can replace it.
    let length_value = match interp.get_own_property(
        modules,
        &target,
        &js_runtime::object::PropertyKey::String("length".into()),
    ) {
        Ok(Some(_)) => {
            let raw = match interp.get_property_value(
                modules,
                &target,
                &Value::string("length"),
                &target,
            ) {
                Ok(raw) => raw,
                Err(InterpError::Throw(_)) => wrap_read!(),
                Err(other) => return Err(other),
            };
            match raw.data() {
                ValueData::Number(n) => {
                    if n.is_infinite() && *n > 0.0 {
                        Value::number(f64::INFINITY)
                    } else if n.is_infinite() {
                        Value::number(0.0)
                    } else {
                        Value::number(n.max(0.0))
                    }
                }
                ValueData::Integer(n) => Value::number((*n as f64).max(0.0)),
                _ => Value::number(0.0),
            }
        }
        Ok(None) => Value::number(0.0),
        Err(InterpError::Throw(_)) => wrap_read!(),
        Err(other) => return Err(other),
    };
    function.object.borrow_mut().insert_string_property(
        "name".into(),
        js_runtime::object::PropertyDescriptor::Data {
            value: Value::string(name),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    function.object.borrow_mut().insert_string_property(
        "length".into(),
        js_runtime::object::PropertyDescriptor::Data {
            value: length_value,
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    // Restore the prior realm so the caller's error/wrapper minting context
    // is preserved.
    if prior != realm_id {
        let _ = interp.activate_realm_public(prior);
    }
    Ok(Value::function(function))
}

pub fn wrapped_function_call(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let target = function
        .object
        .borrow()
        .wrapped_target()
        .map(|v| (**v).clone())
        .ok_or_else(|| InterpError::Internal("wrapped function lost its target".into()))?;
    // The realm whose TypeError surfaces is the wrapper's realm (the realm
    // that minted this WrappedFunction — the caller of evaluate/importValue).
    let wrapper_realm = function
        .object
        .borrow()
        .function_realm()
        .copied()
        .unwrap_or_else(|| interp.current_realm_id());
    // GetFunctionRealm(target) determines the target realm whose intrinsics
    // wrap arguments (ES §10.3.5: for a function, its [[Realm]]).
    let target_realm = target
        .as_function()
        .and_then(|f| f.object.borrow().function_realm().copied())
        .unwrap_or_else(|| interp.current_realm_id());
    // Convert each argument via GetWrappedValue(targetRealm, arg): callables
    // wrapped into target-realm wrappers; other objects rejected with a
    // TypeError from the wrapper's realm. Primitives pass through.
    let prior = interp.current_realm_id();
    if prior != target_realm {
        interp.activate_realm_public(target_realm)?;
    }
    let mut converted = Vec::with_capacity(args.len());
    for arg in args {
        if arg.is_object() {
            if interp.is_callable_value(&arg)? {
                converted.push(wrapped_function_create_in(
                    interp,
                    modules,
                    arg,
                    target_realm,
                )?);
            } else {
                let _ = interp.activate_realm_public(prior);
                return Err(ctor_realm_error(
                    interp,
                    modules,
                    wrapper_realm,
                    "TypeError",
                    "a non-callable object cannot cross a ShadowRealm boundary",
                ));
            }
        } else {
            converted.push(arg);
        }
    }
    // The target runs in its own realm (`invoke` activates the target's
    // function_realm); if it throws, wrap the failure in a wrapper-realm
    // TypeError.
    let result = interp.call_value(modules, target, converted, Value::undefined());
    let _ = interp.activate_realm_public(prior);
    match result {
        Ok(value) => {
            // GetWrappedValue(callerRealm, value): only primitives and
            // callables cross back; other objects → wrapper-realm TypeError.
            if !value.is_object() {
                return Ok(NativeResult::Value(value));
            }
            if interp.is_callable_value(&value)? {
                return Ok(NativeResult::Value(wrapped_function_create(
                    interp, modules, value,
                )?));
            }
            Err(ctor_realm_error(
                interp,
                modules,
                wrapper_realm,
                "TypeError",
                "a non-callable object cannot cross a ShadowRealm boundary",
            ))
        }
        Err(InterpError::Throw(_)) => Err(ctor_realm_error(
            interp,
            modules,
            wrapper_realm,
            "TypeError",
            "the wrapped function threw an exception",
        )),
        Err(other) => Err(other),
    }
}

pub fn shadow_realm_evaluate(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let data = shadow_realm_data(this)?;
    // The realm whose errors surface is the realm that CONSTRUCTED this
    // ShadowRealm: Evaluate(step 3) throws the ctor realm's TypeError for a
    // non-String source; PerformRealmEval re-mints parse SyntaxErrors and
    // abrupt completions as the ctor realm's SyntaxError/TypeError.
    let ctor_realm_id = data.ctor_realm_id;
    let shadow_realm_id = data.realm.realm.borrow().realm_id;
    // Step 3: if sourceText is not a String, throw a TypeError (in the ctor
    // realm). Unlike importValue there is NO ToString coercion.
    let source = args.into_iter().next().unwrap_or_else(Value::undefined);
    let source_text = match source.data() {
        ValueData::String(value) => value.to_string(),
        _ => {
            return Err(ctor_realm_error(
                interp,
                modules,
                ctor_realm_id,
                "TypeError",
                "sourceText must be a String",
            ))
        }
    };
    // Run the script in the shadow realm.
    let completion = match interp.run_script_in_realm(modules, shadow_realm_id, source_text) {
        Ok(value) => value,
        // A parsing failure: re-mint the shadow realm's SyntaxError message as
        // the ctor realm's SyntaxError.
        Err((InterpError::Throw(v), true)) => {
            let message =
                error_message_of(interp, modules, &v).unwrap_or_else(|| "syntax error".to_string());
            return Err(ctor_realm_error(
                interp,
                modules,
                ctor_realm_id,
                "SyntaxError",
                &message,
            ));
        }
        // An abrupt completion (including a SyntaxError thrown by nested
        // `eval`): wrap into the ctor realm's TypeError.
        Err((_, false)) => {
            return Err(ctor_realm_error(
                interp,
                modules,
                ctor_realm_id,
                "TypeError",
                "the evaluation threw an exception",
            ))
        }
        Err((InterpError::Internal(message), _)) => {
            return Err(InterpError::Internal(message));
        }
    };
    // GetWrappedValue(callerRealm, completion): primitives pass through;
    // callables are wrapped; other objects → ctor-realm TypeError.
    if !completion.is_object() {
        return Ok(NativeResult::Value(completion));
    }
    if interp.is_callable_value(&completion)? {
        let wrapped = wrapped_function_create(interp, modules, completion)?;
        return Ok(NativeResult::Value(wrapped));
    }
    // Non-primitive, non-callable result (e.g. `globalThis`) → ctor-realm
    // TypeError.
    Err(ctor_realm_error(
        interp,
        modules,
        ctor_realm_id,
        "TypeError",
        "the evaluation resolved to a non-primitive, non-callable value",
    ))
}

/// Read an error value's `message` property (a string) if present.
pub fn error_message_of(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    error: &Value,
) -> Option<String> {
    let message = interp
        .get_property_value(modules, error, &Value::string("message"), error)
        .ok()?;
    match message.data() {
        ValueData::String(value) => Some(value.to_string()),
        _ => None,
    }
}

/// Mint an error of `name` (`TypeError` / `SyntaxError` / ...) whose
/// prototype comes from `realm_id`'s intrinsics, and return it as a `Throw`.
/// Switches to `realm_id`, constructs the error against its active error
/// prototypes, then restores the prior realm.
pub fn ctor_realm_error(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    realm_id: js_runtime::code::RealmId,
    name: &str,
    message: &str,
) -> InterpError {
    let _ = modules;
    let current = interp.current_realm_id();
    if current != realm_id {
        if interp.activate_realm_public(realm_id).is_ok() {
            let error = error_ctor(&Value::undefined(), &[Value::string(message)], name);
            let _ = interp.activate_realm_public(current);
            return InterpError::Throw(error);
        }
    }
    InterpError::Throw(error_ctor(
        &Value::undefined(),
        &[Value::string(message)],
        name,
    ))
}

pub fn shadow_realm_import_value(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let data = shadow_realm_data(this)?;
    // Validation is synchronous. In particular a throwing ToString precedes
    // the check that exportName is already a String.
    let mut args = args.into_iter();
    let specifier = string_value(interp, modules, args.next().unwrap_or_else(Value::undefined))?;
    let export_name = args.next().unwrap_or_else(Value::undefined);
    if !matches!(export_name.data(), ValueData::String(_)) {
        return Err(InterpError::Throw(type_error_value(
            "ShadowRealm.importValue requires a string export name",
        )));
    }

    // The inner promise is private. PerformPromiseThen must not consult
    // user-defined Promise species or a replaced Promise.prototype.then.
    let inner = new_promise(interp);
    let handler = |id, captures| {
        let mut function = JsFunction::new("", 0, 1);
        function.native = Some(id);
        function.is_constructor = false;
        function.bound_args = captures;
        {
            let mut object = function.object.borrow_mut();
            object.set_function_realm(Some(interp.current_realm_id()));
            object.proto = interp.function_prototype();
            object.remove_string_property("prototype");
        }
        Value::function(function)
    };
    let fulfilled = handler(id::SHADOW_IMPORT_FULFILLED, vec![export_name]);
    let rejected = handler(id::SHADOW_IMPORT_REJECTED, Vec::new());
    let result = perform_promise_then_internal(
        interp,
        &Value::object(inner.clone()),
        vec![fulfilled, rejected],
    )?;
    let realm_id = data.realm.realm.borrow().realm_id;
    interp.request_shadow_import(realm_id, specifier.to_string(), inner);
    Ok(result)
}

/// ExportGetter runs as a reaction in the requesting realm. Only primitive
/// values and wrapped callables can cross the boundary.
pub fn shadow_import_fulfilled(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let Some(ValueData::String(name)) = function.bound_args.first().map(Value::data) else {
        return Err(InterpError::Internal("missing ShadowRealm export name".into()));
    };
    let missing = || InterpError::Throw(type_error_value("module export is unavailable"));
    let namespace = args.last().and_then(obj_as_object).ok_or_else(missing)?;
    let value = {
        let object = namespace.borrow();
        let cell = object.module_namespace_slot()
            .and_then(|namespace| namespace.get(name.as_str()))
            .ok_or_else(missing)?;
        cell.get().map_err(|_| missing())?
    };
    if !value.is_object() {
        return Ok(NativeResult::Value(value));
    }
    if !interp.is_callable_value(&value)? {
        return Err(InterpError::Throw(type_error_value(
            "cannot import a non-callable object from a ShadowRealm",
        )));
    }
    wrapped_function_create(interp, modules, value)
        .map(NativeResult::Value)
        .map_err(|error| match error {
            InterpError::Throw(_) => InterpError::Throw(type_error_value(
                "the exported function could not be wrapped",
            )),
            other => other,
        })
}

// ---- Atomics stubs ----------------------------------------------------------
