//! Iterator protocol/Iterator helpers/AsyncFromSync（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


/// Mint the realm's `%AsyncIteratorPrototype%` (ECMA-262 27.1.4): a fresh
/// ordinary object whose `[[Prototype]]` is `%ObjectPrototype%` and whose
/// `%Symbol.asyncIterator%` is the identity (returns `this`). This is the
/// `[[Prototype]]` of `%AsyncFromSyncIteratorPrototype%`, completing the wrapper
/// chain `wrapper → %AsyncFromSyncIteratorPrototype% → %AsyncIteratorPrototype%
/// → %ObjectPrototype%`. Cached on `realm.async_iterator_proto`. Idempotent.
pub fn install_async_iterator_prototype(realm: &mut js_runtime::Realm) {
    if realm.async_iterator_proto.is_some() {
        return;
    }
    let proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut p = proto.borrow_mut();
        p.proto = realm
            .object_proto
            .as_ref()
            .map(|h| Value::object(h.clone()));
        // %Symbol.asyncIterator% is the identity method (27.1.4.2): `this`.
        p.symbol_properties.insert(
            js_runtime::value::JsSymbol::async_iterator().id,
            PropertyDescriptor::Data {
                value: native_fn("[Symbol.asyncIterator]", id::ASYNC_ITERATOR_IDENTITY),
                attr: Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
        // %Symbol.asyncDispose% (§27.1.2.4, ES2025 explicit-resource-management).
        p.symbol_properties.insert(
            js_runtime::value::JsSymbol::async_dispose().id,
            PropertyDescriptor::Data {
                value: native_fn_with_length(
                    "[Symbol.asyncDispose]",
                    id::ASYNC_ITERATOR_ASYNC_DISPOSE,
                    0,
                ),
                attr: Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    realm.async_iterator_proto = Some(proto);
}

/// Install the async-generator intrinsic prototype chain:
///
/// `async generator instance → function.prototype → %AsyncGeneratorPrototype%
/// → %AsyncIteratorPrototype% → %ObjectPrototype%`, while async generator
/// functions themselves inherit from `%AsyncGeneratorFunctionPrototype%`.
pub fn install_async_generator_intrinsics(realm: &mut js_runtime::Realm) {
    if realm.async_generator_proto.is_some() {
        return;
    }
    install_async_iterator_prototype(realm);
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };

    let generator_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = generator_proto.borrow_mut();
        prototype.class = "AsyncGenerator";
        prototype.proto = realm
            .async_iterator_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()));
        for (name, native, length) in [
            ("next", crate::interp::native_id::ASYNC_GEN_NEXT, 1),
            ("return", crate::interp::native_id::ASYNC_GEN_RETURN, 1),
            ("throw", crate::interp::native_id::ASYNC_GEN_THROW, 1),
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
                value: Value::string("AsyncGenerator"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }

    let function_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut prototype = function_proto.borrow_mut();
        prototype.class = "Function";
        prototype.proto = realm.function_proto.clone();
        prototype.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(generator_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
        prototype.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("AsyncGeneratorFunction"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }

    let mut constructor = native_fn_with_length(
        "AsyncGeneratorFunction",
        id::ASYNC_GENERATOR_FUNCTION_CTOR,
        1,
    );
    if let Some(function) = constructor.as_function_mut() {
        function.object.borrow_mut().function_realm = Some(realm.realm_id);
        // `%AsyncGeneratorFunction%`'s `[[Prototype]]` is `%Function%` (like
        // `%AsyncFunction%`/`%GeneratorFunction%`), not `%FunctionPrototype%`.
        // The `%AsyncGeneratorFunctionPrototype%` object above keeps
        // `%FunctionPrototype%` as ITS prototype — only the ctor redirects.
        function.object.borrow_mut().proto = realm.globals.get("Function").cloned();
        function.object.borrow_mut().insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(function_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    function_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: constructor,
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    generator_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: Value::object(function_proto.clone()),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    realm.async_generator_function_proto = Some(function_proto);
    realm.async_generator_proto = Some(generator_proto);
}

// ---- %AsyncFromSyncIterator% (ECMA-262 25.1.4) -------------------------------
//
// `for await (x of syncIterable)` adapts the sync iterator into an async
// iterator via `CreateAsyncFromSyncIterator`: a wrapper object whose
// `[[Prototype]]` is `%AsyncFromSyncIteratorPrototype%` and whose
// `[[SyncIteratorRecord]]` slot holds the sync record. The prototype's
// `next`/`return`/`throw` are native methods that build the
// `AsyncFromSyncIteratorContinuation` promise, so the `for await` opcodes treat
// a wrapper exactly like a native async iterator — they call `.next()`, await
// the returned Promise, and read `done`/`value` off the resolved IteratorResult.
// The value unwrap (PromiseResolve + await) happens INSIDE the continuation, so
// no `AwaitIfAsyncFromSync` opcode is needed.

/// Mint the realm's `%AsyncFromSyncIteratorPrototype%` with the intrinsic
/// `next`/`return`/`throw` and cache it on the realm. Called once during
/// interpreter bootstrap.
pub fn install_async_from_sync_prototype(realm: &mut js_runtime::Realm) {
    use id::*;
    // %AsyncFromSyncIteratorPrototype%.[[Prototype]] is %AsyncIteratorPrototype%
    // (ECMA-262 27.1.5.2), NOT %ObjectPrototype% — mint it first so the chain
    // wrapper → %AsyncFromSyncIteratorPrototype% → %AsyncIteratorPrototype% →
    // %ObjectPrototype% is correct.
    install_async_iterator_prototype(realm);
    let proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut p = proto.borrow_mut();
        p.proto = realm
            .async_iterator_proto
            .as_ref()
            .map(|h| Value::object(h.clone()));
        let method = |id: u16| PropertyDescriptor::Data {
            value: native_fn("", id),
            attr: Attribute {
                writable: true,
                enumerable: false,
                configurable: true,
            },
        };
        p.properties
            .insert("next".to_string(), method(ASYNC_FROM_SYNC_NEXT));
        p.properties
            .insert("return".to_string(), method(ASYNC_FROM_SYNC_RETURN));
        p.properties
            .insert("throw".to_string(), method(ASYNC_FROM_SYNC_THROW));
        p.symbol_properties.insert(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Async-from-Sync Iterator"),
                attr: Attribute::read_only(),
            },
        );
    }
    realm.async_from_sync_proto = Some(proto);
}

/// Build a `%AsyncFromSyncIterator%` wrapper around `sync_record`. The wrapper
/// is an ordinary object linked to `%AsyncFromSyncIteratorPrototype%` carrying
/// the sync record in its `async_from_sync` slot; its `next`/`return`/`throw`
/// resolve through the prototype.
pub fn make_async_from_sync_iterator(
    proto: Value,
    sync_record: js_runtime::value::IteratorRecord,
) -> Value {
    let wrapper = js_runtime::object::ObjectData::new_handle();
    {
        let mut w = wrapper.borrow_mut();
        w.proto = Some(proto);
        w.async_from_sync = Some(Box::new(sync_record));
    }
    Value::object(wrapper)
}

/// Read the `[[SyncIteratorRecord]]` slot off an async-from-sync wrapper
/// (`this` of a prototype method). Throws if `this` is not such a wrapper.
pub fn async_from_sync_record(this: &Value) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    match this.data() {
        ValueData::Object(o) => o
            .borrow()
            .async_from_sync
            .as_ref()
            .map(|r| (**r).clone())
            .ok_or_else(|| InterpError::Throw(type_error_value("not an Async-from-Sync iterator"))),
        _ => Err(InterpError::Throw(type_error_value(
            "not an Async-from-Sync iterator",
        ))),
    }
}

/// Unwrap a step result from an %AsyncFromSyncIteratorPrototype% method,
/// converting an abrupt Throw into a rejected-Promise `NativeResult`
/// (ECMA-262 27.5.1.1.1 IfAbruptRejectPromise): the wrapper's methods surface
/// every sync-iterator abrupt (a `next()`/`return()`/`throw()` call throw, a
/// `done`/`value` getter throw, a non-callable lookup) as a rejected Promise —
/// never a synchronous throw. Internal (non-throw) errors still propagate.
macro_rules! afs_reject_on_throw {
    ($interp:expr, $expr:expr) => {
        match $expr {
            Ok(value) => value,
            Err(InterpError::Throw(reason)) => {
                return Ok(NativeResult::Value(promise_rejected($interp, reason)));
            }
            Err(error) => return Err(error),
        }
    };
}

/// The `F` passed to `Invoke(valueWrapperPromise, "then", « F »)` in
/// `AsyncFromSyncIteratorContinuation`: maps the awaited value `v` to
/// `CreateIterResultObject(v, done)` (ECMA-262 27.1.5.4 step 9). `done` is
/// bound as the single bound argument; the fulfilled value arrives as the call
/// argument. The value is NOT forced to undefined when done — IteratorValue is
/// always read, and the result carries the resolved value verbatim.
pub fn async_from_sync_value_fn(done: bool) -> Value {
    let mut f = JsFunction::new("AsyncFromSyncIterator value unwrap", 0, 1);
    f.native = Some(id::ASYNC_FROM_SYNC_VALUE_HANDLER);
    f.bound_args = vec![Value::boolean(done)];
    Value::function(f)
}

/// `AsyncFromSyncIteratorContinuation(result)` (ECMA-262 27.1.5.4): adapt a
/// sync iterator `result` into a Promise resolving to `{value, done}` with the
/// value awaited through `PromiseResolve`. Steps: read `done` (Get + ToBoolean);
/// read `value` via IteratorValue (ALWAYS, regardless of done); PromiseResolve
/// the value (an OBSERVABLE `constructor` lookup — the microtask-precision tests
/// count it); return `Invoke(valueWrapperPromise, "then", « F »)`. Each `?`
/// rejects the capability (IfAbruptRejectPromise) rather than throwing.
/// Best-effort IteratorClose of the wrapped sync iterator: `return` is looked
/// up and invoked (its result, and any error it raises, are discarded — the
/// pending rejection wins, §27.1.5.4's closeCompletion handling).
pub fn afs_close_sync_iterator(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    sync_iterator: &Value,
) {
    if let Ok(method) =
        interp.get_optional_method(modules, sync_iterator, Value::string("return"))
    {
        if let Some(method) = method {
            let _ = interp.call_value(modules, method, Vec::new(), sync_iterator.clone());
        }
    }
}

pub fn async_from_sync_continuation(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    result: Value,
    sync_iterator: Option<&Value>,
) -> Result<NativeResult, InterpError> {
    // Every abrupt below first CLOSES the sync iterator, then rejects —
    // AsyncFromSyncIteratorContinuation's IfAbruptRejectPromise steps all
    // perform IteratorClose first.
    macro_rules! afs_close_reject {
        ($reason:expr) => {{
            if let Some(iterator) = sync_iterator {
                afs_close_sync_iterator(interp, modules, iterator);
            }
            return Ok(NativeResult::Value(promise_rejected(interp, $reason)));
        }};
    }
    if !result.is_object() {
        afs_close_reject!(type_error_value("iterator result is not an object"));
    }
    let done_v = match interp.get_property_value(modules, &result, &Value::string("done"), &result)
    {
        Ok(value) => value,
        Err(InterpError::Throw(reason)) => afs_close_reject!(reason),
        Err(error) => return Err(error),
    };
    let done = is_truthy(&done_v);
    // IteratorValue(result) — Get(result, "value") is ALWAYS performed, even
    // when done is true (27.1.5.4 step 4); an abrupt getter closes + rejects.
    let value_wrapper = match interp.get_property_value(
        modules,
        &result,
        &Value::string("value"),
        &result,
    ) {
        Ok(value) => value,
        Err(InterpError::Throw(reason)) => afs_close_reject!(reason),
        Err(error) => return Err(error),
    };
    // PromiseResolve(%Promise%, valueWrapper) — IfAbruptCloseRejectPromise.
    let value_wrapper_promise = match promise_resolved(interp, modules, value_wrapper) {
        Ok(promise) => promise,
        Err(InterpError::Throw(reason)) => afs_close_reject!(reason),
        Err(error) => return Err(error),
    };
    // A REJECTED awaited value of a NOT-DONE iteration also closes the
    // iterator first (the for-await closeIterator handler applies to the
    // value of an iteration that is still running); with done=true the
    // rejection stands UNTOUCHED (no close — onRejected is undefined).
    let mut close_reject: Option<Value> = None;
    // The handler carries the WRAPPER (`this`) — its `async_from_sync` slot
    // restores the sync iterator as the original Value (a generator Value must
    // keep its ValueData::Generator identity for the close's `.return` call).
    if sync_iterator.is_some() && !done {
        if let Some(wrapper) = crate::interp::obj_as_object(this) {
            let mut f = JsFunction::new("AsyncFromSyncIterator close+reject", 0, 1);
            f.native = Some(id::ASYNC_FROM_SYNC_CLOSE_REJECT);
            f.bound_object = Some(wrapper.clone());
            f.object.borrow_mut().proto = interp.function_prototype();
            f.object.borrow_mut().remove_string_property("prototype");
            close_reject = Some(Value::function(f));
        }
    }
    let chained = if let Some(close_reject) = close_reject {
        match perform_promise_then_internal(
            interp,
            &value_wrapper_promise,
            vec![Value::undefined(), close_reject],
        ) {
            Ok(NativeResult::Value(chained)) => chained,
            Ok(_) => value_wrapper_promise,
            Err(error) => return Err(error),
        }
    } else {
        value_wrapper_promise
    };
    // Invoke(chained, "then", « F ») — F builds {value: v, done}.
    let f = async_from_sync_value_fn(done);
    perform_promise_then_internal(interp, &chained, vec![f])
}

/// `%AsyncFromSyncIteratorPrototype%.next ( [ value ] )` (ECMA-262 27.1.5.2.1):
/// `IteratorNext` the sync iterator (presence-aware value arg), then build the
/// continuation. Every abrupt rejects the capability (IfAbruptRejectPromise).
pub fn async_from_sync_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let record = afs_reject_on_throw!(interp, async_from_sync_record(this));
    let value_arg = args.into_iter().next();
    // IteratorNext: Call(nextMethod, iterator, « value ») when value is present,
    // else Call(nextMethod, iterator) — presence, not undefined-ness, decides.
    let next_args = match &value_arg {
        Some(v) => vec![v.clone()],
        None => Vec::new(),
    };
    let result = afs_reject_on_throw!(
        interp,
        interp.call_value(
            modules,
            record.next_method.clone(),
            next_args,
            record.iterator.clone()
        )
    );
    // IteratorNext step 3: non-object result throws TypeError → IfAbruptRejectPromise.
    if !result.is_object() {
        return Ok(NativeResult::Value(promise_rejected(
            interp,
            type_error_value("iterator result is not an object"),
        )));
    }
    async_from_sync_continuation(interp, modules, this, result, Some(&record.iterator))
}

/// `%AsyncFromSyncIteratorPrototype%.return ( [ value ] )` (ECMA-262
/// 27.1.5.2.2): `GetMethod(iterator, "return")`; if absent, resolve to
/// `{value: suppliedValue, done: true}`; else call it (presence-aware) and build
/// the continuation. Every abrupt rejects the capability.
pub fn async_from_sync_return(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let record = afs_reject_on_throw!(interp, async_from_sync_record(this));
    let value_arg = args.into_iter().next();
    let return_method = afs_reject_on_throw!(
        interp,
        interp.get_optional_method(modules, &record.iterator, Value::string("return"))
    );
    let Some(return_method) = return_method else {
        // No sync `return` → resolve to {value: suppliedValue, done: true}
        // (27.1.5.2.2 step 8). suppliedValue is the arg, or undefined if absent.
        let v = value_arg.unwrap_or_else(Value::undefined);
        let p = promise_resolved(interp, modules, crate::interp::iter_result(v, true))?;
        return Ok(NativeResult::Value(p));
    };
    // Call return with « value » when value is present, else with no args
    // (27.1.5.2.2 step 9-10) — presence, not undefined-ness, decides.
    let call_args = match &value_arg {
        Some(v) => vec![v.clone()],
        None => Vec::new(),
    };
    let result = afs_reject_on_throw!(
        interp,
        interp.call_value(modules, return_method, call_args, record.iterator.clone())
    );
    if !result.is_object() {
        return Ok(NativeResult::Value(promise_rejected(
            interp,
            type_error_value("iterator result is not an object"),
        )));
    }
    async_from_sync_continuation(interp, modules, this, result, Some(&record.iterator))
}

/// `%AsyncFromSyncIteratorPrototype%.throw ( [ value ] )` (ECMA-262
/// 27.1.5.2.3): `GetMethod(iterator, "throw")`; if absent, close the sync
/// iterator with a NORMAL completion (cleanup) and then reject with a fresh
/// TypeError — the input value is NOT the rejection (step 8). Else call it
/// (presence-aware) and build the continuation. Every abrupt rejects the
/// capability.
pub fn async_from_sync_throw(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: Vec<Value>,
) -> Result<NativeResult, InterpError> {
    let record = afs_reject_on_throw!(interp, async_from_sync_record(this));
    let value_arg = args.into_iter().next();
    let throw_method = afs_reject_on_throw!(
        interp,
        interp.get_optional_method(modules, &record.iterator, Value::string("throw"))
    );
    let Some(throw_method) = throw_method else {
        // No sync `throw`: close the sync iterator with a NormalCompletion
        // (27.1.5.2.3 step 8c — cleanup; an abrupt from the `return` getter/call
        // rejects here), then reject with a newly created TypeError. The input
        // value is deliberately NOT the rejection (step 8g).
        afs_reject_on_throw!(interp, interp.close_sync_iterator_normal(modules, record));
        return Ok(NativeResult::Value(promise_rejected(
            interp,
            type_error_value("iterator does not have a 'throw' method"),
        )));
    };
    let call_args = match &value_arg {
        Some(v) => vec![v.clone()],
        None => Vec::new(),
    };
    let result = afs_reject_on_throw!(
        interp,
        interp.call_value(modules, throw_method, call_args, record.iterator.clone())
    );
    if !result.is_object() {
        return Ok(NativeResult::Value(promise_rejected(
            interp,
            type_error_value("iterator result is not an object"),
        )));
    }
    async_from_sync_continuation(interp, modules, this, result, Some(&record.iterator))
}

pub fn array_proto_iterator(
    interp: &Interpreter,
    this: &Value,
    kind: CollectionIteratorKind,
) -> Result<NativeResult, InterpError> {
    let source = interp.to_object(this)?;
    Ok(NativeResult::Value(make_collection_iterator(
        IteratorSource::Indexed(source),
        kind,
        interp.array_iterator_prototype(),
        "Array Iterator",
    )))
}

/// `%StringPrototype%[Symbol.iterator]`: RequireObjectCoercible followed by
/// ToString, then a fresh code-point iterator.
pub fn string_proto_iterator(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    if this.is_nullish() {
        return Err(InterpError::Throw(type_error_value(
            "String iterator receiver is null or undefined",
        )));
    }
    let primitive =
        interp.to_primitive(module, this.clone(), crate::interp::ToPrimitiveHint::String)?;
    let string = match primitive.data() {
        ValueData::String(string) => string.clone(),
        _ => JsString::new(crate::interp::to_string_of_primitive(&primitive)?),
    };
    Ok(NativeResult::Value(make_collection_iterator(
        IteratorSource::String(string),
        CollectionIteratorKind::Value,
        interp.string_iterator_prototype(),
        "String Iterator",
    )))
}

pub fn index_iterator_next(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let iterator = crate::interp::obj_as_object(this)
        .cloned()
        .ok_or_else(|| InterpError::Throw(type_error_value("invalid iterator receiver")))?;
    let (source, index, kind) = {
        let data = iterator.borrow();
        let state = data
            .iterator
            .as_ref()
            .ok_or_else(|| InterpError::Throw(type_error_value("invalid iterator receiver")))?;
        (state.source.clone(), state.next_index, state.kind)
    };
    let Some(source) = source else {
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    };

    let next = match source {
        IteratorSource::Indexed(source) => {
            if crate::interp::obj_as_object(&source)
                .and_then(|object| object.borrow().typed_array.clone())
                .is_some_and(|view| view.current_length().is_none())
            {
                return Err(InterpError::Throw(type_error_value(
                    "TypedArray iterator source is out of bounds",
                )));
            }
            let length =
                interp.get_property_value(module, &source, &Value::string("length"), &source)?;
            let length = interp.to_length_value(module, length)?;
            if index >= length {
                None
            } else {
                iterator.borrow_mut().iterator.as_mut().unwrap().next_index += 1;
                let key = if index <= i32::MAX as usize {
                    Value::integer(index as i32)
                } else {
                    Value::number(index as f64)
                };
                let value = match kind {
                    CollectionIteratorKind::Key => key.clone(),
                    CollectionIteratorKind::Value | CollectionIteratorKind::KeyValue => interp
                        .get_property_value(
                            module,
                            &source,
                            &Value::string(index.to_string()),
                            &source,
                        )?,
                };
                Some(match kind {
                    CollectionIteratorKind::Key | CollectionIteratorKind::Value => value,
                    CollectionIteratorKind::KeyValue => {
                        make_array(vec![key, value], interp.array_prototype())
                    }
                })
            }
        }
        IteratorSource::String(string) => {
            let units = string.code_units();
            if index >= units.len() {
                None
            } else {
                let width = if (0xd800..=0xdbff).contains(&units[index])
                    && units
                        .get(index + 1)
                        .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit))
                {
                    2
                } else {
                    1
                };
                iterator.borrow_mut().iterator.as_mut().unwrap().next_index += width;
                Some(Value::string(JsString::from_code_units(
                    units[index..index + width].to_vec(),
                )))
            }
        }
        IteratorSource::Map(collection) => {
            let data = collection.borrow();
            let Some(CollectionData::Map(entries)) = data.collection.as_ref() else {
                return Err(InterpError::Throw(type_error_value(
                    "iterator source is not a Map",
                )));
            };
            let mut cursor = index;
            let mut found = None;
            while cursor < entries.len() {
                let entry = entries[cursor].clone();
                cursor += 1;
                if let Some((key, value)) = entry {
                    found = Some(match kind {
                        CollectionIteratorKind::Key => key,
                        CollectionIteratorKind::Value => value,
                        CollectionIteratorKind::KeyValue => {
                            make_array(vec![key, value], interp.array_prototype())
                        }
                    });
                    break;
                }
            }
            iterator.borrow_mut().iterator.as_mut().unwrap().next_index = cursor;
            found
        }
        IteratorSource::Set(collection) => {
            let data = collection.borrow();
            let Some(CollectionData::Set(entries)) = data.collection.as_ref() else {
                return Err(InterpError::Throw(type_error_value(
                    "iterator source is not a Set",
                )));
            };
            let mut cursor = index;
            let mut found = None;
            while cursor < entries.len() {
                let entry = entries[cursor].clone();
                cursor += 1;
                if let Some(value) = entry {
                    found = Some(match kind {
                        CollectionIteratorKind::Key | CollectionIteratorKind::Value => value,
                        CollectionIteratorKind::KeyValue => {
                            make_array(vec![value.clone(), value], interp.array_prototype())
                        }
                    });
                    break;
                }
            }
            iterator.borrow_mut().iterator.as_mut().unwrap().next_index = cursor;
            found
        }
    };
    if let Some(value) = next {
        Ok(NativeResult::Value(crate::interp::iter_result(
            value, false,
        )))
    } else {
        iterator.borrow_mut().iterator.as_mut().unwrap().source = None;
        Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )))
    }
}

