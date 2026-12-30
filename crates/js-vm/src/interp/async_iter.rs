//! 迭代器协议 + Promise 组合器 + await 挂起/恢复域（阶段 3 从原 interp.rs 机械搬出）



use super::*;



impl Interpreter {

    pub(crate) fn get_iterator_record(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterable: Value,
        is_async: bool,
    ) -> Result<IteratorRecord, InterpError> {
        // ECMA-262 GetIterator / GetIteratorFromMethod. The `Symbol.iterator`
        // (or `Symbol.asyncIterator`) lookup is fully observable: there is no
        // intrinsic fast path keyed on the value being an Array or String. A
        // user override on the value or its prototype chain is honoured; an
        // absent or non-callable method yields a TypeError ("not iterable").
        // Realm bootstrap installs `%ArrayPrototype%[@@iterator]` /
        // `%StringPrototype%[@@iterator]` so ordinary arrays and strings remain
        // iterable; deleting that builtin makes them correctly non-iterable.
        if let ValueData::Generator(inner) = iterable.data() {
            let inner_is_async = inner.borrow().is_async;
            if !is_async && inner_is_async {
                return Err(InterpError::Throw(type_error(
                    "value is not synchronously iterable",
                )));
            }
            // A generator object is its own iterator (its `next`/`return`/
            // `throw` are exposed as bound native methods), so we do not call
            // `Symbol.iterator` on it.
            let iterator = iterable.clone();
            let next_method =
                self.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
            return Ok(IteratorRecord {
                iterator,
                next_method,
                done: false,
                async_from_sync: is_async && !inner_is_async,
            });
        }

        // null/undefined are not iterable: raise the spec-shaped TypeError.
        // A primitive STRING is boxed via ToObject and its wrapper is then
        // linked to the realm's `%StringPrototype%`, so `Symbol.iterator`
        // resolves through the proper prototype chain (the @@iterator builtin
        // lives on `%StringPrototype%`, not `%ObjectPrototype%`) and the string
        // iterator combines valid surrogate pairs while preserving lone
        // surrogates. Other primitives (number/boolean/symbol/
        // bigint) are left unboxed: they have no `@@iterator`, so the method
        // lookup raises "not iterable" directly (a catchable TypeError, matching
        // `assert.throws(TypeError, () => [,] = true)`).
        if matches!(iterable.data(), ValueData::Null | ValueData::Undefined) {
            return Err(InterpError::Throw(type_error("value is not iterable")));
        }
        let iterable = match iterable.data() {
            ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(..) => iterable,
            ValueData::String(_) => {
                // `to_object` boxes the string and links it to
                // `%StringPrototype%` (its wrapper `[[Prototype]]`).
                crate::builtins::to_object(&iterable, &self.ctx.realm.borrow())?
            }
            _ => iterable,
        };

        let (method, async_from_sync) = if is_async {
            match self.get_optional_method(
                modules,
                &iterable,
                Value::symbol(js_runtime::value::JsSymbol::async_iterator()),
            )? {
                Some(method) => (method, false),
                None => (
                    self.get_required_method(
                        modules,
                        &iterable,
                        Value::symbol(js_runtime::value::JsSymbol::iterator()),
                    )?,
                    true,
                ),
            }
        } else {
            (
                self.get_required_method(
                    modules,
                    &iterable,
                    Value::symbol(js_runtime::value::JsSymbol::iterator()),
                )?,
                false,
            )
        };
        self.iterator_from_method(modules, iterable, method, async_from_sync)
    }

