//! Array.fromAsync 状态机（阶段 2 从原 builtins.rs 机械搬出）。

use super::*;


pub fn make_from_async_element(
    interp: &Interpreter,
    state: &Rc<std::cell::RefCell<js_runtime::object::FromAsyncState>>,
    rejected: bool,
) -> Value {
    let mut element = JsFunction::new("", 0, 1);
    element.native = Some(if rejected {
        id::FROM_ASYNC_ON_REJECTED
    } else {
        id::FROM_ASYNC_ON_FULFILLED
    });
    element
        .object
        .borrow_mut()
        .remove_string_property("prototype");
    element.object.borrow_mut().proto = interp.function_prototype();
    element.from_async = Some(js_runtime::object::FromAsyncElement {
        state: state.clone(),
    });
    Value::function(element)
}

/// `Await(v)` continuation step index (mirrors `FromAsyncState::step`).
pub const FROM_ASYNC_STEP_NEXT_RESULT: u8 = 0;

pub const FROM_ASYNC_STEP_MAPPED: u8 = 1;

pub const FROM_ASYNC_STEP_ARRAY_VALUE: u8 = 2;

/// Terminal failure: AsyncIteratorClose (iterator mode only — errors from the
/// array-like path and from post-loop `A.length` Sets never close) followed
/// by the capability reject.
pub fn from_async_fail(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    state: &js_runtime::object::FromAsyncState,
    reason: Value,
    close: bool,
) {
    if close && state.async_iter {
        // AsyncIteratorClose: Get "return" (observable), call it if callable;
        // any abrupt close result is superseded by the original reason.
        if let Ok(Some(return_method)) =
            interp.get_optional_method(module, &state.iterator, Value::string("return"))
        {
            let _ = interp.call_value(module, return_method, Vec::new(), state.iterator.clone());
        }
    }
    let _ = interp.call_value(
        module,
        state.reject.clone(),
        vec![reason],
        Value::undefined(),
    );
}

/// Attach the resume elements to `PromiseResolve(%Promise%, value)`.
pub fn from_async_await(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    state: &Rc<std::cell::RefCell<js_runtime::object::FromAsyncState>>,
    value: Value,
    step: u8,
) -> Result<(), InterpError> {
    {
        let mut st = state.borrow_mut();
        st.step = step;
    }
    let promise_ctor = interp
        .promise_constructor()
        .ok_or_else(|| InterpError::Internal("%Promise% not wired".into()))?;
    // PromiseResolve(%Promise%, value): Get(%Promise%, "resolve") then Call.
    let resolve = interp.get_property_value(
        module,
        &promise_ctor,
        &Value::string("resolve"),
        &promise_ctor,
    )?;
    let awaited = interp.call_value(module, resolve, vec![value], promise_ctor.clone())?;
    let then = interp.get_property_value(
        module,
        &awaited,
        &Value::string("then"),
        &awaited,
    )?;
    if !interp.is_callable_value(&then)? {
        return Err(InterpError::Throw(type_error_value(
            "awaited value then is not callable",
        )));
    }
    let on_fulfilled = make_from_async_element(interp, state, false);
    let on_rejected = make_from_async_element(interp, state, true);
    interp.call_value(
        module,
        then,
        vec![on_fulfilled, on_rejected],
        awaited,
    )?;
    Ok(())
}