pub fn iterator_prototype_setter(
    interp: &mut Interpreter,
    this: &Value,
    args: &[Value],
    native: u16,
) -> Result<NativeResult, InterpError> {
    let receiver = obj_as_object(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "Iterator prototype accessor receiver is not an object",
        ))
    })?;
    let home = interp
        .iterator_prototype_handle()
        .ok_or_else(|| InterpError::Internal("Iterator prototype is not initialized".into()))?;
    if Gc::ptr_eq(&receiver, &home) {
        return Err(InterpError::Throw(type_error_value(
            "Iterator prototype intrinsic property is read-only",
        )));
    }
    let value = args.first().cloned().unwrap_or_else(Value::undefined);
    let mut data = receiver.borrow_mut();
    let descriptor = PropertyDescriptor::Data {
        value,
        attr: Attribute {
            writable: true,
            enumerable: true,
            configurable: true,
        },
    };
    if native == id::ITERATOR_PROTO_CONSTRUCTOR_SET {
        if data.non_extensible && !data.properties.contains_key("constructor") {
            return Err(InterpError::Throw(type_error_value(
                "Iterator prototype accessor receiver is not extensible",
            )));
        }
        data.insert_string_property("constructor".into(), descriptor);
    } else {
        let symbol = js_runtime::value::JsSymbol::to_string_tag().id;
        if data.non_extensible && !data.symbol_properties.contains_key(&symbol) {
            return Err(InterpError::Throw(type_error_value(
                "Iterator prototype accessor receiver is not extensible",
            )));
        }
        data.insert_symbol_property(symbol, descriptor);
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn iterator_prototype_dispose(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let method = interp.get_property_value(modules, this, &Value::string("return"), this)?;
    if !matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        if !interp.is_callable_value(&method)? {
            return Err(InterpError::Throw(type_error_value(
                "iterator return method is not callable",
            )));
        }
        interp.call_value(modules, method, Vec::new(), this.clone())?;
    }
    Ok(NativeResult::Value(Value::undefined()))
}