    /// GetIteratorFromMethod uses the method that GetMethod already returned.
    /// Looking up a symbol again would run an accessor twice.
    pub(crate) fn iterator_from_method(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterable: Value,
        method: Value,
        async_from_sync: bool,
    ) -> Result<IteratorRecord, InterpError> {
        let iterator = self.call_value(modules, method, Vec::new(), iterable)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator method returned a non-object",
            )));
        }
        let next_method =
            self.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
        Ok(IteratorRecord {
            iterator,
            next_method,
            done: false,
            async_from_sync,
        })
    }

    /// Collect a synchronous iterable when `@@iterator` is present, otherwise
    /// return `None` so callers can perform their spec-defined array-like
    /// fallback. Iterator acquisition and every `next`/`done`/`value` read are
    /// observable; an abrupt value read closes the iterator before propagating.
    pub(crate) fn iterable_to_list_if_present(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterable: Value,
    ) -> Result<Option<Vec<Value>>, InterpError> {
        self.iterable_to_mapped_list_if_present(modules, iterable, None)
    }

    /// Array.from's iterable path. Mapping is deliberately interleaved with
    /// IteratorStep/IteratorValue so an abrupt mapper closes even an infinite
    /// iterator immediately; collecting first would never reach the mapper.
    pub(crate) fn iterable_to_mapped_list_if_present(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterable: Value,
        mapping: Option<(Value, Value)>,
    ) -> Result<Option<Vec<Value>>, InterpError> {
        let Some(method) = self.get_optional_method(
            modules,
            &iterable,
            Value::symbol(js_runtime::value::JsSymbol::iterator()),
        )?
        else {
            return Ok(None);
        };
        let iterator = self.call_value(modules, method, Vec::new(), iterable)?;
        if !iterator.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator method returned a non-object",
            )));
        }
        let next_method =
            self.get_property_value(modules, &iterator, &Value::string("next"), &iterator)?;
        let record = iterator_record_value(IteratorRecord {
            iterator,
            next_method,
            done: false,
            async_from_sync: false,
        });
        let mut values = Vec::new();
        loop {
            let Some(mut value) = self.iterator_step_value(modules, &record)? else {
                return Ok(Some(values));
            };
            if let Some((mapper, this_arg)) = &mapping {
                value = match self.call_value(
                    modules,
                    mapper.clone(),
                    vec![value, Value::number(values.len() as f64)],
                    this_arg.clone(),
                ) {
                    Ok(value) => value,
                    Err(error) => {
                        self.iterator_close_on_abrupt(modules, &record);
                        return Err(error);
                    }
                };
            }
            values.push(value);
        }
    }

    /// ECMA-262 IteratorToList for a required synchronous iterable. Unlike the
    /// optional array-like helper above, an absent `@@iterator` is a TypeError.
    /// Every abrupt completion after iterator acquisition closes the iterator
    /// while preserving the original completion.
    pub(crate) fn iterable_to_list(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterable: Value,
    ) -> Result<Vec<Value>, InterpError> {
        let record = self.get_iterator_record(modules, iterable, false)?;
        let record = iterator_record_value(record);
        let mut values = Vec::new();
        loop {
            let result = match self.iterator_step(modules, &record) {
                Ok(Some(result)) => result,
                Ok(None) => return Ok(values),
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            };
            match self.iterator_value(modules, &result) {
                Ok(value) => values.push(value),
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            }
        }
    }

    /// ECMA-262 PerformPromiseAll for the intrinsic `%Promise%` constructor.
    /// Iteration, PromiseResolve and reaction registration are interleaved in
    /// source order; any abrupt completion after iterator acquisition closes
    /// the iterator and rejects the already-created result capability.
    pub(crate) fn perform_promise_all(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        iterable: Value,
    ) -> Result<Value, InterpError> {
        use js_runtime::object::{PromiseAllResolveElement, PromiseAllResolveState};

        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let iterator = match self.get_iterator_record(modules, iterable, false) {
            Ok(iterator) => iterator_record_value(iterator),
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let aggregate = Rc::new(RefCell::new(PromiseAllResolveState {
            values: Vec::new(),
            already_called: Vec::new(),
            remaining: 1,
            resolve: capability_resolve,
        }));

        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.iterator_close_on_abrupt(modules, &iterator);
            this.call_value(
                modules,
                capability_reject.clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };

        loop {
            let next = match self.iterator_step(modules, &iterator) {
                Ok(next) => next,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let Some(next) = next else {
                let completed = {
                    let mut state = aggregate.borrow_mut();
                    state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                        InterpError::Internal("Promise.all remaining count underflowed".into())
                    })?;
                    (state.remaining == 0).then(|| state.values.clone())
                };
                if let Some(values) = completed {
                    let array = make_array(values, self.array_prototype());
                    if let Err(error) = self.call_value(
                        modules,
                        aggregate.borrow().resolve.clone(),
                        vec![array],
                        Value::undefined(),
                    ) {
                        match error {
                            InterpError::Throw(reason) => {
                                self.call_value(
                                    modules,
                                    capability_reject.clone(),
                                    vec![reason],
                                    Value::undefined(),
                                )?;
                            }
                            error => return Err(error),
                        }
                    }
                }
                return Ok(result);
            };
            let value = match self.iterator_value(modules, &next) {
                Ok(value) => value,
                Err(InterpError::Throw(reason)) => {
                    // IteratorValue abrupt: mark [[Done]] so the enclosing
                    // cleanup skips `return()` (spec Promise.any/all/allSettled/
                    // race: "If nextValue is an abrupt completion, set
                    // iteratorRecord.[[Done]] to true"). Matches the pinned
                    // Test262 iter-*-err-no-close close-skip semantics.
                    self.mark_iter_done(&iterator);
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let index = {
                let mut state = aggregate.borrow_mut();
                let index = state.values.len();
                state.values.push(Value::undefined());
                state.already_called.push(false);
                state.remaining = state.remaining.checked_add(1).ok_or_else(|| {
                    InterpError::Internal("Promise.all remaining count overflowed".into())
                })?;
                index
            };
            let mut resolve_element = JsFunction::new("", 0, 1);
            resolve_element.native = Some(crate::builtins::id::PROMISE_ALL_RESOLVE_ELEMENT);
            resolve_element
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            resolve_element.object.borrow_mut().proto = self.function_prototype();
            resolve_element.promise_all_resolve = Some(PromiseAllResolveElement {
                state: aggregate.clone(),
                index,
            });
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => return reject_abrupt(self, type_error("Promise then is not callable")),
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![Value::function(resolve_element), capability_reject.clone()],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
    }

    pub(crate) fn perform_promise_all_settled(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        iterable: Value,
    ) -> Result<Value, InterpError> {
        use js_runtime::object::{PromiseAllSettledElement, PromiseAllSettledState};

        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let iterator = match self.get_iterator_record(modules, iterable, false) {
            Ok(iterator) => iterator_record_value(iterator),
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let aggregate = Rc::new(RefCell::new(PromiseAllSettledState {
            values: Vec::new(),
            already_called: Vec::new(),
            remaining: 1,
            resolve: capability_resolve,
        }));

        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.iterator_close_on_abrupt(modules, &iterator);
            this.call_value(
                modules,
                capability_reject.clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };

        loop {
            let next = match self.iterator_step(modules, &iterator) {
                Ok(next) => next,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let Some(next) = next else {
                let completed = {
                    let mut state = aggregate.borrow_mut();
                    state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                        InterpError::Internal("Promise.allSettled remaining underflowed".into())
                    })?;
                    (state.remaining == 0).then(|| state.values.clone())
                };
                if let Some(values) = completed {
                    let array = make_array(values, self.array_prototype());
                    if let Err(error) = self.call_value(
                        modules,
                        aggregate.borrow().resolve.clone(),
                        vec![array],
                        Value::undefined(),
                    ) {
                        match error {
                            InterpError::Throw(reason) => {
                                self.call_value(
                                    modules,
                                    capability_reject.clone(),
                                    vec![reason],
                                    Value::undefined(),
                                )?;
                            }
                            error => return Err(error),
                        }
                    }
                }
                return Ok(result);
            };
            let value = match self.iterator_value(modules, &next) {
                Ok(value) => value,
                Err(InterpError::Throw(reason)) => {
                    // IteratorValue abrupt: mark [[Done]] so the enclosing
                    // cleanup skips `return()` (spec Promise.any/all/allSettled/
                    // race: "If nextValue is an abrupt completion, set
                    // iteratorRecord.[[Done]] to true"). Matches the pinned
                    // Test262 iter-*-err-no-close close-skip semantics.
                    self.mark_iter_done(&iterator);
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let index = {
                let mut state = aggregate.borrow_mut();
                let index = state.values.len();
                state.values.push(Value::undefined());
                state.already_called.push(false);
                state.remaining = state.remaining.checked_add(1).ok_or_else(|| {
                    InterpError::Internal("Promise.allSettled remaining overflowed".into())
                })?;
                index
            };
            // Both the resolve AND reject elements settle the shared values list
            // with a {status, value|reason} record; allSettled NEVER rejects early
            // on an element rejection.
            let mut all_settled_resolve = JsFunction::new("", 0, 1);
            all_settled_resolve.native =
                Some(crate::builtins::id::PROMISE_ALL_SETTLED_RESOLVE_ELEMENT);
            all_settled_resolve
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            all_settled_resolve.object.borrow_mut().proto = self.function_prototype();
            all_settled_resolve.promise_all_settled = Some(PromiseAllSettledElement {
                state: aggregate.clone(),
                index,
            });
            let mut reject_element = JsFunction::new("", 0, 1);
            reject_element.native = Some(crate::builtins::id::PROMISE_ALL_SETTLED_REJECT_ELEMENT);
            reject_element
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            reject_element.object.borrow_mut().proto = self.function_prototype();
            reject_element.promise_all_settled = Some(PromiseAllSettledElement {
                state: aggregate.clone(),
                index,
            });
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => return reject_abrupt(self, type_error("Promise then is not callable")),
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![
                    Value::function(all_settled_resolve),
                    Value::function(reject_element),
                ],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
    }

    pub(crate) fn perform_promise_race(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        iterable: Value,
    ) -> Result<Value, InterpError> {
        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let iterator = match self.get_iterator_record(modules, iterable, false) {
            Ok(iterator) => iterator_record_value(iterator),
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.iterator_close_on_abrupt(modules, &iterator);
            this.call_value(
                modules,
                capability_reject.clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };
        loop {
            let next = match self.iterator_step(modules, &iterator) {
                Ok(next) => next,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let Some(next) = next else {
                return Ok(result);
            };
            let value = match self.iterator_value(modules, &next) {
                Ok(value) => value,
                Err(InterpError::Throw(reason)) => {
                    // IteratorValue abrupt: mark [[Done]] so the enclosing
                    // cleanup skips `return()` (spec Promise.any/all/allSettled/
                    // race: "If nextValue is an abrupt completion, set
                    // iteratorRecord.[[Done]] to true"). Matches the pinned
                    // Test262 iter-*-err-no-close close-skip semantics.
                    self.mark_iter_done(&iterator);
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => return reject_abrupt(self, type_error("Promise then is not callable")),
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![capability_resolve.clone(), capability_reject.clone()],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
    }

    /// PerformPromiseAllKeyed (await-dictionary): the keyed counterpart of
    /// `Promise.all`/`allSettled`. Instead of an iterator, the enumerable own
    /// keys of `promises` (in `[[OwnPropertyKeys]]` order) each get one entry;
    /// the fulfilled result is a null-prototype object mapping key → settled
    /// value (or `{status, value|reason}` for the settled variant). For the
    /// `all` variant the capability reject is passed as the onRejected handler
    /// directly (first rejection wins); the settled variant mints a reject
    /// element so every element settles.
    pub(crate) fn perform_promise_all_keyed(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        promises: Value,
        settled_variant: bool,
    ) -> Result<Value, InterpError> {
        use js_runtime::object::{PromiseAllKeyedElement, PromiseAllKeyedState};

        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        if !promises.is_object() {
            let reason = type_error("Promise.allKeyed requires an object argument");
            self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
            return Ok(result);
        }
        let capability_resolve = Rc::new(capability_resolve);
        let capability_reject = Rc::new(capability_reject);
        let aggregate = Rc::new(RefCell::new(PromiseAllKeyedState {
            keys: Vec::new(),
            values: Vec::new(),
            already_called: Vec::new(),
            remaining: 1,
            resolve: (*capability_resolve).clone(),
            settled_variant,
        }));

        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.call_value(
                modules,
                (*capability_reject).clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };

        let all_keys = match self.own_property_keys(modules, &promises) {
            Ok(keys) => keys,
            Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
            Err(error) => return Err(error),
        };
        for key in all_keys {
            // [[GetOwnProperty]] + enumerability: absent and non-enumerable
            // own keys are skipped, but both internal-method calls stay
            // observable (Proxy traps).
            let Some(descriptor) = (match self.get_own_property(modules, &promises, &key) {
                Ok(descriptor) => descriptor,
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            }) else {
                continue;
            };
            let enumerable = match &descriptor {
                js_runtime::object::PropertyDescriptor::Data { attr, .. } => attr.enumerable,
                js_runtime::object::PropertyDescriptor::Accessor { attr, .. } => attr.enumerable,
            };
            if !enumerable {
                continue;
            }
            let key_value = key.to_value();
            let property_value =
                match self.get_property_value(modules, &promises, &key_value, &promises) {
                    Ok(value) => value,
                    Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                    Err(error) => return Err(error),
                };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![property_value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            let index = {
                let mut state = aggregate.borrow_mut();
                let index = state.values.len();
                state.keys.push(key_value);
                state.values.push(Value::undefined());
                state.already_called.push(false);
                state.remaining = state.remaining.checked_add(1).ok_or_else(|| {
                    InterpError::Internal("Promise.allKeyed remaining count overflowed".into())
                })?;
                index
            };
            let make_element = |rejected: bool| {
                let mut element = JsFunction::new("", 0, 1);
                element.native = Some(if rejected {
                    crate::builtins::id::PROMISE_ALL_KEYED_REJECTED
                } else {
                    crate::builtins::id::PROMISE_ALL_KEYED_FULFILLED
                });
                element
                    .object
                    .borrow_mut()
                    .remove_string_property("prototype");
                element.object.borrow_mut().proto = self.function_prototype();
                element.promise_all_keyed = Some(PromiseAllKeyedElement {
                    state: aggregate.clone(),
                    index,
                    rejected,
                });
                Value::function(element)
            };
            let on_fulfilled = make_element(false);
            let on_rejected = if settled_variant {
                make_element(true)
            } else {
                (*capability_reject).clone()
            };
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => {
                    return reject_abrupt(self, type_error("Promise then is not callable"))
                }
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![on_fulfilled, on_rejected],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
        let completed = {
            let mut state = aggregate.borrow_mut();
            state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                InterpError::Internal("Promise.allKeyed remaining count underflowed".into())
            })?;
            (state.remaining == 0)
                .then(|| (state.keys.clone(), state.values.clone()))
        };
        if let Some((keys, values)) = completed {
            let entries = keys.into_iter().zip(values).collect();
            let keyed_result = crate::builtins::make_keyed_result_object(entries);
            if let Err(error) = self.call_value(
                modules,
                (*capability_resolve).clone(),
                vec![keyed_result],
                Value::undefined(),
            ) {
                match error {
                    InterpError::Throw(reason) => {
                        self.call_value(
                            modules,
                            (*capability_reject).clone(),
                            vec![reason],
                            Value::undefined(),
                        )?;
                    }
                    error => return Err(error),
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn perform_promise_any(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        iterable: Value,
    ) -> Result<Value, InterpError> {
        use js_runtime::object::{PromiseAnyElement, PromiseAnyState};

        let (result, capability_resolve, capability_reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let promise_resolve = match self.get_property_value(
            modules,
            &constructor,
            &Value::string("resolve"),
            &constructor,
        ) {
            Ok(resolve) if self.is_callable_value(&resolve)? => resolve,
            Ok(_) => {
                let reason = type_error("Promise constructor resolve is not callable");
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let iterator = match self.get_iterator_record(modules, iterable, false) {
            Ok(iterator) => iterator_record_value(iterator),
            Err(InterpError::Throw(reason)) => {
                self.call_value(modules, capability_reject, vec![reason], Value::undefined())?;
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let aggregate = Rc::new(RefCell::new(PromiseAnyState {
            errors: Vec::new(),
            already_called: Vec::new(),
            remaining: 1,
            reject: capability_reject.clone(),
            resolve: capability_resolve.clone(),
            result: obj_as_object(&result)
                .cloned()
                .ok_or_else(|| InterpError::Internal("Promise.any result not an object".into()))?,
        }));

        let reject_abrupt = |this: &mut Self, reason: Value| -> Result<Value, InterpError> {
            this.iterator_close_on_abrupt(modules, &iterator);
            this.call_value(
                modules,
                capability_reject.clone(),
                vec![reason],
                Value::undefined(),
            )?;
            Ok(result.clone())
        };

        loop {
            let next = match self.iterator_step(modules, &iterator) {
                Ok(next) => next,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let Some(next) = next else {
                let completed = {
                    let mut state = aggregate.borrow_mut();
                    state.remaining = state.remaining.checked_sub(1).ok_or_else(|| {
                        InterpError::Internal("Promise.any remaining underflowed".into())
                    })?;
                    (state.remaining == 0).then(|| state.errors.clone())
                };
                if let Some(errors) = completed {
                    let aggregate_error = crate::builtins::aggregate_error_create(
                        self,
                        modules,
                        &[make_array(errors, self.array_prototype())],
                        crate::builtins::active_error_prototype("AggregateError"),
                    )?;
                    if let Err(error) = self.call_value(
                        modules,
                        aggregate.borrow().reject.clone(),
                        vec![aggregate_error],
                        Value::undefined(),
                    ) {
                        match error {
                            InterpError::Throw(reason) => {
                                // Already rejecting — ignore a second throw.
                                let _ = reason;
                            }
                            error => return Err(error),
                        }
                    }
                }
                return Ok(result);
            };
            let value = match self.iterator_value(modules, &next) {
                Ok(value) => value,
                Err(InterpError::Throw(reason)) => {
                    // IteratorValue abrupt: mark [[Done]] so the enclosing
                    // cleanup skips `return()` (spec Promise.any/all/allSettled/
                    // race: "If nextValue is an abrupt completion, set
                    // iteratorRecord.[[Done]] to true"). Matches the pinned
                    // Test262 iter-*-err-no-close close-skip semantics.
                    self.mark_iter_done(&iterator);
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let next_promise = match self.call_value(
                modules,
                promise_resolve.clone(),
                vec![value],
                constructor.clone(),
            ) {
                Ok(promise) => promise,
                Err(InterpError::Throw(reason)) => {
                    return reject_abrupt(self, reason);
                }
                Err(error) => return Err(error),
            };
            let index = {
                let mut state = aggregate.borrow_mut();
                let index = state.errors.len();
                state.errors.push(Value::undefined());
                state.already_called.push(false);
                state.remaining = state.remaining.checked_add(1).ok_or_else(|| {
                    InterpError::Internal("Promise.any remaining overflowed".into())
                })?;
                index
            };
            // `any` resolve element: first fulfillment wins. Per spec
            // PerformPromiseAny step q the onFulfilled handler IS the
            // The resolve element (spec CreatePromiseAnyResolveElementFunction):
            // the first fulfillment wins by calling the capability resolve, and
            // an abrupt completion from it is forwarded to the capability
            // reject. The reject element is a fresh [[AlreadyCalled]]-guarded
            // accumulator.
            let mut resolve_element = JsFunction::new("", 0, 1);
            resolve_element.native = Some(crate::builtins::id::PROMISE_ANY_RESOLVE_ELEMENT);
            resolve_element
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            resolve_element.object.borrow_mut().proto = self.function_prototype();
            resolve_element.promise_any = Some(PromiseAnyElement {
                state: aggregate.clone(),
                index,
            });
            let mut reject_element = JsFunction::new("", 0, 1);
            reject_element.native = Some(crate::builtins::id::PROMISE_ANY_REJECT_ELEMENT);
            reject_element
                .object
                .borrow_mut()
                .remove_string_property("prototype");
            reject_element.object.borrow_mut().proto = self.function_prototype();
            reject_element.promise_any = Some(PromiseAnyElement {
                state: aggregate.clone(),
                index,
            });
            let then = match self.get_property_value(
                modules,
                &next_promise,
                &Value::string("then"),
                &next_promise,
            ) {
                Ok(then) if self.is_callable_value(&then)? => then,
                Ok(_) => return reject_abrupt(self, type_error("Promise then is not callable")),
                Err(InterpError::Throw(reason)) => return reject_abrupt(self, reason),
                Err(error) => return Err(error),
            };
            if let Err(error) = self.call_value(
                modules,
                then,
                vec![
                    Value::function(resolve_element),
                    Value::function(reject_element),
                ],
                next_promise,
            ) {
                match error {
                    InterpError::Throw(reason) => return reject_abrupt(self, reason),
                    error => return Err(error),
                }
            }
        }
    }

    pub(crate) fn perform_promise_try(
        &mut self,
        modules: &BytecodeGraph<'_>,
        constructor: Value,
        args: Vec<Value>,
    ) -> Result<Value, InterpError> {
        // Promise.try(callback, ...args): NewPromiseCapability(C), then
        // Call(callback, undefined, « ...args »); a returned Promise is awaited,
        // an abrupt completion is rejected, and the resolved value fulfills.
        let mut args = args.into_iter();
        let callback = args.next().unwrap_or_else(Value::undefined);
        let extra: Vec<Value> = args.collect();
        let (result, _resolve, _reject) =
            crate::builtins::new_promise_capability(self, modules, &constructor)?;
        let result_handle = obj_as_object(&result)
            .cloned()
            .ok_or_else(|| InterpError::Internal("Promise.try result not an object".into()))?;
        match self.call_value(modules, callback, extra, Value::undefined()) {
            Ok(value) => crate::builtins::resolve_promise(self, modules, result_handle, value)?,
            Err(InterpError::Throw(reason)) => {
                crate::builtins::reject_promise(self, result_handle, reason)
            }
            Err(error) => return Err(error),
        }
        Ok(result)
    }

    /// Wrap a sync `IteratorRecord` (the `Symbol.iterator` fallback of a `for
    /// await` iterable, or a sync generator iterated by `for await`) into an
    /// Async-from-Sync iterator so the loop body observes a uniform async
    /// iterator whose `.next()` returns the continuation Promise. Returns a
    /// fresh OUTER record whose `iterator`/`next_method` point at the wrapper;
    /// `async_from_sync` is false on the outer record because the wrapper — not
    /// a flag — now owns the value-unwrap (no `AwaitIfAsyncFromSync` needed).
    pub(crate) fn wrap_async_from_sync(
        &mut self,
        modules: &BytecodeGraph<'_>,
        sync_record: IteratorRecord,
    ) -> Result<IteratorRecord, InterpError> {
        let proto = self.async_from_sync_prototype().ok_or_else(|| {
            InterpError::Internal("%AsyncFromSyncIteratorPrototype% not bootstrapped".into())
        })?;
        let wrapper = crate::builtins::make_async_from_sync_iterator(proto, sync_record);
        let next_method =
            self.get_property_value(modules, &wrapper, &Value::string("next"), &wrapper)?;
        Ok(IteratorRecord {
            iterator: wrapper,
            next_method,
            done: false,
            async_from_sync: false,
        })
    }

    // ---- IteratorRecord primitives (ECMA-262 §7.4) --------------------------
    //
    // The bytecode iterator opcodes (`IterStep`, `IterValue`, `IterCollect`,
    // `IterClose`) and the legacy `IterNext` share these helpers. They operate
    // on an *opaque* `IteratorRecord` Value: an object whose
    // `data.iterator_record()` slot holds the canonical record. Mutations to the
    // record's `done` flag are visible to every holder of the same Value,
    // because the underlying `JsObject` is a shared `Rc<RefCell<ObjectData>>`.
    //
    // The record object is created by [`iterator_record_value`] and pushed by
    // `GetIterator`; it is never copied across opcodes.

    /// Read a snapshot of the `IteratorRecord` stored inside an opaque
    /// iterRecord Value. The record is `Clone` (plain `Value`s plus flags), so
    /// cloning is cheap and avoids holding a `RefCell` borrow across further
    /// interpreter calls (which may mutate the same object).
    pub(crate) fn iter_record_snapshot(
        &self,
        record_value: &Value,
    ) -> Result<js_runtime::value::IteratorRecord, InterpError> {
        let handle = obj_as_object(record_value)
            .ok_or_else(|| InterpError::Internal("iterRecord value is not an object".into()))?;
        let b = handle
            .try_borrow()
            .map_err(|_| InterpError::Internal("iterRecord borrowed recursively".into()))?;
        b.iterator_record().cloned().ok_or_else(|| {
            InterpError::Internal("iterRecord value has no Iterator Record slot".into())
        })
    }

    /// IteratorComplete: observe `result.done` via an ordinary Get. Spec does
    /// not require ToBoolean here — the caller does.
    pub(crate) fn iterator_complete(
        &mut self,
        modules: &BytecodeGraph<'_>,
        result: &Value,
    ) -> Result<Value, InterpError> {
        self.get_property_value(modules, result, &Value::string("done"), result)
    }

    /// IteratorValue: observe `result.value` via an ordinary Get.
    pub(crate) fn iterator_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        result: &Value,
    ) -> Result<Value, InterpError> {
        self.get_property_value(modules, result, &Value::string("value"), result)
    }

    /// Drive `record.nextMethod(record.iterator())` and validate the result is an
    /// object (IteratorNext). On a non-object result the record is marked done
    /// (so no further `next` is issued) and a TypeError is raised, matching the
    /// spec's IfAbruptCloseIterator-ish handling baked into IteratorStep.
    pub(crate) fn iterator_call_next(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record_value: &Value,
    ) -> Result<Value, InterpError> {
        let (iterator, next_method, done) = {
            let record = self.iter_record_snapshot(record_value)?;
            (
                record.iterator.clone(),
                record.next_method.clone(),
                record.done,
            )
        };
        if done {
            // Spec: once [[Done]] is true no further next is issued. Return a
            // synthesized done result for callers that still want an object.
            return Ok(iter_result(Value::undefined(), true));
        }
        if !next_method.is_function() {
            // Mark done so we stop calling next, then raise.
            self.mark_iter_done(record_value);
            return Err(InterpError::Throw(type_error(
                "iterator.next is not callable",
            )));
        }
        let result = match self.call_value(modules, next_method, Vec::new(), iterator) {
            Ok(r) => r,
            // An abrupt completion from `next()` marks the iterator [[Done]]
            // before propagating. The enclosing destructuring / for-of cleanup
            // (`IteratorClose`) is then a no-op, so `return` is NOT invoked —
            // matching the pinned Test262 "close-skip" semantics where an abrupt
            // iteration completion does not call `return`.
            Err(e) => {
                self.mark_iter_done(record_value);
                return Err(e);
            }
        };
        if !result.is_object() {
            self.mark_iter_done(record_value);
            return Err(InterpError::Throw(type_error(
                "iterator result is not an object",
            )));
        }
        Ok(result)
    }

    /// Mark the iterRecord's `[[Done]]` flag true. Used on exhaustion and on
    /// the abrupt paths where the spec forbids any further `next` call.
    pub(crate) fn mark_iter_done(&self, record_value: &Value) {
        if let Some(handle) = obj_as_object(record_value) {
            if let Some(record) = handle.borrow_mut().iterator_record_mut() {
                record.done = true;
            }
        }
    }

    /// IteratorStep (the opcode body). Returns `Some(result)` for a live result
    /// object, or `None` when the iterator is exhausted (push `false`).
    pub(crate) fn iterator_step(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record_value: &Value,
    ) -> Result<Option<Value>, InterpError> {
        // Fast path: [[Done]] already true → do not call next.
        if self.iter_record_snapshot(record_value)?.done {
            return Ok(None);
        }
        let result = self.iterator_call_next(modules, record_value)?;
        // iterator_call_next may have synthesized a done result for a record
        // already marked done; treat it as exhausted.
        let done_val = match self.iterator_complete(modules, &result) {
            Ok(done) => done,
            // An abrupt completion from reading `next().done` marks the record
            // [[Done]] (spec IteratorStep step b: "If next is an abrupt
            // completion, set iteratorRecord.[[Done]] to true"). The enclosing
            // cleanup then skips `return()` — matching the pinned Test262
            // "close-skip" semantics (iter-step-err-no-close).
            Err(error) => {
                self.mark_iter_done(record_value);
                return Err(error);
            }
        };
        if is_truthy(&done_val) {
            self.mark_iter_done(record_value);
            Ok(None)
        } else {
            Ok(Some(result))
        }
    }

    /// IteratorStepValue. A failure while reading the result's value ends
    /// iteration just like a failure in next() or in the done getter.
    pub(crate) fn iterator_step_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let Some(result) = self.iterator_step(modules, record)? else {
            return Ok(None);
        };
        self.iterator_value(modules, &result).map(Some).inspect_err(|_| {
            self.mark_iter_done(record);
        })
    }

    /// IteratorClose (ECMA-262 §7.4.6), with completion precedence.
    ///
    /// * `completion` — when `Some(Throw(_))`, the frame is already unwinding
    ///   from an abrupt `throw` completion. If `return()` itself raises, the
    ///   *original* throw wins and the new error is suppressed (per spec). A
    ///   `Return` or `None` (normal) completion does NOT suppress: the spec
    ///   still calls `return()` for a return completion, but lets any error
    ///   from it propagate, and a normal close reports the not-an-object error.
    ///
    /// * `from_normal` — hints whether this close is on the normal-completion
    ///   path; the spec calls `return` with the normal value. We currently pass
    ///   the value to `return()` only on the explicit-return path (used by
    ///   `yield*` Return completion); plain `IterClose` passes no argument.
    ///
    /// When `[[Done]]` is already true this is a no-op. When the iterator has
    /// no `return` method (absent, null, or undefined), nothing is called.
    pub(crate) fn iterator_close(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record_value: &Value,
        pass_value: bool,
        close_value: Value,
    ) -> Result<(), InterpError> {
        let snapshot = self.iter_record_snapshot(record_value)?;
        if snapshot.done {
            return Ok(());
        }
        // Mark done unconditionally: IteratorClose forbids any further `next`.
        self.mark_iter_done(record_value);
        let iterator = snapshot.iterator;
        // When the frame is already unwinding (an abrupt `throw` completion is
        // pending), the *original* completion always wins: any error raised by
        // retrieving or calling `return` is suppressed (IteratorClose §6: "If
        // completion.[[Type]] is throw, return Completion(completion)").
        let unwinding = matches!(
            self.top_opt().and_then(|f| f.completion.as_ref()),
            Some(Completion::Throw(_))
        );
        let return_method =
            match self.get_optional_method(modules, &iterator, Value::string("return")) {
                Ok(m) => m,
                Err(_) if unwinding => return Ok(()),
                Err(e) => return Err(e),
            };
        let Some(return_method) = return_method else {
            // No usable return method → close is a no-op for the iterator.
            return Ok(());
        };
        let result = match if pass_value {
            self.call_value(modules, return_method, vec![close_value], iterator.clone())
        } else {
            self.call_value(modules, return_method, Vec::new(), iterator.clone())
        } {
            Ok(r) => r,
            Err(_) if unwinding => return Ok(()),
            Err(e) => return Err(e),
        };
        if unwinding {
            return Ok(());
        }
        if !result.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator return result is not an object",
            )));
        }
        Ok(())
    }

    /// Suspend the active frame awaiting `value` through the Promise job queue,
    /// exactly like the `Await` opcode: `value` is wrapped via
    /// `PromiseResolve` (which observes `value.constructor`), the frame is
    /// held by a single-use reaction on that promise.
    /// On fulfil the resolved value is pushed back when `push_result`; a
    /// rejection is injected per `site` (a throw at the await site for
    /// [`AsyncAwaitSite::Plain`]; completion-precedence routing for
    /// [`AsyncAwaitSite::AsyncIterClose`]). Every `for await` await — even of
    /// an already-settled Promise — goes through a microtask. Top-level
    /// (`func_index == 0`, single frame) await suspends the whole module.
    pub(crate) fn suspend_async_await(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
        push_result: bool,
        site: AsyncAwaitSite,
    ) -> Result<Step, InterpError> {
        // §28.3.3 Await step 2 (IfAbruptRejectPromise): a throwing
        // `value.constructor` getter (PromiseResolve's species check) REJECTS
        // the awaited promise — the throw is injected at the await site (so a
        // `try/catch` around the await/`yield` observes it), never propagated
        // synchronously out of the suspended frame.
        let awaited = match crate::builtins::promise_resolved(self, modules, value) {
            Ok(awaited) => awaited,
            Err(InterpError::Throw(reason)) => {
                crate::builtins::promise_rejected(self, reason)
            }
            Err(error) => return Err(error),
        };
        if self.frames.len() == 1 && self.top().func_index == 0 {
            // Top-level await (module body): suspend the whole module, carrying
            // the await-site + push_result so `resume_module_in_graph` routes
            // the settled result through the shared completion router (an
            // AsyncIterClose enforces "original Throw wins" here too).
            return Ok(Step::Suspend(AwaitSuspend {
                awaited,
                push_result,
                site,
            }));
        }
        let result_promise = self
            .top()
            .async_generator_promise
            .clone()
            .or_else(|| self.top().async_promise.clone())
            .ok_or_else(|| {
                InterpError::Internal("await executed outside an async function".into())
            })?;
        // 交付落点：被弹 async 帧自身的 ret_dst。bytecode 直调语境是 caller
        // Call 指令的 a 槽；call_value/invoke(MAX) 驱动语境（native 回调内部
        // 再入，如 Function.prototype.call 驱动 async fn）是 MAX → 写 scratch
        // 栈顶层（该次 call_value 的返回值）。不得 fallback native_ret_dst
        // 栈顶：那会把挂起 promise 直写最外层调用槽，随后外层 invoke_native
        // 的 NativeResult::Value 分支又用（空的）call_value 返回值覆写同一
        // 槽——`.call()` 调用的 async 函数首个 await 后返回 undefined 的根因。
        let dst = self
            .frames
            .last()
            .map(|f| f.ret_dst)
            .unwrap_or(u16::MAX);
        let frame = self.pop_frame().expect("awaiting frame");
        let task = AwaitTask::frame(frame, push_result, None, site);
        crate::builtins::register_await_reaction(self, &awaited, task.reaction())?;
        self.deliver_caller_value(dst, Value::object(result_promise));
        Ok(Step::More)
    }

    /// `for await` next — like `iterator_call_next` but WITHOUT object
    /// validation: the caller awaits the raw result first, then
    /// `AsyncIterComplete` validates the resolved value. A synchronous throw
    /// from `next()` still marks `[[Done]]` and propagates (close-skip), and a
    /// `[[Done]]` record yields a synthesized done result.
    pub(crate) fn iterator_call_next_raw(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record_value: &Value,
    ) -> Result<Value, InterpError> {
        let (iterator, next_method, done) = {
            let record = self.iter_record_snapshot(record_value)?;
            (
                record.iterator.clone(),
                record.next_method.clone(),
                record.done,
            )
        };
        if done {
            return Ok(iter_result(Value::undefined(), true));
        }
        if !next_method.is_function() {
            self.mark_iter_done(record_value);
            return Err(InterpError::Throw(type_error(
                "iterator.next is not callable",
            )));
        }
        match self.call_value(modules, next_method, Vec::new(), iterator) {
            Ok(r) => Ok(r),
            Err(e) => {
                self.mark_iter_done(record_value);
                Err(e)
            }
        }
    }

    /// `for await` AsyncIteratorClose (`AsyncIterClose` opcode). First-entry
    /// only: marks `[[Done]]`, looks up `return()`, and — when present — calls
    /// it and suspends awaiting the result, carrying the ORIGINAL completion
    /// (None/Return/Throw crossing the close) in the [`AsyncAwaitSite`] so the
    /// resume path in `resume_async_continuation` can enforce completion
    /// precedence (a body `throw` always wins over a close rejection / non-object
    /// / getter-or-call abrupt; a `break`/`return`/normal close lets the close
    /// error propagate). A missing/non-callable `return`, and any abrupt from the
    /// `return` getter/call when the original completion is a Throw, are no-ops.
    /// There is no pc rewind and no frame bool — the post-await validation runs
    /// in `resume_async_continuation`, not by re-entering this opcode.
    pub(crate) fn async_iter_close(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record_value: Value,
    ) -> Result<Step, InterpError> {
        let snapshot = self.iter_record_snapshot(&record_value)?;
        if snapshot.done {
            return Ok(Step::More);
        }
        self.mark_iter_done(&record_value);
        let iterator = snapshot.iterator;
        // The original completion crossing the close: None (break/normal),
        // Some(Return) (return), or Some(Throw) (body throw). A Throw always
        // wins — any error from the close is suppressed.
        let completion = self.top_opt().and_then(|f| f.completion.clone());
        let is_throw = matches!(completion, Some(Completion::Throw(_)));
        let return_method =
            match self.get_optional_method(modules, &iterator, Value::string("return")) {
                Ok(m) => m,
                Err(_) if is_throw => return Ok(Step::More),
                Err(e) => return Err(e),
            };
        let Some(return_method) = return_method else {
            return Ok(Step::More);
        };
        let raw = match self.call_value(modules, return_method, Vec::new(), iterator.clone()) {
            Ok(r) => r,
            Err(_) if is_throw => return Ok(Step::More),
            Err(e) => return Err(e),
        };
        // Await the return() result. `push_result = false` (the resume path
        // validates the result inline); the site carries the original completion.
        self.suspend_async_await(
            modules,
            raw,
            false,
            AsyncAwaitSite::AsyncIterClose { completion },
        )
    }

    /// IfAbruptCloseIterator for opcodes that own their record across an
    /// internal loop (`IterCollect`). Closes the iterator unconditionally and
    /// *suppresses* any error raised by `return()`: the caller is about to
    /// re-raise the original abrupt completion, which always wins.
    pub(crate) fn iterator_close_on_abrupt(&mut self, modules: &BytecodeGraph<'_>, record_value: &Value) {
        let snapshot = match self.iter_record_snapshot(record_value) {
            Ok(s) => s,
            Err(_) => return,
        };
        if snapshot.done {
            return;
        }
        self.mark_iter_done(record_value);
        let iterator = snapshot.iterator;
        let return_method =
            match self.get_optional_method(modules, &iterator, Value::string("return")) {
                Ok(Some(m)) => m,
                _ => return,
            };
        // Call return(); ignore its result entirely (the original throw wins).
        let _ = self.call_value(modules, return_method, Vec::new(), iterator);
    }

    /// IteratorClose with a NormalCompletion — the cleanup path used by
    /// %AsyncFromSyncIteratorPrototype%.throw when the sync iterator has no
    /// `throw` (ECMA-262 27.1.5.2.3 step 8c). Calls `return()` if present; an
    /// abrupt `return` getter or call propagates; a non-object `return()` result
    /// throws TypeError. The result value is discarded (cleanup only).
    pub(crate) fn close_sync_iterator_normal(
        &mut self,
        modules: &BytecodeGraph<'_>,
        record: js_runtime::value::IteratorRecord,
    ) -> Result<(), InterpError> {
        let return_method =
            self.get_optional_method(modules, &record.iterator, Value::string("return"))?;
        let Some(return_method) = return_method else {
            return Ok(());
        };
        let result = self.call_value(modules, return_method, Vec::new(), record.iterator)?;
        if !result.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator return result is not an object",
            )));
        }
        Ok(())
    }

    pub(crate) fn get_required_method(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: Value,
    ) -> Result<Value, InterpError> {
        self.get_optional_method(modules, object, key)?
            .ok_or_else(|| InterpError::Throw(type_error("value is not iterable")))
    }

    pub(crate) fn get_optional_method(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: Value,
    ) -> Result<Option<Value>, InterpError> {
        let method = self.get_property_value(modules, object, &key, object)?;
        if method.is_nullish() {
            Ok(None)
        } else if self.is_callable_value(&method)? {
            Ok(Some(method))
        } else {
            Err(InterpError::Throw(type_error(
                "iterator method is not callable",
            )))
        }
    }

    pub(crate) fn call_iterator_method(
        &mut self,
        modules: &BytecodeGraph<'_>,
        iterator: &Value,
        method: Value,
        argument: Value,
    ) -> Result<Value, InterpError> {
        if !method.is_function() {
            return Err(InterpError::Throw(type_error(
                "iterator method is not callable",
            )));
        }
        let result = self.call_value(modules, method, vec![argument], iterator.clone())?;
        Ok(result)
    }

    /// Route a settled await's result per its [`AsyncAwaitSite`]. The SINGLE
    /// source of completion-precedence logic, shared by the in-frame
    /// continuation resume (`resume_async_continuation`) and the top-level
    /// module resume (`resume_module_in_graph`) — so a `for await`
    /// AsyncIteratorClose obeys "the original Throw always wins over a close
    /// rejection / non-object / getter-or-call abrupt" at ANY frame depth.
    /// Called AFTER the frame is restored and (for a fulfilled Plain await with
    /// `push_result`) the value pushed onto the stack; `target_depth` is the
    /// floor `handle_exception` may not pop below (0 for a module frame).
    pub(crate) fn route_await_completion(
        &mut self,
        modules: &BytecodeGraph<'_>,
        site: &AsyncAwaitSite,
        push_result: bool,
        argument: Value,
        rejected: bool,
        target_depth: usize,
    ) -> Result<(), InterpError> {
        match site {
            AsyncAwaitSite::Plain => {
                if rejected {
                    if push_result {
                        // An ordinary `await` rejection: inject a throw at the
                        // await point, catchable by an enclosing try/catch.
                        self.handle_exception(modules, InterpError::Throw(argument), target_depth)?;
                    } else {
                        // An async disposer rejected: record its reason as the
                        // pending throw completion so the resumed
                        // `DisposeResources` aggregates it (into
                        // `%SuppressedError%` when one is already pending). No
                        // handler to route through.
                        self.top().completion =
                            Some(js_runtime::value::Completion::Throw(argument));
                    }
                }
            }
            AsyncAwaitSite::AsyncIterClose { completion } => {
                // Post-await validation of a `for await` close runs HERE (no
                // opcode replay). `completion` is the ORIGINAL completion that
                // crossed the close.
                let is_throw = matches!(completion, Some(Completion::Throw(_)));
                if !rejected {
                    // `return()` fulfilled. A non-object result throws UNLESS
                    // the original completion was a Throw (the original body
                    // throw wins, re-raised by the surrounding finally).
                    if !is_throw && !argument.is_object() {
                        self.handle_exception(
                            modules,
                            InterpError::Throw(type_error(
                                "iterator return result is not an object",
                            )),
                            target_depth,
                        )?;
                    }
                    // Else fall through: `frame.completion` still holds the
                    // original (None/Return/Throw) and propagates via the
                    // following FinallyEnd / break jump.
                } else if !is_throw {
                    // `return()` rejected on a break/return/normal close → the
                    // close error overrides the original completion.
                    self.handle_exception(modules, InterpError::Throw(argument), target_depth)?;
                }
                // rejected && is_throw: a body `throw` wins — the close
                // rejection is suppressed. `frame.completion` already holds the
                // original Throw; the surrounding finally re-raises it.
            }
        }
        Ok(())
    }

    pub(super) fn resume_async_continuation(
        &mut self,
        modules: &BytecodeGraph<'_>,
        task: AwaitTask,
        argument: Value,
        rejected: bool,
    ) -> Result<(), InterpError> {
        let continuation = match task {
            AwaitTask::Generator(generator) => {
                return self.resume_async_generator_await(modules, generator, argument, rejected);
            }
            AwaitTask::Frame(continuation) => *continuation,
        };
        let target_depth = self.frames.len();
        let push_result = continuation.push_result;
        let site = continuation.site;
        let mut frame = continuation.frame;
        if let Some(instance) = frame.module_instance {
            frame.graph_slot = self.slot_for(instance);
        }
        #[cfg(any(feature = "jit", feature = "aot"))]
        if continuation.resume_native {
            frame.native_action = self.resume_native_action(&frame);
        }
        // Await 恢复值落 r[code[pc-1].a]（挂起时 pc 已前进；DisposeResources
        // 重放不读值——dst 写入无害）。
        if !rejected && push_result {
            let dst = Self::frame_slot_a(modules, &frame, -1);
            let idx = dst as usize;
            if idx < frame.registers.len() {
                frame.registers[idx] = argument.clone();
            }
        }
        // A resumed `DisposeResources` suspension carries its in-flight disposal
        // (remaining records + aggregation chain + pending completion). The pc
        // replays the `DisposeResources` instruction; stash the continuation on
        // the frame so `dispose_scope` resumes it rather than starting fresh
        // (which would lose the already-disposed records).
        frame.dispose_continuation = continuation.dispose.map(Box::new);
        self.push_frame(frame);
        // Route the settled result through the SAME completion router the
        // top-level module resume uses, so a `for await` close (AsyncIterClose)
        // obeys "original Throw wins" uniformly regardless of frame depth.
        self.route_await_completion(
            modules,
            &site,
            push_result,
            argument,
            rejected,
            target_depth,
        )?;
        while self.frames.len() > target_depth {
            match self.step(modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(_)) => break,
                Ok(Step::Suspend(_)) => {
                    return Err(InterpError::Internal(
                        "ordinary async continuation entered module suspension".into(),
                    ))
                }
                Err(error) => self.handle_exception(modules, error, target_depth)?,
            }
        }
        Ok(())
    }

}



pub(crate) fn iterator_record_value(record: IteratorRecord) -> Value {
    let object = js_runtime::object::ObjectData::new_handle();
    {
        let mut data = object.borrow_mut();
        data.class = "IteratorRecord";
        data.set_iterator_record(Some(record));
    }
    Value::object(object)
}