/// One unit of synchronous progress: perform the next non-await operation of
/// iteration k (array-like Get, or the iterator `next()` call), attach the
/// resume elements to the promised value, and return. Called from the
/// prologue and from every resume that advances an iteration. Returns
/// `Err` only for internal (non-throw) interpreter errors; user-code abrupt
/// completions reject the result promise here.
pub fn from_async_advance(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    state: &Rc<std::cell::RefCell<js_runtime::object::FromAsyncState>>,
) -> Result<(), InterpError> {
    // Snapshot the driver fields; the RefMut must not be held across the
    // user-code calls below.
    let (async_iter, k, len, iterator, next_method, items) = {
        let st = state.borrow();
        (
            st.async_iter,
            st.k,
            st.len,
            st.iterator.clone(),
            st.next_method.clone(),
            st.items.clone(),
        )
    };
    if !async_iter {
        if k >= len {
            return from_async_finish(interp, module, state, len);
        }
        // Array-like loop: Get(arrayLike, Pk) then Await.
        let key_value = Value::string(k.to_string());
        match interp.get_property_value(module, &items, &key_value, &items) {
            Ok(value) => from_async_await(interp, module, state, value, FROM_ASYNC_STEP_ARRAY_VALUE),
            Err(InterpError::Throw(reason)) => {
                from_async_fail_with(interp, module, state, reason);
                Ok(())
            }
            Err(error) => Err(error),
        }
    } else {
        if k >= 9007199254740991 {
            from_async_fail_with(
                interp,
                module,
                state,
                type_error_value("Array.fromAsync index limit exceeded"),
            );
            return Ok(());
        }
        match interp.call_value(module, next_method, Vec::new(), iterator) {
            Ok(next_result) => {
                from_async_await(interp, module, state, next_result, FROM_ASYNC_STEP_NEXT_RESULT)
            }
            Err(InterpError::Throw(reason)) => {
                from_async_fail_with(interp, module, state, reason);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

/// Loop-exit common case: `Set A.length = 𝔽(k)` then resolve with A. A `Set`
/// abrupt completion rejects (the iterator is already done — never closed).
pub fn from_async_finish(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    state: &Rc<std::cell::RefCell<js_runtime::object::FromAsyncState>>,
    length: usize,
) -> Result<(), InterpError> {
    let (a, resolve, reject) = {
        let st = state.borrow();
        (st.a.clone(), st.resolve.clone(), st.reject.clone())
    };
    match interp.set_property_value(
        module,
        &a,
        &Value::string("length"),
        array_length_value(length),
        &a,
    ) {
        // §23.1.2.2.1.1 step 8: Set(A, "length", 𝔽(len), true) — a REFUSED set
        // (a read-only own length) is a TypeError rejection, not a silent
        // resolve with the stale value.
        Ok(true) => {
            let _ = interp.call_value(module, resolve, vec![a], Value::undefined());
            Ok(())
        }
        Ok(false) => {
            let _ = interp.call_value(
                module,
                reject,
                vec![type_error_value("Array.fromAsync could not set length")],
                Value::undefined(),
            );
            Ok(())
        }
        Err(InterpError::Throw(reason)) => {
            let _ = interp.call_value(module, reject, vec![reason], Value::undefined());
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// `from_async_fail` with the close flag derived from the mode (array-like
/// errors never close anything).
pub fn from_async_fail_with(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    state: &Rc<std::cell::RefCell<js_runtime::object::FromAsyncState>>,
    reason: Value,
) {
    let close = state.borrow().async_iter;
    let st = state.borrow();
    from_async_fail(interp, module, &st, reason, close);
}

/// The shared Array.fromAsync resume element (the `.then` handler of every
/// internal await). `rejected` distinguishes the two attach points.
pub fn from_async_resume(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    function: &JsFunction,
    args: Vec<Value>,
    rejected: bool,
) -> Result<NativeResult, InterpError> {
    let element = function
        .from_async
        .clone()
        .ok_or_else(|| InterpError::Internal("Array.fromAsync resume lost its state".into()))?;
    let state = element.state;
    if rejected {
        // Await rejection: IfAbruptCloseAsyncIterator → close in iterator
        // mode, then reject.
        from_async_fail_with(
            interp,
            module,
            &state,
            args.into_iter().next().unwrap_or_else(Value::undefined),
        );
        return Ok(NativeResult::Value(Value::undefined()));
    }
    let value = args.into_iter().next().unwrap_or_else(Value::undefined);
    let step = state.borrow().step;
    match step {
        FROM_ASYNC_STEP_NEXT_RESULT => {
            // Awaited next(): validate the IteratorResult, check `done`, then
            // map-or-define.
            if !value.is_object() {
                // Non-object result: TypeError, iterator NOT closed.
                let st = state.borrow();
                from_async_fail(
                    interp,
                    module,
                    &st,
                    type_error_value("Array.fromAsync iterator result is not an object"),
                    false,
                );
                return Ok(NativeResult::Value(Value::undefined()));
            }
            let done = interp.get_property_value(module, &value, &Value::string("done"), &value);
            let done = match done {
                Ok(done) => done.to_boolean(),
                Err(InterpError::Throw(reason)) => {
                    from_async_fail_with(interp, module, &state, reason);
                    return Ok(NativeResult::Value(Value::undefined()));
                }
                Err(error) => return Err(error),
            };
            if done {
                let k = state.borrow().k;
                from_async_finish(interp, module, &state, k)?;
                return Ok(NativeResult::Value(Value::undefined()));
            }
            let next_value =
                match interp.get_property_value(module, &value, &Value::string("value"), &value) {
                    Ok(next_value) => next_value,
                    Err(InterpError::Throw(reason)) => {
                        from_async_fail_with(interp, module, &state, reason);
                        return Ok(NativeResult::Value(Value::undefined()));
                    }
                    Err(error) => return Err(error),
                };
            // §23.1.2.2.1.1 step 6.p: a SYNC-iterable's value is awaited even
            // without a mapper (the async-from-sync continuation contract —
            // awaits-once counts exactly one `then` call); a NATIVE async
            // iterator's value is already settled and is defined verbatim
            // (async-iterable-input-does-not-await-input).
            let (mapping, native_async) = {
                let st = state.borrow();
                (st.mapping, st.native_async)
            };
            if !native_async && !mapping {
                from_async_await(interp, module, &state, next_value, FROM_ASYNC_STEP_MAPPED)
            } else {
                from_async_map_or_define(interp, module, &state, next_value)
            }
        }
        FROM_ASYNC_STEP_ARRAY_VALUE => {
            // Awaited array-like kValue: map-or-define directly.
            from_async_map_or_define(interp, module, &state, value)
        }
        FROM_ASYNC_STEP_MAPPED => {
            // Awaited mapper result: define Pk then advance.
            if let Err(InterpError::Throw(reason)) = from_async_define(interp, module, &state, value)
            {
                from_async_fail_with(interp, module, &state, reason);
                return Ok(NativeResult::Value(Value::undefined()));
            }
            {
                let mut st = state.borrow_mut();
                st.k += 1;
            }
            from_async_advance(interp, module, &state)
        }
        _ => Err(InterpError::Internal(
            "Array.fromAsync resume in unknown state".into(),
        )),
    }?;
    Ok(NativeResult::Value(Value::undefined()))
}

/// `CreateDataPropertyOrThrow(A, Pk, value)` for the current k.
pub fn from_async_define(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    state: &Rc<std::cell::RefCell<js_runtime::object::FromAsyncState>>,
    value: Value,
) -> Result<(), InterpError> {
    let (a, k) = {
        let st = state.borrow();
        (st.a.clone(), st.k)
    };
    match create_index_data_property_or_throw(interp, module, &a, k, value) {
        Ok(()) => Ok(()),
        Err(InterpError::Throw(_)) => Err(InterpError::Throw(type_error_value(
            "Array.fromAsync could not define a property",
        ))),
        Err(error) => Err(error),
    }
}

/// The map-or-define fork shared by the iterator and array-like paths: with
/// a mapper, Call(mapper, thisArg, «value, k») then Await (resuming at the
/// MAPPED step); without, define immediately and advance.
pub fn from_async_map_or_define(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    state: &Rc<std::cell::RefCell<js_runtime::object::FromAsyncState>>,
    value: Value,
) -> Result<(), InterpError> {
    let (mapping, mapper, this_arg, k) = {
        let st = state.borrow();
        (st.mapping, st.mapper.clone(), st.this_arg.clone(), st.k)
    };
    if mapping {
        match interp.call_value(
            module,
            mapper,
            vec![value, Value::number(k as f64)],
            this_arg,
        ) {
            Ok(mapped) => from_async_await(interp, module, state, mapped, FROM_ASYNC_STEP_MAPPED),
            Err(InterpError::Throw(reason)) => {
                from_async_fail_with(interp, module, state, reason);
                Ok(())
            }
            Err(error) => Err(error),
        }
    } else {
        if let Err(InterpError::Throw(_)) = from_async_define(interp, module, state, value) {
            from_async_fail_with(
                interp,
                module,
                state,
                type_error_value("Array.fromAsync could not define a property"),
            );
            return Ok(());
        }
        {
            let mut st = state.borrow_mut();
            st.k += 1;
        }
        from_async_advance(interp, module, state)
    }
}

/// `Array.fromAsync(items [, mapfn [, thisArg]])` (spec: ArrayFromAsync).
/// Everything up to the first await runs synchronously; abrupt completions
/// anywhere reject the returned %Promise%.
pub fn array_from_async(
    interp: &mut Interpreter,
    module: &BytecodeGraph<'_>,
    this: &Value,
    args: &[Value],
) -> Result<NativeResult, InterpError> {
    let c = this.clone();
    let async_items = args.first().cloned().unwrap_or_else(Value::undefined);
    let mapper = args
        .get(1)
        .filter(|value| !value.is_undefined())
        .cloned()
        .unwrap_or_else(Value::undefined);
    let this_arg = args.get(2).cloned().unwrap_or_else(Value::undefined);
    let promise_ctor = interp
        .promise_constructor()
        .ok_or_else(|| InterpError::Internal("%Promise% not wired".into()))?;
    let (promise, resolve, reject) = new_promise_capability(interp, module, &promise_ctor)?;
    let state = Rc::new(std::cell::RefCell::new(
        js_runtime::object::FromAsyncState {
            async_iter: false,
            native_async: false,
            iterator: Value::undefined(),
            next_method: Value::undefined(),
            items: async_items.clone(),
            len: 0,
            a: Value::undefined(),
            k: 0,
            mapping: !mapper.is_undefined(),
            mapper,
            this_arg,
            resolve,
            reject,
            step: FROM_ASYNC_STEP_NEXT_RESULT,
        },
    ));
    // The synchronous prologue: any abrupt completion rejects the promise
    // (async-method semantics) instead of propagating to the caller.
    macro_rules! bail {
        ($reason:expr) => {{
            let _ = interp.call_value(
                module,
                state.borrow().reject.clone(),
                vec![$reason],
                Value::undefined(),
            );
            return Ok(NativeResult::Value(promise));
        }};
    }
    if state.borrow().mapping && !interp.is_callable_value(&state.borrow().mapper)? {
        bail!(type_error_value("Array.fromAsync mapfn is not callable"));
    }
    let is_constructor = c.as_function().is_some_and(|function| function.is_constructor);
    // Method 1: @@asyncIterator. Method 2: @@iterator (the engine's
    // GetIteratorRecord wraps a sync iterator as async-from-sync when asked
    // for an async record). Method 3: fall through to the array-like path.
    let mut iterator_record: Option<Value> = None;
    let async_method = match interp.get_property_value(
        module,
        &async_items,
        &Value::symbol(js_runtime::value::JsSymbol::async_iterator()),
        &async_items,
    ) {
        Ok(method) => method,
        Err(InterpError::Throw(reason)) => bail!(reason),
        Err(error) => return Err(error),
    };
    // GetMethod semantics: a NULLISH method (null OR undefined) counts as
    // absent — `items[Symbol.iterator] = null` still falls through to the
    // array-like path (asyncitems-iterator-null).
    if async_method.is_nullish() {
        let sync_method = match interp.get_property_value(
            module,
            &async_items,
            &Value::symbol(js_runtime::value::JsSymbol::iterator()),
            &async_items,
        ) {
            Ok(method) => method,
            Err(InterpError::Throw(reason)) => bail!(reason),
            Err(error) => return Err(error),
        };
        if !sync_method.is_nullish() {
            iterator_record = Some(match interp.get_iterator_record(
                module,
                async_items.clone(),
                false,
            ) {
                Ok(record) => crate::interp::iterator_record_value(record),
                Err(InterpError::Throw(reason)) => bail!(reason),
                Err(error) => return Err(error),
            });
        }
    } else {
        iterator_record = Some(
            match interp.get_iterator_record(module, async_items.clone(), true) {
                Ok(record) => crate::interp::iterator_record_value(record),
                Err(InterpError::Throw(reason)) => bail!(reason),
                Err(error) => return Err(error),
            },
        );
    }
    if let Some(record) = iterator_record {
        // Iterator paths: Construct(C) with no arguments (or ArrayCreate(0)).
        let a = if is_constructor {
            match interp.construct_value(module, c.clone(), Vec::new(), c.clone()) {
                Ok(a) => a,
                Err(InterpError::Throw(reason)) => bail!(reason),
                Err(error) => return Err(error),
            }
        } else {
            array_create_with_length(interp, 0)?
        };
        let (iterator, next_method) = match interp.iter_record_snapshot(&record) {
            Ok(snapshot) => (snapshot.iterator, snapshot.next_method),
            Err(InterpError::Throw(reason)) => bail!(reason),
            Err(error) => return Err(error),
        };
        // @@asyncIterator: native async — its values are settled verbatim;
        // a @@iterator record awaits each value (async-from-sync contract).
        let native_async = !async_method.is_nullish();
        {
            let mut st = state.borrow_mut();
            st.async_iter = true;
            st.native_async = native_async;
            st.iterator = iterator;
            st.next_method = next_method;
            st.a = a;
        }
    } else {
        // Array-like path: ToObject + LengthOfArrayLike + Construct(C, len).
        let object = match interp.to_object_value(&async_items) {
            Ok(object) => object,
            Err(InterpError::Throw(reason)) => bail!(reason),
            Err(error) => return Err(error),
        };
        let length = match interp.get_property_value(
            module,
            &object,
            &Value::string("length"),
            &object,
        ) {
            Ok(length) => length,
            Err(InterpError::Throw(reason)) => bail!(reason),
            Err(error) => return Err(error),
        };
        let len = match interp.to_length_value(module, length) {
            Ok(len) => len,
            Err(InterpError::Throw(reason)) => bail!(reason),
            Err(error) => return Err(error),
        };
        let a = if is_constructor {
            match interp.construct_value(
                module,
                c.clone(),
                vec![array_length_value(len)],
                c.clone(),
            ) {
                Ok(a) => a,
                Err(InterpError::Throw(reason)) => bail!(reason),
                Err(error) => return Err(error),
            }
        } else {
            // ArrayCreate(len) throws RangeError above 2^32 - 1.
            if len > u32::MAX as usize {
                bail!(range_error_value("Array length exceeds 2^32 - 1"));
            }
            array_create_with_length(interp, len)?
        };
        {
            let mut st = state.borrow_mut();
            st.items = object;
            st.len = len;
            st.a = a;
        }
    }
    from_async_advance(interp, module, &state)?;
    Ok(NativeResult::Value(promise))
}