pub fn close_iterator_preserving_throw(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    iterator: Value,
) {
    let Ok(method) =
        interp.get_property_value(modules, &iterator, &Value::string("return"), &iterator)
    else {
        return;
    };
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        return;
    }
    if interp.is_callable_value(&method).ok() != Some(true) {
        return;
    }
    let _ = interp.call_value(modules, method, Vec::new(), iterator);
}

#[derive(Clone)]
pub struct DirectIterator {
    iterator: Value,
    next_method: Value,
    done: bool,
}

pub fn direct_iterator(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: &Value,
) -> Result<DirectIterator, InterpError> {
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator helper receiver is not an object",
        )));
    }
    let next_method = interp.get_property_value(modules, value, &Value::string("next"), value)?;
    Ok(DirectIterator {
        iterator: value.clone(),
        next_method,
        done: false,
    })
}

pub fn direct_iterator_step_value(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    record: &mut DirectIterator,
) -> Result<Option<Value>, InterpError> {
    if record.done {
        return Ok(None);
    }
    if !interp.is_callable_value(&record.next_method)? {
        record.done = true;
        return Err(InterpError::Throw(type_error_value(
            "iterator.next is not callable",
        )));
    }
    let result = interp.call_value(
        modules,
        record.next_method.clone(),
        Vec::new(),
        record.iterator.clone(),
    )?;
    if !result.is_object() {
        record.done = true;
        return Err(InterpError::Throw(type_error_value(
            "iterator result is not an object",
        )));
    }
    let done = interp.get_property_value(modules, &result, &Value::string("done"), &result)?;
    if is_truthy(&done) {
        record.done = true;
        return Ok(None);
    }
    interp
        .get_property_value(modules, &result, &Value::string("value"), &result)
        .map(Some)
}

pub fn iterator_record_step_value(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    record: &mut js_runtime::value::IteratorRecord,
) -> Result<Option<Value>, InterpError> {
    if record.done {
        return Ok(None);
    }
    if !interp.is_callable_value(&record.next_method)? {
        record.done = true;
        return Err(InterpError::Throw(type_error_value(
            "iterator.next is not callable",
        )));
    }
    let result = interp.call_value(
        modules,
        record.next_method.clone(),
        Vec::new(),
        record.iterator.clone(),
    )?;
    if !result.is_object() {
        record.done = true;
        return Err(InterpError::Throw(type_error_value(
            "iterator result is not an object",
        )));
    }
    let done = interp.get_property_value(modules, &result, &Value::string("done"), &result)?;
    if is_truthy(&done) {
        record.done = true;
        return Ok(None);
    }
    interp
        .get_property_value(modules, &result, &Value::string("value"), &result)
        .map(Some)
}

pub fn flat_map_inner_record(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    mapped: Value,
) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    if !mapped.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.flatMap mapper result is not an object",
        )));
    }
    let method = interp.get_property_value(
        modules,
        &mapped,
        &Value::symbol(js_runtime::value::JsSymbol::iterator()),
        &mapped,
    )?;
    let iterator = if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        mapped
    } else {
        if !interp.is_callable_value(&method)? {
            return Err(InterpError::Throw(type_error_value(
                "flatMap iterator method is not callable",
            )));
        }
        let iterator = interp.call_value(modules, method, Vec::new(), mapped)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "flatMap iterator method returned a non-object",
            )));
        }
        iterator
    };
    let next_method =
        interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
    Ok(js_runtime::value::IteratorRecord {
        iterator,
        next_method,
        done: false,
        async_from_sync: false,
    })
}

pub fn close_direct_iterator_normal(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    record: &mut DirectIterator,
) -> Result<(), InterpError> {
    if record.done {
        return Ok(());
    }
    record.done = true;
    let method = interp.get_property_value(
        modules,
        &record.iterator,
        &Value::string("return"),
        &record.iterator,
    )?;
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        return Ok(());
    }
    if !interp.is_callable_value(&method)? {
        return Err(InterpError::Throw(type_error_value(
            "iterator return method is not callable",
        )));
    }
    let result = interp.call_value(modules, method, Vec::new(), record.iterator.clone())?;
    if !result.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "iterator return result is not an object",
        )));
    }
    Ok(())
}

pub fn close_direct_iterator_preserving_throw(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    record: &mut DirectIterator,
) {
    if record.done {
        return;
    }
    record.done = true;
    close_iterator_preserving_throw(interp, modules, record.iterator.clone());
}

pub fn iterator_prototype_map(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.map receiver is not an object",
        )));
    }
    let mapper = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&mapper)? {
        let original = type_error_value("Iterator.prototype.map mapper is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    // GetIteratorDirect: capture `next` exactly once, without validating
    // callability until IteratorNext is actually performed.
    let next_method = interp.get_property_value(modules, this, &Value::string("next"), this)?;
    let proto = interp.iterator_helper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator helper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator Helper";
        data.proto = Some(proto);
        data.iterator_helper = Some(IteratorHelperData {
            iterated: Some(js_runtime::value::IteratorRecord {
                iterator: this.clone(),
                next_method,
                done: false,
                async_from_sync: false,
            }),
            state: IteratorHelperState::SuspendedStart,
            kind: IteratorHelperKind::Map { mapper, counter: 0 },
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

pub fn make_iterator_helper(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    iterator: Value,
    kind: IteratorHelperKind,
) -> Result<NativeResult, InterpError> {
    let next_method =
        interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
    let proto = interp.iterator_helper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator helper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator Helper";
        data.proto = Some(proto);
        data.iterator_helper = Some(IteratorHelperData {
            iterated: Some(js_runtime::value::IteratorRecord {
                iterator,
                next_method,
                done: false,
                async_from_sync: false,
            }),
            state: IteratorHelperState::SuspendedStart,
            kind,
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

pub fn iterator_prototype_filter(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.filter receiver is not an object",
        )));
    }
    let predicate = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&predicate)? {
        let original = type_error_value("Iterator.prototype.filter predicate is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    make_iterator_helper(
        interp,
        modules,
        this.clone(),
        IteratorHelperKind::Filter {
            predicate,
            counter: 0,
        },
    )
}

pub fn iterator_prototype_flat_map(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.flatMap receiver is not an object",
        )));
    }
    let mapper = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&mapper)? {
        let original = type_error_value("Iterator.prototype.flatMap mapper is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    make_iterator_helper(
        interp,
        modules,
        this.clone(),
        IteratorHelperKind::FlatMap {
            mapper,
            counter: 0,
            inner: None,
        },
    )
}

pub fn iterator_from(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let source = args.first().cloned().unwrap_or_else(Value::undefined);
    let source = match source.data() {
        // Keep the primitive receiver through observable [[Get]]/Call. The
        // property walk boxes only for lookup, so a String.prototype accessor
        // still receives the original primitive as `this`.
        ValueData::String(_) => source,
        _ if source.is_object() => source,
        _ => {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.from input is not an object or string",
            )))
        }
    };
    let iterator_method = interp.get_property_value(
        modules,
        &source,
        &Value::symbol(js_runtime::value::JsSymbol::iterator()),
        &source,
    )?;
    let iterator = if matches!(
        iterator_method.data(),
        ValueData::Undefined | ValueData::Null
    ) {
        source
    } else {
        if !interp.is_callable_value(&iterator_method)? {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.from iterator method is not callable",
            )));
        }
        let iterator = interp.call_value(modules, iterator_method, Vec::new(), source)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.from iterator method returned a non-object",
            )));
        }
        iterator
    };
    let next_method =
        interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
    let iterator_proto = interp
        .iterator_prototype_handle()
        .ok_or_else(|| InterpError::Internal("Iterator prototype is not initialized".into()))?;
    if object_inherits_from(&iterator, &iterator_proto) {
        return Ok(NativeResult::Value(iterator));
    }
    let proto = interp.iterator_wrapper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator wrapper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator";
        data.proto = Some(proto);
        data.wrapped_iterator = Some(WrappedIteratorData {
            iterator,
            next_method,
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

pub fn iterator_concat(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let mut iterables = Vec::with_capacity(args.len());
    for item in args {
        if !item.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.concat item is not an object",
            )));
        }
        let method = interp.get_property_value(
            modules,
            item,
            &Value::symbol(js_runtime::value::JsSymbol::iterator()),
            item,
        )?;
        if matches!(method.data(), ValueData::Undefined | ValueData::Null)
            || !interp.is_callable_value(&method)?
        {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.concat item is not iterable",
            )));
        }
        iterables.push((item.clone(), method));
    }
    let proto = interp.iterator_helper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator helper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator Helper";
        data.proto = Some(proto);
        data.iterator_helper = Some(IteratorHelperData {
            iterated: None,
            state: IteratorHelperState::SuspendedStart,
            kind: IteratorHelperKind::Concat {
                iterables,
                index: 0,
                inner: None,
            },
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

pub fn iterator_zip_options(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    options: Value,
) -> Result<(IteratorZipMode, Option<Value>), InterpError> {
    if !options.is_undefined() && !options.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.zip options must be an object",
        )));
    }
    if options.is_undefined() {
        return Ok((IteratorZipMode::Shortest, None));
    }
    let mode = interp.get_property_value(modules, &options, &Value::string("mode"), &options)?;
    let mode = match mode.data() {
        ValueData::Undefined => IteratorZipMode::Shortest,
        ValueData::String(value) if value.as_str() == "shortest" => IteratorZipMode::Shortest,
        ValueData::String(value) if value.as_str() == "longest" => IteratorZipMode::Longest,
        ValueData::String(value) if value.as_str() == "strict" => IteratorZipMode::Strict,
        _ => {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.zip mode is invalid",
            )))
        }
    };
    let padding = if mode == IteratorZipMode::Longest {
        let value =
            interp.get_property_value(modules, &options, &Value::string("padding"), &options)?;
        if !value.is_undefined() && !value.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.zip padding must be an object",
            )));
        }
        (!value.is_undefined()).then_some(value)
    } else {
        None
    };
    Ok((mode, padding))
}

pub fn get_iterator_from_method(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
    method: Value,
) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    if !interp.is_callable_value(&method)? {
        return Err(InterpError::Throw(type_error_value(
            "iterator method is not callable",
        )));
    }
    let iterator = interp.call_value(modules, method, Vec::new(), value)?;
    if !iterator.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "iterator method returned a non-object",
        )));
    }
    let next_method =
        interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
    Ok(js_runtime::value::IteratorRecord {
        iterator,
        next_method,
        done: false,
        async_from_sync: false,
    })
}

pub fn get_sync_iterator(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    let method = interp.get_property_value(
        modules,
        &value,
        &Value::symbol(js_runtime::value::JsSymbol::iterator()),
        &value,
    )?;
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        return Err(InterpError::Throw(type_error_value(
            "value is not iterable",
        )));
    }
    get_iterator_from_method(interp, modules, value, method)
}

pub fn get_iterator_flattenable(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    value: Value,
) -> Result<js_runtime::value::IteratorRecord, InterpError> {
    if !value.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "joint iteration input must be an object",
        )));
    }
    let method = interp.get_property_value(
        modules,
        &value,
        &Value::symbol(js_runtime::value::JsSymbol::iterator()),
        &value,
    )?;
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        let next_method =
            interp.get_property_value(modules, &value, &Value::string("next"), &value)?;
        return Ok(js_runtime::value::IteratorRecord {
            iterator: value,
            next_method,
            done: false,
            async_from_sync: false,
        });
    }
    get_iterator_from_method(interp, modules, value, method)
}

pub fn close_iterator_records_preserving_throw(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    records: &mut [js_runtime::value::IteratorRecord],
) {
    for record in records.iter_mut().rev() {
        if !record.done {
            record.done = true;
            close_iterator_preserving_throw(interp, modules, record.iterator.clone());
        }
    }
}

pub fn close_iterator_records_normal(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    records: &mut [js_runtime::value::IteratorRecord],
) -> Result<(), InterpError> {
    let mut first_error = None;
    for record in records.iter_mut().rev() {
        if record.done {
            continue;
        }
        record.done = true;
        if first_error.is_some() {
            close_iterator_preserving_throw(interp, modules, record.iterator.clone());
            continue;
        }
        let mut direct = DirectIterator {
            iterator: record.iterator.clone(),
            next_method: record.next_method.clone(),
            done: false,
        };
        if let Err(error) = close_direct_iterator_normal(interp, modules, &mut direct) {
            first_error = Some(error);
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub fn collect_zip_records(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    iterables: Value,
) -> Result<Vec<js_runtime::value::IteratorRecord>, InterpError> {
    let mut input = get_sync_iterator(interp, modules, iterables)?;
    let mut records = Vec::new();
    loop {
        let value = match iterator_record_step_value(interp, modules, &mut input) {
            Ok(Some(value)) => value,
            Ok(None) => return Ok(records),
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                return Err(error);
            }
        };
        match get_iterator_flattenable(interp, modules, value) {
            Ok(record) => records.push(record),
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                close_iterator_preserving_throw(interp, modules, input.iterator);
                return Err(error);
            }
        }
    }
}

pub fn collect_zip_keyed_records(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    iterables: Value,
) -> Result<(Vec<js_runtime::value::IteratorRecord>, Vec<PropertyKey>), InterpError> {
    let mut records = Vec::new();
    let mut keys = Vec::new();
    let all_keys = interp.own_property_keys(modules, &iterables)?;
    for key in all_keys {
        let descriptor = match interp.get_own_property(modules, &iterables, &key) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                return Err(error);
            }
        };
        if !descriptor.is_some_and(|descriptor| descriptor.enumerable()) {
            continue;
        }
        let value =
            match interp.get_property_value(modules, &iterables, &key.to_value(), &iterables) {
                Ok(value) => value,
                Err(error) => {
                    close_iterator_records_preserving_throw(interp, modules, &mut records);
                    return Err(error);
                }
            };
        if value.is_undefined() {
            continue;
        }
        match get_iterator_flattenable(interp, modules, value) {
            Ok(record) => {
                keys.push(key);
                records.push(record);
            }
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                return Err(error);
            }
        }
    }
    Ok((records, keys))
}

pub fn zip_padding_from_iterator(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    padding: Value,
    count: usize,
    records: &mut [js_runtime::value::IteratorRecord],
) -> Result<Vec<Value>, InterpError> {
    let mut padding_iter = match get_sync_iterator(interp, modules, padding) {
        Ok(record) => record,
        Err(error) => {
            close_iterator_records_preserving_throw(interp, modules, records);
            return Err(error);
        }
    };
    let mut values = Vec::with_capacity(count);
    for _ in 0..count {
        if padding_iter.done {
            values.push(Value::undefined());
            continue;
        }
        match iterator_record_step_value(interp, modules, &mut padding_iter) {
            Ok(Some(value)) => values.push(value),
            Ok(None) => values.push(Value::undefined()),
            Err(error) => {
                close_iterator_records_preserving_throw(interp, modules, records);
                return Err(error);
            }
        }
    }
    if !padding_iter.done {
        let mut direct = DirectIterator {
            iterator: padding_iter.iterator,
            next_method: padding_iter.next_method,
            done: false,
        };
        if let Err(error) = close_direct_iterator_normal(interp, modules, &mut direct) {
            close_iterator_records_preserving_throw(interp, modules, records);
            return Err(error);
        }
    }
    Ok(values)
}

pub fn iterator_zip(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    args: &[Value],
    keyed: bool,
) -> Result<NativeResult, InterpError> {
    let iterables = args.first().cloned().unwrap_or_else(Value::undefined);
    if !iterables.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.zip input must be an object",
        )));
    }
    let options = args.get(1).cloned().unwrap_or_else(Value::undefined);
    let (mode, padding_option) = iterator_zip_options(interp, modules, options)?;
    let (mut records, keys) = if keyed {
        let (records, keys) = collect_zip_keyed_records(interp, modules, iterables)?;
        (records, Some(keys))
    } else {
        (collect_zip_records(interp, modules, iterables)?, None)
    };
    let padding = if mode != IteratorZipMode::Longest {
        Vec::new()
    } else if let Some(option) = padding_option {
        if let Some(keys) = &keys {
            let mut values = Vec::with_capacity(keys.len());
            for key in keys {
                match interp.get_property_value(modules, &option, &key.to_value(), &option) {
                    Ok(value) => values.push(value),
                    Err(error) => {
                        close_iterator_records_preserving_throw(interp, modules, &mut records);
                        return Err(error);
                    }
                }
            }
            values
        } else {
            zip_padding_from_iterator(interp, modules, option, records.len(), &mut records)?
        }
    } else {
        vec![Value::undefined(); records.len()]
    };
    let proto = interp.iterator_helper_prototype().ok_or_else(|| {
        InterpError::Internal("Iterator helper prototype is not initialized".into())
    })?;
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "Iterator Helper";
        data.proto = Some(proto);
        data.iterator_helper = Some(IteratorHelperData {
            iterated: None,
            state: IteratorHelperState::SuspendedStart,
            kind: IteratorHelperKind::Zip {
                records,
                mode,
                padding,
                keys,
            },
        });
    }
    Ok(NativeResult::Value(Value::object(object)))
}

pub fn wrapped_iterator(this: &Value) -> Result<WrappedIteratorData, InterpError> {
    obj_as_object(this)
        .and_then(|object| object.borrow().wrapped_iterator.clone())
        .ok_or_else(|| {
            InterpError::Throw(type_error_value(
                "Iterator wrapper receiver has no [[Iterated]] slot",
            ))
        })
}

pub fn iterator_wrapper_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let wrapped = wrapped_iterator(this)?;
    if !interp.is_callable_value(&wrapped.next_method)? {
        return Err(InterpError::Throw(type_error_value(
            "iterator.next is not callable",
        )));
    }
    let result = interp.call_value(modules, wrapped.next_method, Vec::new(), wrapped.iterator)?;
    if !result.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "iterator result is not an object",
        )));
    }
    Ok(NativeResult::Value(result))
}

pub fn iterator_wrapper_return(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let wrapped = wrapped_iterator(this)?;
    let method = interp.get_property_value(
        modules,
        &wrapped.iterator,
        &Value::string("return"),
        &wrapped.iterator,
    )?;
    if matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    if !interp.is_callable_value(&method)? {
        return Err(InterpError::Throw(type_error_value(
            "iterator return method is not callable",
        )));
    }
    let result = interp.call_value(modules, method, Vec::new(), wrapped.iterator)?;
    if !result.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "iterator return result is not an object",
        )));
    }
    Ok(NativeResult::Value(result))
}

pub fn iterator_prototype_limit(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    take: bool,
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator helper receiver is not an object",
        )));
    }
    let raw_limit = args.first().cloned().unwrap_or_else(Value::undefined);
    let converted = (|| -> Result<f64, InterpError> {
        let primitive =
            interp.to_primitive(modules, raw_limit, crate::interp::ToPrimitiveHint::Number)?;
        let number = crate::interp::to_number_of_primitive(&primitive)?;
        let number = match number.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        if number.is_nan() {
            return Err(InterpError::Throw(range_error_value(
                "Iterator helper limit must be a non-negative number",
            )));
        }
        let integer = if number == 0.0 { 0.0 } else { number.trunc() };
        if integer < 0.0 {
            return Err(InterpError::Throw(range_error_value(
                "Iterator helper limit must be a non-negative number",
            )));
        }
        Ok(integer)
    })();
    let limit = match converted {
        Ok(limit) => limit,
        Err(error) => {
            close_iterator_preserving_throw(interp, modules, this.clone());
            return Err(error);
        }
    };
    make_iterator_helper(
        interp,
        modules,
        this.clone(),
        if take {
            IteratorHelperKind::Take { remaining: limit }
        } else {
            IteratorHelperKind::Drop { remaining: limit }
        },
    )
}

#[derive(Clone, Copy)]
pub enum TerminalKind {
    Every,
    Some,
    Find,
    ForEach,
}

pub fn iterator_prototype_terminal(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
    kind: TerminalKind,
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator helper receiver is not an object",
        )));
    }
    let callback = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&callback)? {
        let original = type_error_value("Iterator helper callback is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    let mut record = direct_iterator(interp, modules, this)?;
    let mut counter = 0_u64;
    loop {
        let value = match direct_iterator_step_value(interp, modules, &mut record) {
            Ok(Some(value)) => value,
            Ok(None) => {
                let result = match kind {
                    TerminalKind::Every => Value::boolean(true),
                    TerminalKind::Some => Value::boolean(false),
                    TerminalKind::Find | TerminalKind::ForEach => Value::undefined(),
                };
                return Ok(NativeResult::Value(result));
            }
            Err(error) => return Err(error),
        };
        let selected = match interp.call_value(
            modules,
            callback.clone(),
            vec![value.clone(), Value::number(counter as f64)],
            Value::undefined(),
        ) {
            Ok(result) => result,
            Err(error) => {
                close_direct_iterator_preserving_throw(interp, modules, &mut record);
                return Err(error);
            }
        };
        counter = counter.checked_add(1).ok_or_else(|| {
            InterpError::Throw(range_error_value("Iterator helper counter overflowed"))
        })?;
        let truthy = is_truthy(&selected);
        let early = match kind {
            TerminalKind::Every if !truthy => Some(Value::boolean(false)),
            TerminalKind::Some if truthy => Some(Value::boolean(true)),
            TerminalKind::Find if truthy => Some(value),
            TerminalKind::ForEach
            | TerminalKind::Every
            | TerminalKind::Some
            | TerminalKind::Find => None,
        };
        if let Some(result) = early {
            close_direct_iterator_normal(interp, modules, &mut record)?;
            return Ok(NativeResult::Value(result));
        }
    }
}

pub fn iterator_prototype_to_array(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let mut record = direct_iterator(interp, modules, this)?;
    let mut values = Vec::new();
    loop {
        match direct_iterator_step_value(interp, modules, &mut record) {
            Ok(Some(value)) => values.push(value),
            Ok(None) => {
                return Ok(NativeResult::Value(make_array(
                    values,
                    interp.array_prototype(),
                )))
            }
            Err(error) => return Err(error),
        }
    }
}

pub fn iterator_prototype_reduce(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    if !this.is_object() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator.prototype.reduce receiver is not an object",
        )));
    }
    let reducer = args.first().cloned().unwrap_or_else(Value::undefined);
    if !interp.is_callable_value(&reducer)? {
        let original = type_error_value("Iterator.prototype.reduce reducer is not callable");
        close_iterator_preserving_throw(interp, modules, this.clone());
        return Err(InterpError::Throw(original));
    }
    let mut record = direct_iterator(interp, modules, this)?;
    let has_initial = args.len() > 1;
    let mut accumulator = if has_initial {
        args[1].clone()
    } else {
        match direct_iterator_step_value(interp, modules, &mut record)? {
            Some(value) => value,
            None => {
                return Err(InterpError::Throw(type_error_value(
                    "Reduce of empty iterator with no initial value",
                )))
            }
        }
    };
    let mut counter = if has_initial { 0_u64 } else { 1_u64 };
    loop {
        let value = match direct_iterator_step_value(interp, modules, &mut record) {
            Ok(Some(value)) => value,
            Ok(None) => return Ok(NativeResult::Value(accumulator)),
            Err(error) => return Err(error),
        };
        accumulator = match interp.call_value(
            modules,
            reducer.clone(),
            vec![accumulator, value, Value::number(counter as f64)],
            Value::undefined(),
        ) {
            Ok(value) => value,
            Err(error) => {
                close_direct_iterator_preserving_throw(interp, modules, &mut record);
                return Err(error);
            }
        };
        counter = counter.checked_add(1).ok_or_else(|| {
            InterpError::Throw(range_error_value("Iterator helper counter overflowed"))
        })?;
    }
}

pub fn iterator_helper_handle(this: &Value) -> Result<JsObject, InterpError> {
    let object = obj_as_object(this).cloned().ok_or_else(|| {
        InterpError::Throw(type_error_value(
            "Iterator Helper receiver is not an object",
        ))
    })?;
    if object.borrow().iterator_helper.is_none() {
        return Err(InterpError::Throw(type_error_value(
            "Iterator Helper receiver has no helper state",
        )));
    }
    Ok(object)
}

pub fn finish_iterator_helper(object: &JsObject) {
    if let Some(helper) = object.borrow_mut().iterator_helper.as_mut() {
        helper.state = IteratorHelperState::Completed;
        if let Some(iterated) = helper.iterated.as_mut() {
            iterated.done = true;
        }
    }
}

pub fn iterator_concat_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    object: &JsObject,
) -> Result<NativeResult, InterpError> {
    loop {
        let (inner, next_item) = {
            let data = object.borrow();
            let IteratorHelperKind::Concat {
                iterables,
                index,
                inner,
            } = &data.iterator_helper.as_ref().unwrap().kind
            else {
                unreachable!()
            };
            (inner.clone(), iterables.get(*index).cloned())
        };
        if let Some(mut inner) = inner {
            match iterator_record_step_value(interp, modules, &mut inner)? {
                Some(value) => {
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Concat { inner: slot, .. } = &mut helper.kind {
                        *slot = Some(inner);
                    }
                    helper.state = IteratorHelperState::SuspendedYield;
                    return Ok(NativeResult::Value(crate::interp::iter_result(
                        value, false,
                    )));
                }
                None => {
                    let mut data = object.borrow_mut();
                    if let IteratorHelperKind::Concat { index, inner, .. } =
                        &mut data.iterator_helper.as_mut().unwrap().kind
                    {
                        *index += 1;
                        *inner = None;
                    }
                    continue;
                }
            }
        }
        let Some((iterable, method)) = next_item else {
            finish_iterator_helper(object);
            return Ok(NativeResult::Value(crate::interp::iter_result(
                Value::undefined(),
                true,
            )));
        };
        let iterator = interp.call_value(modules, method, Vec::new(), iterable)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "Iterator.concat iterator method returned a non-object",
            )));
        }
        let next_method =
            interp.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
        let mut data = object.borrow_mut();
        if let IteratorHelperKind::Concat { inner, .. } =
            &mut data.iterator_helper.as_mut().unwrap().kind
        {
            *inner = Some(js_runtime::value::IteratorRecord {
                iterator,
                next_method,
                done: false,
                async_from_sync: false,
            });
        }
    }
}

pub fn zip_result(
    values: Vec<Value>,
    keys: Option<&[PropertyKey]>,
    array_proto: Option<Value>,
) -> Value {
    let Some(keys) = keys else {
        return make_array(values, array_proto);
    };
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.explicit_null_prototype = true;
        for (key, value) in keys.iter().zip(values) {
            match key {
                PropertyKey::String(key) => {
                    data.insert_string_property(key.clone(), PropertyDescriptor::data(value));
                }
                PropertyKey::Symbol(key) => {
                    data.insert_symbol_property(key.id, PropertyDescriptor::data(value));
                }
            }
        }
    }
    Value::object(object)
}

pub fn iterator_zip_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    object: &JsObject,
) -> Result<NativeResult, InterpError> {
    let (mut records, mode, padding, keys) = {
        let data = object.borrow();
        let IteratorHelperKind::Zip {
            records,
            mode,
            padding,
            keys,
        } = &data.iterator_helper.as_ref().unwrap().kind
        else {
            unreachable!()
        };
        (records.clone(), *mode, padding.clone(), keys.clone())
    };
    if records.is_empty() {
        finish_iterator_helper(object);
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }

    let mut values = Vec::with_capacity(records.len());
    for index in 0..records.len() {
        if records[index].done {
            debug_assert_eq!(mode, IteratorZipMode::Longest);
            values.push(padding[index].clone());
            continue;
        }
        let step = iterator_record_step_value(interp, modules, &mut records[index]);
        let value = match step {
            Ok(value) => value,
            Err(error) => {
                records[index].done = true;
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                finish_iterator_helper(object);
                return Err(error);
            }
        };
        if let Some(value) = value {
            values.push(value);
            continue;
        }

        match mode {
            IteratorZipMode::Shortest => {
                let close = close_iterator_records_normal(interp, modules, &mut records);
                finish_iterator_helper(object);
                close?;
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )));
            }
            IteratorZipMode::Longest => values.push(padding[index].clone()),
            IteratorZipMode::Strict if index != 0 => {
                let error = type_error_value("Iterator.zip inputs have different lengths");
                close_iterator_records_preserving_throw(interp, modules, &mut records);
                finish_iterator_helper(object);
                return Err(InterpError::Throw(error));
            }
            IteratorZipMode::Strict => {
                for remaining in records.iter_mut().skip(1) {
                    match iterator_record_step_value(interp, modules, remaining) {
                        Ok(None) => {}
                        Ok(Some(_)) => {
                            let error =
                                type_error_value("Iterator.zip inputs have different lengths");
                            close_iterator_records_preserving_throw(interp, modules, &mut records);
                            finish_iterator_helper(object);
                            return Err(InterpError::Throw(error));
                        }
                        Err(error) => {
                            remaining.done = true;
                            close_iterator_records_preserving_throw(interp, modules, &mut records);
                            finish_iterator_helper(object);
                            return Err(error);
                        }
                    }
                }
                finish_iterator_helper(object);
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )));
            }
        }
    }

    if mode == IteratorZipMode::Longest && records.iter().all(|record| record.done) {
        finish_iterator_helper(object);
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    let value = zip_result(values, keys.as_deref(), interp.array_prototype());
    {
        let mut data = object.borrow_mut();
        let helper = data.iterator_helper.as_mut().unwrap();
        if let IteratorHelperKind::Zip {
            records: stored, ..
        } = &mut helper.kind
        {
            *stored = records;
        }
        helper.state = IteratorHelperState::SuspendedYield;
    }
    Ok(NativeResult::Value(crate::interp::iter_result(
        value, false,
    )))
}

pub fn helper_inner_record(
    helper: &mut IteratorHelperData,
) -> Option<js_runtime::value::IteratorRecord> {
    match &mut helper.kind {
        IteratorHelperKind::FlatMap { inner, .. } | IteratorHelperKind::Concat { inner, .. } => {
            inner.take()
        }
        _ => None,
    }
}

pub fn iterator_helper_next(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let object = iterator_helper_handle(this)?;
    let (iterator, next_method) = {
        let mut data = object.borrow_mut();
        let helper = data.iterator_helper.as_mut().unwrap();
        match helper.state {
            IteratorHelperState::Executing => {
                return Err(InterpError::Throw(type_error_value(
                    "Iterator Helper is already executing",
                )))
            }
            IteratorHelperState::Completed => {
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )))
            }
            IteratorHelperState::SuspendedStart | IteratorHelperState::SuspendedYield => {}
        }
        helper.state = IteratorHelperState::Executing;
        if matches!(helper.kind, IteratorHelperKind::Concat { .. }) {
            drop(data);
            let outcome = iterator_concat_next(interp, modules, &object);
            if outcome.is_err() {
                let inner = {
                    let mut data = object.borrow_mut();
                    helper_inner_record(data.iterator_helper.as_mut().unwrap())
                };
                if let Some(inner) = inner.filter(|inner| !inner.done) {
                    close_iterator_preserving_throw(interp, modules, inner.iterator);
                }
                finish_iterator_helper(&object);
            }
            return outcome;
        }
        if matches!(helper.kind, IteratorHelperKind::Zip { .. }) {
            drop(data);
            return iterator_zip_next(interp, modules, &object);
        }
        let iterated = helper.iterated.as_ref().ok_or_else(|| {
            InterpError::Internal("Iterator helper kind has no outer iterator".into())
        })?;
        (iterated.iterator.clone(), iterated.next_method.clone())
    };

    let outcome = (|| -> Result<NativeResult, InterpError> {
        if !interp.is_callable_value(&next_method)? {
            return Err(InterpError::Throw(type_error_value(
                "iterator.next is not callable",
            )));
        }
        loop {
            let inner = {
                let data = object.borrow();
                match &data.iterator_helper.as_ref().unwrap().kind {
                    IteratorHelperKind::FlatMap { inner, .. } => inner.clone(),
                    _ => None,
                }
            };
            if let Some(mut inner) = inner {
                match iterator_record_step_value(interp, modules, &mut inner)? {
                    Some(value) => {
                        let mut data = object.borrow_mut();
                        let helper = data.iterator_helper.as_mut().unwrap();
                        if let IteratorHelperKind::FlatMap { inner: slot, .. } = &mut helper.kind {
                            *slot = Some(inner);
                        }
                        helper.state = IteratorHelperState::SuspendedYield;
                        return Ok(NativeResult::Value(crate::interp::iter_result(
                            value, false,
                        )));
                    }
                    None => {
                        let mut data = object.borrow_mut();
                        if let IteratorHelperKind::FlatMap { inner: slot, .. } =
                            &mut data.iterator_helper.as_mut().unwrap().kind
                        {
                            *slot = None;
                        }
                    }
                }
            }
            let should_close_take = {
                let data = object.borrow();
                matches!(
                    data.iterator_helper.as_ref().unwrap().kind,
                    IteratorHelperKind::Take { remaining } if remaining == 0.0
                )
            };
            if should_close_take {
                let method = interp.get_property_value(
                    modules,
                    &iterator,
                    &Value::string("return"),
                    &iterator,
                )?;
                if !matches!(method.data(), ValueData::Undefined | ValueData::Null) {
                    if !interp.is_callable_value(&method)? {
                        return Err(InterpError::Throw(type_error_value(
                            "iterator return method is not callable",
                        )));
                    }
                    let close = interp.call_value(modules, method, Vec::new(), iterator.clone())?;
                    if !close.is_object() {
                        return Err(InterpError::Throw(type_error_value(
                            "iterator return result is not an object",
                        )));
                    }
                }
                finish_iterator_helper(&object);
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )));
            }

            let result =
                interp.call_value(modules, next_method.clone(), Vec::new(), iterator.clone())?;
            if !result.is_object() {
                return Err(InterpError::Throw(type_error_value(
                    "iterator result is not an object",
                )));
            }
            let done =
                interp.get_property_value(modules, &result, &Value::string("done"), &result)?;
            if is_truthy(&done) {
                finish_iterator_helper(&object);
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )));
            }
            let value =
                interp.get_property_value(modules, &result, &Value::string("value"), &result)?;
            let action = {
                let data = object.borrow();
                data.iterator_helper.as_ref().unwrap().kind.clone()
            };
            match action {
                IteratorHelperKind::Map { mapper, counter } => {
                    let mapped = interp.call_value(
                        modules,
                        mapper,
                        vec![value, Value::number(counter as f64)],
                        Value::undefined(),
                    )?;
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Map { counter, .. } = &mut helper.kind {
                        *counter = counter.checked_add(1).ok_or_else(|| {
                            InterpError::Throw(range_error_value(
                                "Iterator helper counter overflowed",
                            ))
                        })?;
                    }
                    helper.state = IteratorHelperState::SuspendedYield;
                    return Ok(NativeResult::Value(crate::interp::iter_result(
                        mapped, false,
                    )));
                }
                IteratorHelperKind::Filter { predicate, counter } => {
                    let selected = interp.call_value(
                        modules,
                        predicate,
                        vec![value.clone(), Value::number(counter as f64)],
                        Value::undefined(),
                    )?;
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Filter { counter, .. } = &mut helper.kind {
                        *counter = counter.checked_add(1).ok_or_else(|| {
                            InterpError::Throw(range_error_value(
                                "Iterator helper counter overflowed",
                            ))
                        })?;
                    }
                    if is_truthy(&selected) {
                        helper.state = IteratorHelperState::SuspendedYield;
                        return Ok(NativeResult::Value(crate::interp::iter_result(
                            value, false,
                        )));
                    }
                }
                IteratorHelperKind::Take { remaining } => {
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Take { remaining } = &mut helper.kind {
                        if remaining.is_finite() {
                            *remaining -= 1.0;
                        }
                    }
                    debug_assert!(remaining > 0.0);
                    helper.state = IteratorHelperState::SuspendedYield;
                    return Ok(NativeResult::Value(crate::interp::iter_result(
                        value, false,
                    )));
                }
                IteratorHelperKind::Drop { remaining } => {
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::Drop { remaining } = &mut helper.kind {
                        if *remaining > 0.0 {
                            if remaining.is_finite() {
                                *remaining -= 1.0;
                            }
                            continue;
                        }
                    }
                    debug_assert!(remaining == 0.0);
                    helper.state = IteratorHelperState::SuspendedYield;
                    return Ok(NativeResult::Value(crate::interp::iter_result(
                        value, false,
                    )));
                }
                IteratorHelperKind::FlatMap {
                    mapper,
                    counter,
                    inner: _,
                } => {
                    let mapped = interp.call_value(
                        modules,
                        mapper,
                        vec![value, Value::number(counter as f64)],
                        Value::undefined(),
                    )?;
                    let inner = flat_map_inner_record(interp, modules, mapped)?;
                    let mut data = object.borrow_mut();
                    let helper = data.iterator_helper.as_mut().unwrap();
                    if let IteratorHelperKind::FlatMap {
                        counter,
                        inner: slot,
                        ..
                    } = &mut helper.kind
                    {
                        *counter = counter.checked_add(1).ok_or_else(|| {
                            InterpError::Throw(range_error_value(
                                "Iterator helper counter overflowed",
                            ))
                        })?;
                        *slot = Some(inner);
                    }
                }
                IteratorHelperKind::Concat { .. } => {
                    unreachable!("concat helpers use the multi-source driver")
                }
                IteratorHelperKind::Zip { .. } => {
                    unreachable!("zip helpers use the multi-source driver")
                }
            }
        }
    })();

    if outcome.is_err() {
        finish_iterator_helper(&object);
        close_iterator_preserving_throw(interp, modules, iterator);
    }
    outcome
}

pub fn iterator_helper_return(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    this: &Value,
) -> Result<NativeResult, InterpError> {
    let object = iterator_helper_handle(this)?;
    let zip_records = {
        let mut data = object.borrow_mut();
        let helper = data.iterator_helper.as_mut().unwrap();
        match helper.state {
            IteratorHelperState::Executing => {
                return Err(InterpError::Throw(type_error_value(
                    "Iterator Helper is already executing",
                )))
            }
            IteratorHelperState::Completed => {
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )))
            }
            IteratorHelperState::SuspendedStart | IteratorHelperState::SuspendedYield => {}
        }
        let was_start = helper.state == IteratorHelperState::SuspendedStart;
        if let IteratorHelperKind::Zip { records, .. } = &mut helper.kind {
            let records = std::mem::take(records);
            helper.state = if was_start {
                IteratorHelperState::Completed
            } else {
                IteratorHelperState::Executing
            };
            Some(records)
        } else {
            None
        }
    };
    if let Some(mut records) = zip_records {
        let close = close_iterator_records_normal(interp, modules, &mut records);
        finish_iterator_helper(&object);
        close?;
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    let (iterator, inner) = {
        let mut data = object.borrow_mut();
        let helper = data.iterator_helper.as_mut().unwrap();
        match helper.state {
            IteratorHelperState::Executing => {
                return Err(InterpError::Throw(type_error_value(
                    "Iterator Helper is already executing",
                )))
            }
            IteratorHelperState::Completed => {
                return Ok(NativeResult::Value(crate::interp::iter_result(
                    Value::undefined(),
                    true,
                )))
            }
            IteratorHelperState::SuspendedStart | IteratorHelperState::SuspendedYield => {}
        }
        helper.state = IteratorHelperState::Executing;
        if let Some(iterated) = helper.iterated.as_mut() {
            iterated.done = true;
        }
        let inner = helper_inner_record(helper);
        let iterator = helper
            .iterated
            .as_ref()
            .map(|iterated| iterated.iterator.clone())
            .unwrap_or_else(Value::undefined);
        (iterator, inner)
    };
    if let Some(inner) = inner.filter(|inner| !inner.done) {
        let mut direct = DirectIterator {
            iterator: inner.iterator,
            next_method: inner.next_method,
            done: false,
        };
        if let Err(error) = close_direct_iterator_normal(interp, modules, &mut direct) {
            close_iterator_preserving_throw(interp, modules, iterator);
            finish_iterator_helper(&object);
            return Err(error);
        }
    }
    if iterator.is_undefined() {
        finish_iterator_helper(&object);
        return Ok(NativeResult::Value(crate::interp::iter_result(
            Value::undefined(),
            true,
        )));
    }
    let method =
        match interp.get_property_value(modules, &iterator, &Value::string("return"), &iterator) {
            Ok(method) => method,
            Err(error) => {
                finish_iterator_helper(&object);
                return Err(error);
            }
        };
    if !matches!(method.data(), ValueData::Undefined | ValueData::Null) {
        if !interp.is_callable_value(&method)? {
            return Err(InterpError::Throw(type_error_value(
                "iterator return method is not callable",
            )));
        }
        let result = match interp.call_value(modules, method, Vec::new(), iterator) {
            Ok(result) => result,
            Err(error) => {
                finish_iterator_helper(&object);
                return Err(error);
            }
        };
        if !result.is_object() {
            return Err(InterpError::Throw(type_error_value(
                "iterator return result is not an object",
            )));
        }
    }
    finish_iterator_helper(&object);
    Ok(NativeResult::Value(crate::interp::iter_result(
        Value::undefined(),
        true,
    )))
}

pub fn install_iterator_builtins(
    realm: &mut js_runtime::Realm,
    array_proto: &JsObject,
    string_proto: &JsObject,
) -> Value {
    let method_attr = Attribute {
        writable: true,
        enumerable: false,
        configurable: true,
    };
    let make_method = |name: &str, native: u16, length: u16| {
        let method = native_fn_with_length(name, native, length);
        if let Some(function) = method.as_function() {
            function.object.borrow_mut().proto = realm.function_proto.clone();
        }
        method
    };
    let install_method = |prototype: &JsObject, name: &str, value: Value| {
        prototype.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::Data {
                value,
                attr: method_attr,
            },
        );
    };
    let install_tag = |prototype: &JsObject, tag: &str| {
        prototype.borrow_mut().insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string(tag),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    };

    let iterator_proto = js_runtime::object::ObjectData::new_handle();
    iterator_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    if let Some(generator_proto) = &realm.generator_proto {
        generator_proto.borrow_mut().proto = Some(Value::object(iterator_proto.clone()));
    }

    // `%Iterator%` is subclassable but rejects both an ordinary call and a
    // direct `new Iterator()`. `Interpreter::construct_value` handles the one
    // permitted case (a distinct derived newTarget) before native dispatch.
    let iterator_constructor = native_fn_with_length("Iterator", id::ITERATOR_CTOR, 0);
    if let Some(function) = iterator_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = realm.function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(iterator_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
    }
    realm
        .globals
        .insert("Iterator".into(), iterator_constructor.clone());
    if let Some(function) = iterator_constructor.as_function() {
        function.object.borrow_mut().insert_string_property(
            "from".into(),
            PropertyDescriptor::Data {
                value: make_method("from", id::ITERATOR_FROM, 1),
                attr: method_attr,
            },
        );
        function.object.borrow_mut().insert_string_property(
            "concat".into(),
            PropertyDescriptor::Data {
                value: make_method("concat", id::ITERATOR_CONCAT, 0),
                attr: method_attr,
            },
        );
        function.object.borrow_mut().insert_string_property(
            "zip".into(),
            PropertyDescriptor::Data {
                value: make_method("zip", id::ITERATOR_ZIP, 1),
                attr: method_attr,
            },
        );
        function.object.borrow_mut().insert_string_property(
            "zipKeyed".into(),
            PropertyDescriptor::Data {
                value: make_method("zipKeyed", id::ITERATOR_ZIP_KEYED, 1),
                attr: method_attr,
            },
        );
    }

    let constructor_get = make_method("get constructor", id::ITERATOR_PROTO_CONSTRUCTOR_GET, 0);
    let constructor_set = make_method("set constructor", id::ITERATOR_PROTO_CONSTRUCTOR_SET, 1);
    iterator_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Accessor {
            get: Some(constructor_get),
            set: Some(constructor_set),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    let tag_get = make_method("get [Symbol.toStringTag]", id::ITERATOR_PROTO_TAG_GET, 0);
    let tag_set = make_method("set [Symbol.toStringTag]", id::ITERATOR_PROTO_TAG_SET, 1);
    iterator_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::to_string_tag().id,
        PropertyDescriptor::Accessor {
            get: Some(tag_get),
            set: Some(tag_set),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    install_method(
        &iterator_proto,
        "map",
        make_method("map", id::ITERATOR_PROTO_MAP, 1),
    );
    install_method(
        &iterator_proto,
        "filter",
        make_method("filter", id::ITERATOR_PROTO_FILTER, 1),
    );
    install_method(
        &iterator_proto,
        "take",
        make_method("take", id::ITERATOR_PROTO_TAKE, 1),
    );
    install_method(
        &iterator_proto,
        "drop",
        make_method("drop", id::ITERATOR_PROTO_DROP, 1),
    );
    for (name, native, length) in [
        ("every", id::ITERATOR_PROTO_EVERY, 1),
        ("some", id::ITERATOR_PROTO_SOME, 1),
        ("find", id::ITERATOR_PROTO_FIND, 1),
        ("forEach", id::ITERATOR_PROTO_FOR_EACH, 1),
        ("toArray", id::ITERATOR_PROTO_TO_ARRAY, 0),
        ("reduce", id::ITERATOR_PROTO_REDUCE, 1),
        ("flatMap", id::ITERATOR_PROTO_FLAT_MAP, 1),
    ] {
        install_method(&iterator_proto, name, make_method(name, native, length));
    }

    let iterator_helper_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut helper = iterator_helper_proto.borrow_mut();
        helper.proto = Some(Value::object(iterator_proto.clone()));
        helper.insert_string_property(
            "next".into(),
            PropertyDescriptor::Data {
                value: make_method("next", id::ITERATOR_HELPER_NEXT, 0),
                attr: method_attr,
            },
        );
        helper.insert_string_property(
            "return".into(),
            PropertyDescriptor::Data {
                value: make_method("return", id::ITERATOR_HELPER_RETURN, 0),
                attr: method_attr,
            },
        );
        helper.insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("Iterator Helper"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    let iterator_wrapper_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut wrapper = iterator_wrapper_proto.borrow_mut();
        wrapper.proto = Some(Value::object(iterator_proto.clone()));
        wrapper.insert_string_property(
            "next".into(),
            PropertyDescriptor::Data {
                value: make_method("next", id::ITERATOR_WRAPPER_NEXT, 0),
                attr: method_attr,
            },
        );
        wrapper.insert_string_property(
            "return".into(),
            PropertyDescriptor::Data {
                value: make_method("return", id::ITERATOR_WRAPPER_RETURN, 0),
                attr: method_attr,
            },
        );
    }
    let iterator_identity = make_method("[Symbol.iterator]", id::ITERATOR_IDENTITY, 0);
    iterator_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: iterator_identity,
            attr: method_attr,
        },
    );
    iterator_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::dispose().id,
        PropertyDescriptor::Data {
            value: make_method("[Symbol.dispose]", id::ITERATOR_PROTO_DISPOSE, 0),
            attr: method_attr,
        },
    );

    let make_iterator_proto = |tag: &str| {
        let prototype = js_runtime::object::ObjectData::new_handle();
        prototype.borrow_mut().proto = Some(Value::object(iterator_proto.clone()));
        install_method(
            &prototype,
            "next",
            make_method("next", id::INDEX_ITERATOR_NEXT, 0),
        );
        install_tag(&prototype, tag);
        prototype
    };
    let array_iterator_proto = make_iterator_proto("Array Iterator");
    let string_iterator_proto = make_iterator_proto("String Iterator");
    let regexp_string_iterator_proto = {
        let prototype = js_runtime::object::ObjectData::new_handle();
        prototype.borrow_mut().proto = Some(Value::object(iterator_proto.clone()));
        install_method(
            &prototype,
            "next",
            make_method("next", id::REGEXP_STRING_ITERATOR_NEXT, 0),
        );
        install_tag(&prototype, "RegExp String Iterator");
        prototype
    };
    let map_iterator_proto = make_iterator_proto("Map Iterator");
    let set_iterator_proto = make_iterator_proto("Set Iterator");

    let array_values = make_method("values", id::ARRAY_PROTO_ITERATOR, 0);
    install_method(array_proto, "values", array_values.clone());
    install_method(
        array_proto,
        "keys",
        make_method("keys", id::ARRAY_PROTO_KEYS, 0),
    );
    install_method(
        array_proto,
        "entries",
        make_method("entries", id::ARRAY_PROTO_ENTRIES, 0),
    );
    array_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: array_values.clone(),
            attr: method_attr,
        },
    );
    string_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: make_method("[Symbol.iterator]", id::STRING_PROTO_ITERATOR, 0),
            attr: method_attr,
        },
    );

    let map_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = map_proto.borrow_mut();
        data.proto = realm.object_proto.clone().map(Value::object);
        // %MapPrototype% is an ORDINARY object: no [[MapData]] slot — every
        // Map.prototype method called on it throws TypeError (the class tag
        // stays for Object.prototype.toString).
        data.class = "Map";
    }
    let set_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = set_proto.borrow_mut();
        data.proto = realm.object_proto.clone().map(Value::object);
        // %SetPrototype% likewise carries NO [[SetData]] slot.
        data.class = "Set";
    }
    let weak_map_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = weak_map_proto.borrow_mut();
        data.proto = realm.object_proto.clone().map(Value::object);
        data.class = "WeakMap";
    }
    let weak_set_proto = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = weak_set_proto.borrow_mut();
        data.proto = realm.object_proto.clone().map(Value::object);
        data.class = "WeakSet";
    }
    install_tag(&map_proto, "Map");
    install_tag(&set_proto, "Set");
    install_tag(&weak_map_proto, "WeakMap");
    install_tag(&weak_set_proto, "WeakSet");

    for (name, native, length) in [
        ("clear", id::MAP_PROTO_CLEAR, 0),
        ("delete", id::MAP_PROTO_DELETE, 1),
        ("entries", id::MAP_PROTO_ENTRIES, 0),
        ("forEach", id::MAP_PROTO_FOR_EACH, 1),
        ("get", id::MAP_PROTO_GET, 1),
        ("has", id::MAP_PROTO_HAS, 1),
        ("keys", id::MAP_PROTO_KEYS, 0),
        ("set", id::MAP_PROTO_SET, 2),
        ("values", id::MAP_PROTO_VALUES, 0),
        ("getOrInsert", id::MAP_GET_OR_INSERT, 2),
        ("getOrInsertComputed", id::MAP_GET_OR_INSERT_COMPUTED, 2),
    ] {
        install_method(&map_proto, name, make_method(name, native, length));
    }
    let map_entries =
        crate::interp::get_property(&Value::object(map_proto.clone()), &Value::string("entries"));
    map_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: map_entries,
            attr: method_attr,
        },
    );
    map_proto.borrow_mut().insert_string_property(
        "size".into(),
        PropertyDescriptor::Accessor {
            get: Some(make_method("get size", id::MAP_PROTO_SIZE, 0)),
            set: None,
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );

    for (name, native, length) in [
        ("add", id::SET_PROTO_ADD, 1),
        ("clear", id::SET_PROTO_CLEAR, 0),
        ("delete", id::SET_PROTO_DELETE, 1),
        ("entries", id::SET_PROTO_ENTRIES, 0),
        ("forEach", id::SET_PROTO_FOR_EACH, 1),
        ("has", id::SET_PROTO_HAS, 1),
        ("union", id::SET_UNION, 1),
        ("intersection", id::SET_INTERSECTION, 1),
        ("difference", id::SET_DIFFERENCE, 1),
        ("symmetricDifference", id::SET_SYMMETRIC_DIFFERENCE, 1),
        ("isDisjointFrom", id::SET_IS_DISJOINT_FROM, 1),
        ("isSubsetOf", id::SET_IS_SUBSET_OF, 1),
        ("isSupersetOf", id::SET_IS_SUPERSET_OF, 1),
    ] {
        install_method(&set_proto, name, make_method(name, native, length));
    }
    let set_values = make_method("values", id::SET_PROTO_VALUES, 0);
    install_method(&set_proto, "values", set_values.clone());
    // Set.prototype.keys and @@iterator are the exact same function object as
    // Set.prototype.values.
    install_method(&set_proto, "keys", set_values.clone());
    set_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: set_values,
            attr: method_attr,
        },
    );
    set_proto.borrow_mut().insert_string_property(
        "size".into(),
        PropertyDescriptor::Accessor {
            get: Some(make_method("get size", id::SET_PROTO_SIZE, 0)),
            set: None,
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );

    for (name, native, length) in [
        ("delete", id::WEAK_MAP_PROTO_DELETE, 1),
        ("get", id::WEAK_MAP_PROTO_GET, 1),
        ("getOrInsert", id::WEAK_MAP_PROTO_GET_OR_INSERT, 2),
        (
            "getOrInsertComputed",
            id::WEAK_MAP_PROTO_GET_OR_INSERT_COMPUTED,
            2,
        ),
        ("has", id::WEAK_MAP_PROTO_HAS, 1),
        ("set", id::WEAK_MAP_PROTO_SET, 2),
    ] {
        install_method(&weak_map_proto, name, make_method(name, native, length));
    }
    for (name, native, length) in [
        ("add", id::WEAK_SET_PROTO_ADD, 1),
        ("delete", id::WEAK_SET_PROTO_DELETE, 1),
        ("has", id::WEAK_SET_PROTO_HAS, 1),
    ] {
        install_method(&weak_set_proto, name, make_method(name, native, length));
    }

    for (name, prototype) in [
        ("Map", &map_proto),
        ("Set", &set_proto),
        ("WeakMap", &weak_map_proto),
        ("WeakSet", &weak_set_proto),
    ] {
        if let Some(constructor) = realm.globals.get(name).cloned() {
            if let Some(function) = constructor.as_function() {
                function.object.borrow_mut().insert_string_property(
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
            prototype.borrow_mut().insert_string_property(
                "constructor".into(),
                PropertyDescriptor::Data {
                    value: constructor,
                    attr: method_attr,
                },
            );
        }
    }

    let typed_array_proto = js_runtime::object::ObjectData::new_handle();
    typed_array_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    let typed_values = make_method("values", id::TYPED_ARRAY_PROTO_VALUES, 0);
    install_method(&typed_array_proto, "values", typed_values.clone());
    install_method(
        &typed_array_proto,
        "keys",
        make_method("keys", id::TYPED_ARRAY_PROTO_KEYS, 0),
    );
    install_method(
        &typed_array_proto,
        "entries",
        make_method("entries", id::TYPED_ARRAY_PROTO_ENTRIES, 0),
    );
    install_method(
        &typed_array_proto,
        "subarray",
        make_method("subarray", id::TYPED_ARRAY_PROTO_SUBARRAY, 2),
    );
    install_method(
        &typed_array_proto,
        "slice",
        make_method("slice", id::TYPED_ARRAY_PROTO_SLICE, 2),
    );
    install_method(
        &typed_array_proto,
        "set",
        make_method("set", id::TYPED_ARRAY_PROTO_SET, 1),
    );
    install_method(
        &typed_array_proto,
        "join",
        make_method("join", id::TYPED_ARRAY_PROTO_JOIN, 1),
    );
    // NOTE: `%TypedArray%.prototype.toString` is wired to `%Array%.prototype
    // .toString` (same function object) in interp/mod.rs after the array
    // prototype methods are installed.
    for (name, native, length) in [
        ("at", id::TYPED_ARRAY_PROTO_AT, 1),
        ("includes", id::TYPED_ARRAY_PROTO_INCLUDES, 1),
        ("indexOf", id::TYPED_ARRAY_PROTO_INDEX_OF, 1),
        ("lastIndexOf", id::TYPED_ARRAY_PROTO_LAST_INDEX_OF, 1),
        ("every", id::TYPED_ARRAY_PROTO_EVERY, 1),
        ("some", id::TYPED_ARRAY_PROTO_SOME, 1),
        ("find", id::TYPED_ARRAY_PROTO_FIND, 1),
        ("findIndex", id::TYPED_ARRAY_PROTO_FIND_INDEX, 1),
        ("findLast", id::TYPED_ARRAY_PROTO_FIND_LAST, 1),
        ("findLastIndex", id::TYPED_ARRAY_PROTO_FIND_LAST_INDEX, 1),
        ("forEach", id::TYPED_ARRAY_PROTO_FOR_EACH, 1),
        ("reduce", id::TYPED_ARRAY_PROTO_REDUCE, 1),
        ("reduceRight", id::TYPED_ARRAY_PROTO_REDUCE_RIGHT, 1),
        ("fill", id::TYPED_ARRAY_PROTO_FILL, 1),
        ("map", id::TYPED_ARRAY_PROTO_MAP, 1),
        ("filter", id::TYPED_ARRAY_PROTO_FILTER, 1),
        ("copyWithin", id::TYPED_ARRAY_PROTO_COPY_WITHIN, 2),
        ("reverse", id::TYPED_ARRAY_PROTO_REVERSE, 0),
        ("toReversed", id::TYPED_ARRAY_PROTO_TO_REVERSED, 0),
        ("sort", id::TYPED_ARRAY_PROTO_SORT, 1),
        ("toSorted", id::TYPED_ARRAY_PROTO_TO_SORTED, 1),
        ("with", id::TYPED_ARRAY_PROTO_WITH, 2),
        ("toLocaleString", id::TYPED_ARRAY_PROTO_TO_LOCALE_STRING, 0),
    ] {
        install_method(&typed_array_proto, name, make_method(name, native, length));
    }
    typed_array_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::iterator().id,
        PropertyDescriptor::Data {
            value: typed_values,
            attr: method_attr,
        },
    );
    typed_array_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::to_string_tag().id,
        PropertyDescriptor::Accessor {
            get: Some(make_method(
                "get [Symbol.toStringTag]",
                id::TYPED_ARRAY_PROTO_TO_STRING_TAG,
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
    for (name, native) in [
        ("buffer", id::TYPED_ARRAY_PROTO_BUFFER),
        ("length", id::TYPED_ARRAY_PROTO_LENGTH),
        ("byteLength", id::TYPED_ARRAY_PROTO_BYTE_LENGTH),
        ("byteOffset", id::TYPED_ARRAY_PROTO_BYTE_OFFSET),
    ] {
        typed_array_proto.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::Accessor {
                get: Some(make_method(&format!("get {name}"), native, 0)),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }

    // `%TypedArray%` is an intrinsic constructor (not a global binding). Every
    // concrete typed-array constructor inherits from it, and its `prototype`
    // is the shared object above. Direct call/construct always throws.
    let typed_array_constructor = native_fn_with_length("TypedArray", id::TYPED_ARRAY_CTOR, 0);
    if let Some(function) = typed_array_constructor.as_function() {
        let mut object = function.object.borrow_mut();
        object.proto = realm.function_proto.clone();
        object.insert_string_property(
            "prototype".into(),
            PropertyDescriptor::Data {
                value: Value::object(typed_array_proto.clone()),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            },
        );
        object.insert_string_property(
            "from".into(),
            PropertyDescriptor::Data {
                value: make_method("from", id::TYPED_ARRAY_FROM, 1),
                attr: method_attr,
            },
        );
        object.insert_string_property(
            "of".into(),
            PropertyDescriptor::Data {
                value: make_method("of", id::TYPED_ARRAY_OF, 0),
                attr: method_attr,
            },
        );
        object.insert_symbol_property(
            js_runtime::value::JsSymbol::species().id,
            PropertyDescriptor::Accessor {
                get: Some(make_method(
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
    typed_array_proto.borrow_mut().insert_string_property(
        "constructor".into(),
        PropertyDescriptor::Data {
            value: typed_array_constructor.clone(),
            attr: method_attr,
        },
    );

    let mut typed_array_protos = std::collections::HashMap::new();
    for (name, native) in [
        ("Int8Array", id::INT8_ARRAY_CTOR),
        ("Uint8Array", id::UINT8_ARRAY_CTOR),
        ("Uint8ClampedArray", id::UINT8_CLAMPED_ARRAY_CTOR),
        ("Int16Array", id::INT16_ARRAY_CTOR),
        ("Uint16Array", id::UINT16_ARRAY_CTOR),
        ("Int32Array", id::INT32_ARRAY_CTOR),
        ("Uint32Array", id::UINT32_ARRAY_CTOR),
        ("Float32Array", id::FLOAT32_ARRAY_CTOR),
        ("Float64Array", id::FLOAT64_ARRAY_CTOR),
        ("BigInt64Array", id::BIGINT64_ARRAY_CTOR),
        ("BigUint64Array", id::BIGUINT64_ARRAY_CTOR),
    ] {
        let prototype = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = prototype.borrow_mut();
            data.proto = Some(Value::object(typed_array_proto.clone()));
            data.insert_string_property(
                "BYTES_PER_ELEMENT".into(),
                PropertyDescriptor::Data {
                    value: Value::integer(
                        typed_array_kind_from_native(native)
                            .unwrap()
                            .bytes_per_element() as i32,
                    ),
                    attr: Attribute::read_only(),
                },
            );
        }
        if let Some(constructor) = realm.globals.get(name).cloned() {
            if let Some(function) = constructor.as_function() {
                let mut object = function.object.borrow_mut();
                object.proto = Some(typed_array_constructor.clone());
                object.insert_string_property(
                    "BYTES_PER_ELEMENT".into(),
                    PropertyDescriptor::Data {
                        value: Value::integer(
                            typed_array_kind_from_native(native)
                                .unwrap()
                                .bytes_per_element() as i32,
                        ),
                        attr: Attribute::read_only(),
                    },
                );
                object.insert_string_property(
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
            prototype.borrow_mut().insert_string_property(
                "constructor".into(),
                PropertyDescriptor::Data {
                    value: constructor,
                    attr: method_attr,
                },
            );
        }
        typed_array_protos.insert(name, prototype);
    }

    // ES2025 uint8array-base64: the conversion family exists only on
    // %Uint8Array% / %Uint8Array.prototype% — every other typed-array kind
    // must NOT see these methods (ValidateUint8Array rejects them).
    {
        let method_attr = Attribute {
            writable: true,
            enumerable: false,
            configurable: true,
        };
        if let Some(prototype) = typed_array_protos.get("Uint8Array") {
            for (name, native, length) in [
                ("toBase64", id::U8_TO_BASE64, 0),
                ("toHex", id::U8_TO_HEX, 0),
                ("setFromBase64", id::U8_SET_FROM_BASE64, 1),
                ("setFromHex", id::U8_SET_FROM_HEX, 1),
            ] {
                let method = native_fn_with_length(name, native, length);
                if let Some(function) = method.as_function() {
                    function.object.borrow_mut().proto = realm.function_proto.clone();
                }
                prototype.borrow_mut().insert_string_property(
                    name.into(),
                    PropertyDescriptor::Data {
                        value: method,
                        attr: method_attr,
                    },
                );
            }
        }
        if let Some(constructor) = realm.globals.get("Uint8Array").cloned() {
            if let Some(function) = constructor.as_function() {
                for (name, native, length) in [
                    ("fromBase64", id::U8_FROM_BASE64, 1),
                    ("fromHex", id::U8_FROM_HEX, 1),
                ] {
                    let method = native_fn_with_length(name, native, length);
                    if let Some(method) = method.as_function() {
                        method.object.borrow_mut().proto = realm.function_proto.clone();
                    }
                    function.object.borrow_mut().insert_string_property(
                        name.into(),
                        PropertyDescriptor::Data {
                            value: method,
                            attr: method_attr,
                        },
                    );
                }
            }
        }
    }

    let array_buffer_proto = js_runtime::object::ObjectData::new_handle();
    array_buffer_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    for (name, native) in [
        ("byteLength", id::ARRAY_BUFFER_PROTO_BYTE_LENGTH),
        ("maxByteLength", id::ARRAY_BUFFER_PROTO_MAX_BYTE_LENGTH),
        ("resizable", id::ARRAY_BUFFER_PROTO_RESIZABLE),
        ("immutable", id::ARRAY_BUFFER_PROTO_IMMUTABLE),
        ("detached", id::ARRAY_BUFFER_PROTO_DETACHED),
    ] {
        array_buffer_proto.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::Accessor {
                get: Some(make_method(&format!("get {name}"), native, 0)),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    install_method(
        &array_buffer_proto,
        "resize",
        make_method("resize", id::ARRAY_BUFFER_PROTO_RESIZE, 1),
    );
    install_method(
        &array_buffer_proto,
        "slice",
        make_method("slice", id::ARRAY_BUFFER_PROTO_SLICE, 2),
    );
    install_method(
        &array_buffer_proto,
        "transfer",
        make_method("transfer", id::ARRAY_BUFFER_PROTO_TRANSFER, 0),
    );
    install_method(
        &array_buffer_proto,
        "transferToFixedLength",
        make_method(
            "transferToFixedLength",
            id::ARRAY_BUFFER_PROTO_TRANSFER_TO_FIXED_LENGTH,
            0,
        ),
    );
    install_method(
        &array_buffer_proto,
        "transferToImmutable",
        make_method(
            "transferToImmutable",
            id::ARRAY_BUFFER_PROTO_TRANSFER_TO_IMMUTABLE,
            0,
        ),
    );
    install_method(
        &array_buffer_proto,
        "sliceToImmutable",
        make_method(
            "sliceToImmutable",
            id::ARRAY_BUFFER_PROTO_SLICE_TO_IMMUTABLE,
            2,
        ),
    );
    // §25.1.5.4 %ArrayBuffer.prototype%[@@toStringTag] is "ArrayBuffer" — a
    // data property (writable:false, enumerable:false, configurable:true). It
    // is what Object.prototype.toString observes (§20.1.3.6 step 9 Get), so a
    // broken prototype chain must fall back to "Object" (matching V8/Node):
    // `Object.setPrototypeOf(new ArrayBuffer(4), null)` is "[object Object]".
    array_buffer_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::to_string_tag().id,
        PropertyDescriptor::Data {
            value: Value::string("ArrayBuffer"),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    if let Some(constructor) = realm.globals.get("ArrayBuffer").cloned() {
        if let Some(function) = constructor.as_function() {
            let mut object = function.object.borrow_mut();
            object.insert_string_property(
                "prototype".into(),
                PropertyDescriptor::Data {
                    value: Value::object(array_buffer_proto.clone()),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: false,
                    },
                },
            );
            object.insert_string_property(
                "isView".into(),
                PropertyDescriptor::Data {
                    value: make_method("isView", id::ARRAY_BUFFER_IS_VIEW, 1),
                    attr: method_attr,
                },
            );
            object.insert_symbol_property(
                js_runtime::value::JsSymbol::species().id,
                PropertyDescriptor::Accessor {
                    get: Some(make_method(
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
        array_buffer_proto.borrow_mut().insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor,
                attr: method_attr,
            },
        );
    }

    let shared_array_buffer_proto = js_runtime::object::ObjectData::new_handle();
    shared_array_buffer_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    for (name, native) in [
        ("byteLength", id::SHARED_ARRAY_BUFFER_PROTO_BYTE_LENGTH),
        (
            "maxByteLength",
            id::SHARED_ARRAY_BUFFER_PROTO_MAX_BYTE_LENGTH,
        ),
        ("growable", id::SHARED_ARRAY_BUFFER_PROTO_GROWABLE),
    ] {
        shared_array_buffer_proto
            .borrow_mut()
            .insert_string_property(
                name.into(),
                PropertyDescriptor::Accessor {
                    get: Some(make_method(&format!("get {name}"), native, 0)),
                    set: None,
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
    }
    install_method(
        &shared_array_buffer_proto,
        "grow",
        make_method("grow", id::SHARED_ARRAY_BUFFER_PROTO_GROW, 1),
    );
    install_method(
        &shared_array_buffer_proto,
        "slice",
        make_method("slice", id::SHARED_ARRAY_BUFFER_PROTO_SLICE, 2),
    );
    shared_array_buffer_proto
        .borrow_mut()
        .insert_symbol_property(
            js_runtime::value::JsSymbol::to_string_tag().id,
            PropertyDescriptor::Data {
                value: Value::string("SharedArrayBuffer"),
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    if let Some(constructor) = realm.globals.get("SharedArrayBuffer").cloned() {
        if let Some(function) = constructor.as_function() {
            function.object.borrow_mut().insert_string_property(
                "prototype".into(),
                PropertyDescriptor::Data {
                    value: Value::object(shared_array_buffer_proto.clone()),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: false,
                    },
                },
            );
        }
        shared_array_buffer_proto
            .borrow_mut()
            .insert_string_property(
                "constructor".into(),
                PropertyDescriptor::Data {
                    value: constructor,
                    attr: method_attr,
                },
            );
    }

    let data_view_proto = js_runtime::object::ObjectData::new_handle();
    data_view_proto.borrow_mut().proto = realm.object_proto.clone().map(Value::object);
    for (name, native) in [
        ("buffer", id::DATA_VIEW_PROTO_BUFFER),
        ("byteLength", id::DATA_VIEW_PROTO_BYTE_LENGTH),
        ("byteOffset", id::DATA_VIEW_PROTO_BYTE_OFFSET),
    ] {
        data_view_proto.borrow_mut().insert_string_property(
            name.into(),
            PropertyDescriptor::Accessor {
                get: Some(make_method(&format!("get {name}"), native, 0)),
                set: None,
                attr: Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: true,
                },
            },
        );
    }
    for (name, native) in [
        ("getInt8", id::DATA_VIEW_PROTO_GET_INT8),
        ("getUint8", id::DATA_VIEW_PROTO_GET_UINT8),
        ("getInt16", id::DATA_VIEW_PROTO_GET_INT16),
        ("getUint16", id::DATA_VIEW_PROTO_GET_UINT16),
        ("getInt32", id::DATA_VIEW_PROTO_GET_INT32),
        ("getUint32", id::DATA_VIEW_PROTO_GET_UINT32),
        ("getFloat16", id::DATA_VIEW_PROTO_GET_FLOAT16),
        ("getFloat32", id::DATA_VIEW_PROTO_GET_FLOAT32),
        ("getFloat64", id::DATA_VIEW_PROTO_GET_FLOAT64),
        ("getBigInt64", id::DATA_VIEW_PROTO_GET_BIGINT64),
        ("getBigUint64", id::DATA_VIEW_PROTO_GET_BIGUINT64),
    ] {
        install_method(&data_view_proto, name, make_method(name, native, 1));
    }
    for (name, native) in [
        ("setInt8", id::DATA_VIEW_PROTO_SET_INT8),
        ("setUint8", id::DATA_VIEW_PROTO_SET_UINT8),
        ("setInt16", id::DATA_VIEW_PROTO_SET_INT16),
        ("setUint16", id::DATA_VIEW_PROTO_SET_UINT16),
        ("setInt32", id::DATA_VIEW_PROTO_SET_INT32),
        ("setUint32", id::DATA_VIEW_PROTO_SET_UINT32),
        ("setFloat16", id::DATA_VIEW_PROTO_SET_FLOAT16),
        ("setFloat32", id::DATA_VIEW_PROTO_SET_FLOAT32),
        ("setFloat64", id::DATA_VIEW_PROTO_SET_FLOAT64),
        ("setBigInt64", id::DATA_VIEW_PROTO_SET_BIGINT64),
        ("setBigUint64", id::DATA_VIEW_PROTO_SET_BIGUINT64),
    ] {
        install_method(&data_view_proto, name, make_method(name, native, 2));
    }
    // §25.3.4.2 %DataView.prototype%[@@toStringTag] is "DataView" — a data
    // property (writable:false, enumerable:false, configurable:true), observed
    // by Object.prototype.toString step 9 Get. A broken prototype chain falls
    // back to "Object".
    data_view_proto.borrow_mut().insert_symbol_property(
        js_runtime::value::JsSymbol::to_string_tag().id,
        PropertyDescriptor::Data {
            value: Value::string("DataView"),
            attr: Attribute {
                writable: false,
                enumerable: false,
                configurable: true,
            },
        },
    );
    if let Some(constructor) = realm.globals.get("DataView").cloned() {
        if let Some(function) = constructor.as_function() {
            function.object.borrow_mut().insert_string_property(
                "prototype".into(),
                PropertyDescriptor::Data {
                    value: Value::object(data_view_proto.clone()),
                    attr: Attribute {
                        writable: false,
                        enumerable: false,
                        configurable: false,
                    },
                },
            );
        }
        data_view_proto.borrow_mut().insert_string_property(
            "constructor".into(),
            PropertyDescriptor::Data {
                value: constructor,
                attr: method_attr,
            },
        );
    }

    realm.iterator_proto = Some(iterator_proto);
    realm.iterator_helper_proto = Some(iterator_helper_proto);
    realm.iterator_wrapper_proto = Some(iterator_wrapper_proto);
    realm.array_iterator_proto = Some(array_iterator_proto);
    realm.string_iterator_proto = Some(string_iterator_proto);
    realm.regexp_string_iterator_proto = Some(regexp_string_iterator_proto);
    realm.map_iterator_proto = Some(map_iterator_proto);
    realm.set_iterator_proto = Some(set_iterator_proto);
    realm.map_proto = Some(map_proto);
    realm.set_proto = Some(set_proto);
    realm.weak_map_proto = Some(weak_map_proto);
    realm.weak_set_proto = Some(weak_set_proto);
    realm.typed_array_proto = Some(typed_array_proto);
    realm.typed_array_protos = typed_array_protos;
    realm.array_buffer_proto = Some(array_buffer_proto);
    realm.shared_array_buffer_proto = Some(shared_array_buffer_proto);
    realm.data_view_proto = Some(data_view_proto);
    array_values
}
