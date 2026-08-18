//! 对象操作域：[[Get]]/[[Set]]/[[Delete]]/[[DefineOwnProperty]]/[[OwnPropertyKeys]]/Proxy 陷阱/原型链操作/构造（阶段 3 从原 interp.rs 机械搬出）



use super::*;



impl Interpreter {

    /// ToObject within the current realm: boxes primitives with the realm's
    /// matching wrapper prototype (`%NumberPrototype%` / `%BooleanPrototype%` /
    /// `%SymbolPrototype%` / `%BigIntPrototype%` / `%StringPrototype%`) so the
    /// wrapper's `[[Prototype]]` resolves through the real prototype chain.
    /// Mirrors the free [`builtins::to_object`] but supplies the realm
    /// automatically (the free helper takes `&Realm`).
    pub(crate) fn to_object(&self, value: &Value) -> Result<Value, InterpError> {
        let realm = self.ctx.realm.borrow();
        crate::builtins::to_object(value, &realm)
    }

    /// Read a Proxy's shared internal slots. Revocation is checked at every
    /// exotic-object entry point so property access, calls and construction
    /// cannot diverge after the revoke function flips the slot.
    pub(crate) fn active_proxy(
        &self,
        value: &Value,
    ) -> Result<Option<js_runtime::object::ProxyData>, InterpError> {
        let proxy = obj_as_object(value).and_then(|object| object.borrow().proxy().cloned());
        match proxy {
            Some(proxy) if proxy.revoked => Err(InterpError::Throw(type_error(
                "operation on a revoked Proxy",
            ))),
            proxy => Ok(proxy),
        }
    }

    /// ECMAScript IsCallable, including callable Proxy exotic objects.  Native
    /// built-ins use this before entering loops so an empty collection still
    /// rejects a non-callable callback at the algorithm's specified point.
    pub(crate) fn is_callable_value(&self, value: &Value) -> Result<bool, InterpError> {
        let mut current = value.clone();
        loop {
            // IsCallable observes whether the Proxy exotic object has a
            // [[Call]] internal method; revocation does not remove [[Call]].
            // The revoked-handler TypeError is raised only if invocation is
            // actually attempted. IsArray differs and intentionally routes
            // through active_proxy below because its algorithm checks the
            // revoked slot immediately.
            let proxy = obj_as_object(&current).and_then(|object| object.borrow().proxy().cloned());
            let Some(proxy) = proxy else {
                return Ok(current.is_function());
            };
            current = proxy.target;
        }
    }

    /// ECMAScript IsArray, recursively unwrapping Proxy exotic objects and
    /// preserving the revoked-Proxy TypeError.
    pub(crate) fn is_array_value(&self, value: &Value) -> Result<bool, InterpError> {
        let mut current = value.clone();
        loop {
            let Some(proxy) = self.active_proxy(&current)? else {
                return Ok(
                    obj_as_object(&current).is_some_and(|object| object.borrow().is_exotic_array())
                );
            };
            current = proxy.target;
        }
    }

    /// ECMAScript `[[IsExtensible]]`, including the Proxy result invariant.
    /// A proxy trap may observe the operation, but it may not report a result
    /// different from its target's actual extensibility.
    pub(crate) fn is_extensible_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
    ) -> Result<bool, InterpError> {
        if let Some(proxy) = self.active_proxy(value)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("isExtensible"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.is_extensible_value(modules, &proxy.target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy isExtensible trap is not callable",
                )));
            }
            let trap_result = self
                .call_value(modules, trap, vec![proxy.target.clone()], proxy.handler)?
                .to_boolean();
            let target_result = self.is_extensible_value(modules, &proxy.target)?;
            if trap_result != target_result {
                return Err(InterpError::Throw(type_error(
                    "Proxy isExtensible trap result does not match its target",
                )));
            }
            return Ok(trap_result);
        }
        let object = obj_as_object(value)
            .ok_or_else(|| InterpError::Throw(type_error("IsExtensible on a non-object")))?;
        Ok(!object.borrow().non_extensible())
    }

    /// ECMAScript object `[[GetPrototypeOf]]`, including the Proxy invariant
    /// for non-extensible targets.
    pub(crate) fn get_prototype_of_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
    ) -> Result<Value, InterpError> {
        if let Some(proxy) = self.active_proxy(value)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("getPrototypeOf"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.get_prototype_of_value(modules, &proxy.target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy getPrototypeOf trap is not callable",
                )));
            }
            let result =
                self.call_value(modules, trap, vec![proxy.target.clone()], proxy.handler)?;
            if !result.is_null() && obj_as_object(&result).is_none() {
                return Err(InterpError::Throw(type_error(
                    "Proxy getPrototypeOf trap must return an object or null",
                )));
            }
            if self.is_extensible_value(modules, &proxy.target)? {
                return Ok(result);
            }
            let target_proto = self.get_prototype_of_value(modules, &proxy.target)?;
            if !same_value_runtime(&result, &target_proto) {
                return Err(InterpError::Throw(type_error(
                    "Proxy getPrototypeOf trap returned an inconsistent prototype",
                )));
            }
            return Ok(result);
        }
        let object = obj_as_object(value)
            .ok_or_else(|| InterpError::Throw(type_error("GetPrototypeOf on a non-object")))?;
        Ok(object.borrow().proto.clone().unwrap_or_else(Value::null))
    }

    /// ECMAScript object `[[SetPrototypeOf]]`. Ordinary objects reject cycles;
    /// proxies call their trap and enforce the non-extensible-target invariant.
    pub(crate) fn set_prototype_of_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
        prototype: Value,
    ) -> Result<bool, InterpError> {
        if let Some(proxy) = self.active_proxy(value)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("setPrototypeOf"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.set_prototype_of_value(modules, &proxy.target, prototype);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy setPrototypeOf trap is not callable",
                )));
            }
            let accepted = self
                .call_value(
                    modules,
                    trap,
                    vec![proxy.target.clone(), prototype.clone()],
                    proxy.handler,
                )?
                .to_boolean();
            if !accepted {
                return Ok(false);
            }
            if self.is_extensible_value(modules, &proxy.target)? {
                return Ok(true);
            }
            let target_proto = self.get_prototype_of_value(modules, &proxy.target)?;
            if !same_value_runtime(&prototype, &target_proto) {
                return Err(InterpError::Throw(type_error(
                    "Proxy setPrototypeOf trap violated the target invariant",
                )));
            }
            return Ok(true);
        }

        let object = obj_as_object(value)
            .ok_or_else(|| InterpError::Throw(type_error("SetPrototypeOf on a non-object")))?
            .clone();
        let current = object.borrow().proto.clone().unwrap_or_else(Value::null);
        if same_value_runtime(&current, &prototype) {
            return Ok(true);
        }
        if object.borrow().module_namespace_slot().is_some() || object.borrow().non_extensible() {
            return Ok(false);
        }
        // §19.1.3 invariant: the [[Prototype]] of %ObjectPrototype% is null
        // and immutable — any non-null assignment is refused (test262 observes
        // this as Object.setPrototypeOf(Object.prototype, x) throwing).
        if !prototype.is_null()
            && self
                .ctx
                .realm
                .borrow()
                .object_proto
                .as_ref()
                .is_some_and(|proto| Gc::ptr_eq(proto, &object))
        {
            return Ok(false);
        }

        // OrdinarySetPrototypeOf cycle check. Stop at a Proxy because its
        // [[GetPrototypeOf]] may be arbitrary and the ordinary algorithm does
        // not traverse through non-ordinary prototype objects.
        let mut candidate = prototype.clone();
        while !candidate.is_null() {
            if same_value_runtime(&candidate, value) {
                return Ok(false);
            }
            if self.active_proxy(&candidate)?.is_some() {
                break;
            }
            candidate = self.get_prototype_of_value(modules, &candidate)?;
        }
        object.borrow_mut().proto = (!prototype.is_null()).then_some(prototype);
        Ok(true)
    }

    /// ECMAScript object `[[PreventExtensions]]`, including the Proxy
    /// post-trap invariant that a successful report requires a closed target.
    pub(crate) fn prevent_extensions_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
    ) -> Result<bool, InterpError> {
        if let Some(proxy) = self.active_proxy(value)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("preventExtensions"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.prevent_extensions_value(modules, &proxy.target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy preventExtensions trap is not callable",
                )));
            }
            let accepted = self
                .call_value(modules, trap, vec![proxy.target.clone()], proxy.handler)?
                .to_boolean();
            if accepted && self.is_extensible_value(modules, &proxy.target)? {
                return Err(InterpError::Throw(type_error(
                    "Proxy preventExtensions trap reported success for an extensible target",
                )));
            }
            return Ok(accepted);
        }
        let object = obj_as_object(value)
            .ok_or_else(|| InterpError::Throw(type_error("PreventExtensions on a non-object")))?;
        object.borrow_mut().set_non_extensible(true);
        Ok(true)
    }

    pub(crate) fn get_property_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
        receiver: &Value,
    ) -> Result<Value, InterpError> {
        // ── Ordinary-object own-property fast path ──────────────────────
        // Integer key(数组下标 `a[i]` 的主形态):dense elements 直读,
        // 全程零字符串化。miss(hole/越界/dictionary 数组/非数组对象)
        // 落到下方完整路径,由 prop_name 兜底转字符串。
        if let ValueData::Integer(index) = key.data() {
            if *index >= 0 {
                if let Some(handle) = obj_as_object(object) {
                    let data = handle.borrow();
                    if data.proxy().is_none()
                        && data.arguments().is_none()
                        && data.typed_array().is_none()
                    {
                        if let Some(elements) = data.elements.as_deref() {
                            if let Some(slot) = elements.get(*index as usize) {
                                if !slot.is_array_hole() {
                                    return Ok(slot.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
        // String key + 普通对象:一次 borrow 内完成全部会改变查找语义的
        // exotic 排除(proxy/arguments/typedArray/namespace/deferred)与
        // 查找本身。命中 Data 只 clone value(不 clone Attribute);dense
        // 元素直读;查找名经 `&str` 借用(常量池驻留串零分配)。任何
        // miss(accessor、proto 链、primitive receiver、exotic 对象)落到
        // 下方完整路径,语义由它兜底。
        if let ValueData::String(name) = key.data() {
            if let Some(handle) = obj_as_object(object) {
                let data = handle.borrow();
                if data.proxy().is_none()
                    && data.arguments().is_none()
                    && data.typed_array().is_none()
                    && data.module_namespace_slot().is_none()
                    && data.deferred_module().is_none()
                {
                    if let Some(elements) = data.elements.as_deref() {
                        if let Some(index) = array_index(name.as_str()) {
                            if let Some(slot) = elements.get(index) {
                                if !slot.is_array_hole() {
                                    return Ok(slot.clone());
                                }
                            }
                        }
                    }
                    if let Some(PropertyDescriptor::Data { value, .. }) =
                        data.properties.get(name.as_str())
                    {
                        return Ok(value.clone());
                    }
                }
            }
        }
        if let Some(proxy) = self.active_proxy(object)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("get"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.get_property_value(modules, &proxy.target, key, receiver);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy get trap is not callable",
                )));
            }
            return self.call_value(
                modules,
                trap,
                vec![proxy.target, proxy_trap_key(key), receiver.clone()],
                proxy.handler,
            );
        }
        // `native_static_value` already honours own properties first (it checks
        // `!properties.contains_key(name)` before consulting the RegExp internal
        // slot), so an own accessor installed with `Object.defineProperty` is
        // observable. Keep the fast path here for the unshadowed common case.
        if let ValueData::String(name) = key.data() {
            if let Some(value) = crate::builtins::native_static_value(object, name.as_str()) {
                return Ok(value);
            }
        }
        // Arguments Exotic Object: a live mapped numeric index must be answered
        // from the shared parameter cell (two-way binding with the formal), so
        // delegate to `get_property_checked` (which performs exactly that
        // forwarding). Everything else — `length`, `callee`/`caller` (real own
        // data / thrower accessor properties installed at call entry), and
        // indices that are not live-mapped (deleted, a duplicate param's earlier
        // occurrence, a missing arg, or one redefined to an accessor) — falls
        // through to the ordinary own/proto walk below, which invokes accessor
        // getters (e.g. `%ThrowTypeError%`) with the receiver.
        if obj_as_object(object).is_some_and(|h| {
            let d = h.borrow();
            d.arguments().is_some_and(|args| {
                let index = match key.data() {
                    ValueData::String(name) => crate::interp::array_index(name.as_str()),
                    ValueData::Integer(i) => Some(*i as usize),
                    ValueData::Number(n) if n.fract() == 0.0 && *n >= 0.0 => Some(*n as usize),
                    _ => None,
                };
                index.is_some_and(|i| {
                    args.mapped
                        && i < args.parameter_cells.len()
                        && args.parameter_cells[i].is_some()
                        && !args.deleted.get(i).copied().unwrap_or(true)
                })
            })
        }) {
            return get_property_checked(object, key).map_err(binding_error_value);
        }
        let handle = if let Some(handle) = obj_as_object(object) {
            handle.clone()
        } else {
            // ECMA-262 GetV / GetPropertyValue: property access on null or
            // undefined throws a TypeError (ToObject step).
            if object.is_nullish() {
                return Err(InterpError::Throw(type_error(
                    "Cannot read properties of null or undefined (reading property)",
                )));
            }

            // A primitive string's virtual own `length` and indexed properties
            // precede `%StringPrototype%` in its boxed view.
            if matches!(object.data(), ValueData::String(_)) {
                let own_string_key = match key.data() {
                    ValueData::String(name) => {
                        name.as_str() == "length" || array_index(name.as_str()).is_some()
                    }
                    ValueData::Integer(index) => *index >= 0,
                    ValueData::Number(index) => index.fract() == 0.0 && *index >= 0.0,
                    _ => false,
                };
                if own_string_key {
                    return get_property_checked(object, key).map_err(binding_error_value);
                }
            }

            // GetV boxes every other primitive with the current realm's
            // family prototype. Start the ordinary descriptor walk there so
            // user-defined methods and symbol properties are observable; the
            // legacy virtual builtin table remains only the final fallback.
            let realm = self.ctx.realm.borrow();
            let prototype = match object.data() {
                ValueData::String(_) => realm.string_proto.clone(),
                ValueData::Integer(_) | ValueData::Number(_) => realm.number_proto.clone(),
                ValueData::Boolean(_) => realm.boolean_proto.clone(),
                ValueData::Symbol(_) => realm.symbol_proto.clone(),
                ValueData::BigInt(_) => realm.bigint_proto.clone(),
                _ => None,
            };
            drop(realm);
            let Some(prototype) = prototype else {
                return get_property_checked(object, key).map_err(binding_error_value);
            };
            prototype
        };
        let typed_array = {
            let data = handle.borrow();
            data.typed_array().cloned()
        };
        if let Some(view) = typed_array {
            if !matches!(key.data(), ValueData::Symbol(_)) {
                match typed_array_index(&view, &prop_name(key)) {
                    TypedArrayIndex::Valid(index) => {
                        return Ok(view.get(index).unwrap_or_else(Value::undefined));
                    }
                    TypedArrayIndex::Invalid => return Ok(Value::undefined()),
                    TypedArrayIndex::Ordinary => {}
                }
            }
        }
        // Dense element fast path: a canonical index on a dense array resolves
        // in the element vector without stringifying the key. Holes and
        // out-of-vector indices fall through to the ordinary walk
        // (dictionary keys + proto chain).
        if !matches!(key.data(), ValueData::Symbol(_)) {
            if let Some(index) = key_as_array_index(key) {
                if let Some(value) = dense_element(object, index) {
                    return Ok(value);
                }
            }
        }
        let mut current = Some(handle.clone());
        // The key never changes across the walk; stringify once instead of
        // once per prototype level. A String key borrows directly (interned
        // constant-pool names resolve without an allocation); only numeric
        // keys materialize an owned canonical name.
        let owned_name;
        let name_opt: Option<&str> = match key.data() {
            ValueData::Symbol(_) => None,
            ValueData::String(s) => Some(s.as_str()),
            _ => {
                owned_name = prop_name(key);
                Some(owned_name.as_str())
            }
        };
        while let Some(candidate) = current {
            // One borrow per chain level: the proxy probe is folded into the
            // main lookup (the Proxy recursion and deferred-namespace
            // materialization need `&mut self` / their own borrow, so they
            // pass out as markers and run after this guard drops).
            let outcome = {
                let data = candidate.borrow();
                if data.proxy().is_some() {
                    WalkOutcome::Proxy
                } else if data.deferred_module().is_some() {
                    WalkOutcome::Deferred
                } else if let ValueData::Symbol(symbol) = key.data() {
                    match data.symbol_properties.get(&symbol.id) {
                        Some(js_runtime::object::PropertyDescriptor::Data { value, .. }) => {
                            WalkOutcome::Value(value.clone())
                        }
                        Some(js_runtime::object::PropertyDescriptor::Accessor { get, .. }) => {
                            WalkOutcome::Accessor(get.clone())
                        }
                        None => WalkOutcome::Miss(data.proto.clone()),
                    }
                } else {
                    let name = name_opt.unwrap_or("");
                    // Dense elements on this level of the chain (an Array
                    // anywhere on the prototype chain stores its elements in
                    // the vector).
                    if let Some(elements) = data.elements.as_deref() {
                        if let Some(index) = array_index(name) {
                            if let Some(slot) = elements.get(index) {
                                if !slot.is_array_hole() {
                                    return Ok(slot.clone());
                                }
                            }
                        }
                    }
                    if let Some(namespace) = &data.module_namespace_slot() {
                        return namespace
                            .get(name)
                            .map_or_else(|| Ok(Value::undefined()), |cell| cell.get())
                            .map_err(binding_error_value);
                    }
                    match data.properties.get(name) {
                        Some(js_runtime::object::PropertyDescriptor::Data { value, .. }) => {
                            WalkOutcome::Value(value.clone())
                        }
                        Some(js_runtime::object::PropertyDescriptor::Accessor { get, .. }) => {
                            WalkOutcome::Accessor(get.clone())
                        }
                        None => WalkOutcome::Miss(data.proto.clone()),
                    }
                }
            };
            match outcome {
                // A Proxy on the prototype chain must be read through its
                // [[Get]] trap, not by peering into its internal property
                // tables. Delegate back to `get_property_value` so the trap
                // path (and revocation check) runs with the original receiver.
                WalkOutcome::Proxy => {
                    return self.get_property_value(
                        modules,
                        &Value::object(candidate),
                        key,
                        receiver,
                    );
                }
                // Deferred namespaces materialize (possibly evaluating the
                // module) and this level is then re-read once — the namespace
                // may have just been established.
                WalkOutcome::Deferred => {
                    self.ensure_deferred_namespace_for_key(
                        modules,
                        &Value::object(candidate.clone()),
                        key,
                    )?;
                    let (descriptor, prototype) = {
                        let data = candidate.borrow();
                        if let ValueData::Symbol(symbol) = key.data() {
                            // 原路径的顺序:symbol 键查 symbol_properties,
                            // 永不触达 namespace(ensure 对 symbol 键也是
                            // no-op —— @@toStringTag 读不得物化模块)。
                            (
                                data.symbol_properties.get(&symbol.id).cloned(),
                                data.proto.clone(),
                            )
                        } else if let Some(namespace) = &data.module_namespace_slot() {
                            return namespace
                                .get(name_opt.unwrap_or(""))
                                .map_or_else(|| Ok(Value::undefined()), |cell| cell.get())
                                .map_err(binding_error_value);
                        } else {
                            (
                                data.properties.get(name_opt.unwrap_or("")).cloned(),
                                data.proto.clone(),
                            )
                        }
                    };
                    if let Some(descriptor) = descriptor {
                        return match descriptor {
                            js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                                Ok(value)
                            }
                            js_runtime::object::PropertyDescriptor::Accessor { get, .. } => {
                                match get {
                                    Some(getter) if getter.is_function() => self.call_value(
                                        modules,
                                        getter,
                                        Vec::new(),
                                        receiver.clone(),
                                    ),
                                    _ => Ok(Value::undefined()),
                                }
                            }
                        };
                    }
                    current = prototype.as_ref().and_then(obj_as_object).cloned();
                }
                WalkOutcome::Value(value) => return Ok(value),
                WalkOutcome::Accessor(get) => {
                    return match get {
                        Some(getter) if getter.is_function() => {
                            self.call_value(modules, getter, Vec::new(), receiver.clone())
                        }
                        _ => Ok(Value::undefined()),
                    };
                }
                WalkOutcome::Miss(proto) => {
                    current = proto.as_ref().and_then(obj_as_object).cloned();
                }
            }
        }
        // The prototype chain terminates at the realm's `%ObjectPrototype%`.
        // Objects whose `[[Prototype]]` is None — notably primitive wrappers
        // produced by `ToObject`, which carry no explicit proto — still resolve
        // inherited properties (the `Symbol.iterator` builtin lives here) by
        // consulting Object.prototype as the chain root. A DELIBERATE
        // null-proto object (`Object.create(null)`, `explicit_null_prototype`)
        // is exempt: it has no inherited properties, so its ToPrimitive must
        // throw rather than find `Object.prototype.valueOf`/`toString` here.
        let exempt_null_proto =
            obj_as_object(object).is_some_and(|o| o.borrow().explicit_null_prototype());
        if !exempt_null_proto {
            if let Some(op) = self
                .object_prototype()
                .as_ref()
                .and_then(obj_as_object)
                .cloned()
            {
                let desc = if let ValueData::Symbol(sym) = key.data() {
                    op.borrow().symbol_properties.get(&sym.id).cloned()
                } else {
                    op.borrow().properties.get(&prop_name(key)).cloned()
                };
                if let Some(js_runtime::object::PropertyDescriptor::Data { value, .. }) = desc {
                    return Ok(value);
                }
            }
        }
        get_property_checked(object, key).map_err(binding_error_value)
    }

    /// Convert an already evaluated exclusion-list entry into a property key.
    /// CopyDataProperties' exclusions are produced by the compiler's
    /// ToPropertyKey path, so this helper only needs to preserve those values.
    pub(crate) fn value_to_property_key(&self, value: &Value) -> Option<js_runtime::object::PropertyKey> {
        match value.data() {
            ValueData::String(s) => Some(js_runtime::object::PropertyKey::String(
                s.as_str().to_string(),
            )),
            ValueData::Integer(i) => Some(js_runtime::object::PropertyKey::String(i.to_string())),
            ValueData::Number(_) | ValueData::Boolean(_) | ValueData::BigInt(_) => {
                Some(js_runtime::object::PropertyKey::String(prop_name(value)))
            }
            ValueData::Symbol(symbol) => {
                Some(js_runtime::object::PropertyKey::Symbol(symbol.clone()))
            }
            // Invalid exclusion entries cannot be emitted by compiled object
            // rest patterns. Keep the helper defensive for VM-internal callers.
            _ => None,
        }
    }

    /// `[[OwnPropertyKeys]]` — observable. For a Proxy exotic object the
    /// `ownKeys` trap is invoked when present; otherwise the call delegates to
    /// the ordinary `OwnPropertyKeys` algorithm (`own_property_keys_ordered`).
    ///
    /// Ordinary objects return canonical property order. A Proxy must preserve
    /// its trap result order exactly; invalid or duplicate entries are abrupt
    /// completions, not values to normalise or discard.
    pub(crate) fn own_property_keys(
        &mut self,
        modules: &BytecodeGraph<'_>,
        source: &Value,
    ) -> Result<Vec<js_runtime::object::PropertyKey>, InterpError> {
        // Proxy exotic object: route through the `ownKeys` trap.
        if let Some(proxy) = self.active_proxy(source)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("ownKeys"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.own_property_keys(modules, &proxy.target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy ownKeys trap is not callable",
                )));
            }
            let trap_result =
                self.call_value(modules, trap, vec![proxy.target.clone()], proxy.handler)?;
            if obj_as_object(&trap_result).is_none() {
                return Err(InterpError::Throw(type_error(
                    "Proxy ownKeys trap must return an object",
                )));
            }
            // CreateListFromArrayLike(trapResult, « String, Symbol »).
            let length = self.get_property_value(
                modules,
                &trap_result,
                &Value::string("length"),
                &trap_result,
            )?;
            let n = self.to_length_value(modules, length)?;
            let mut keys: Vec<js_runtime::object::PropertyKey> = Vec::with_capacity(n);
            for i in 0..n {
                let element = self.get_property_value(
                    modules,
                    &trap_result,
                    &Value::string(i.to_string()),
                    &trap_result,
                )?;
                let key = match element.data() {
                    ValueData::String(value) => {
                        js_runtime::object::PropertyKey::String(value.as_str().to_string())
                    }
                    ValueData::Symbol(value) => {
                        js_runtime::object::PropertyKey::Symbol(value.clone())
                    }
                    _ => {
                        return Err(InterpError::Throw(type_error(
                            "Proxy ownKeys trap returned a non-property key",
                        )))
                    }
                };
                if keys.iter().any(|existing| existing.same_key(&key)) {
                    return Err(InterpError::Throw(type_error(
                        "Proxy ownKeys trap returned duplicate entries",
                    )));
                }
                keys.push(key);
            }

            // Proxy [[OwnPropertyKeys]] invariants. Every non-configurable
            // target key must be present. If the target is non-extensible the
            // trap result must contain exactly the target's keys, though its
            // order remains the trap's order.
            let target_keys = self.own_property_keys(modules, &proxy.target)?;
            let mut non_configurable = Vec::new();
            let mut configurable = Vec::new();
            for key in target_keys {
                match self.get_own_property(modules, &proxy.target, &key)? {
                    Some(descriptor) if !descriptor.configurable() => non_configurable.push(key),
                    Some(_) => configurable.push(key),
                    None => {}
                }
            }
            let extensible = self.is_extensible_value(modules, &proxy.target)?;
            let mut unchecked = keys.clone();
            for key in non_configurable {
                let Some(index) = unchecked.iter().position(|item| item.same_key(&key)) else {
                    return Err(InterpError::Throw(type_error(
                        "Proxy ownKeys trap omitted a non-configurable key",
                    )));
                };
                unchecked.remove(index);
            }
            if extensible {
                return Ok(keys);
            }
            for key in configurable {
                let Some(index) = unchecked.iter().position(|item| item.same_key(&key)) else {
                    return Err(InterpError::Throw(type_error(
                        "Proxy ownKeys trap omitted a key of a non-extensible target",
                    )));
                };
                unchecked.remove(index);
            }
            if !unchecked.is_empty() {
                return Err(InterpError::Throw(type_error(
                    "Proxy ownKeys trap added a key to a non-extensible target",
                )));
            }
            Ok(keys)
        } else {
            // Ordinary object (or primitive wrapper once ToObject lands).
            self.ensure_deferred_namespace(modules, source)?;
            let handle = obj_as_object(source)
                .ok_or_else(|| InterpError::Throw(type_error("OwnPropertyKeys on a non-object")))?
                .clone();
            let keys =
                {
                    let mut borrowed = handle.borrow_mut();
                    if let Some(namespace) = &borrowed.module_namespace_slot() {
                        let mut keys: Vec<_> = namespace
                            .keys()
                            .cloned()
                            .map(js_runtime::object::PropertyKey::String)
                            .collect();
                        keys.extend(borrowed.own_property_keys_ordered().into_iter().filter(
                            |key| matches!(key, js_runtime::object::PropertyKey::Symbol(_)),
                        ));
                        keys
                    } else {
                        borrowed.own_property_keys_ordered()
                    }
                };
            Ok(keys)
        }
    }

    /// `[[GetOwnProperty]]` — observable. For a Proxy exotic object the
    /// `getOwnPropertyDescriptor` trap is invoked when present; otherwise the
    /// ordinary lookup is used on the source's own property storage (string +
    /// symbol maps). Returns a cloned descriptor or `None` when the key is
    /// absent.
    pub(crate) fn get_own_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        source: &Value,
        key: &js_runtime::object::PropertyKey,
    ) -> Result<Option<PropertyDescriptor>, InterpError> {
        if let Some(proxy) = self.active_proxy(source)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("getOwnPropertyDescriptor"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.get_own_property(modules, &proxy.target, key);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy getOwnPropertyDescriptor trap is not callable",
                )));
            }
            let key_value = key.to_value();
            let descriptor_obj = self.call_value(
                modules,
                trap,
                vec![proxy.target.clone(), key_value],
                proxy.handler,
            )?;
            if descriptor_obj.is_undefined() {
                let target_descriptor = self.get_own_property(modules, &proxy.target, key)?;
                if let Some(target_descriptor) = target_descriptor {
                    if !target_descriptor.configurable()
                        || !self.is_extensible_value(modules, &proxy.target)?
                    {
                        return Err(InterpError::Throw(type_error(
                            "Proxy getOwnPropertyDescriptor trap cannot hide target property",
                        )));
                    }
                }
                return Ok(None);
            }
            let record =
                crate::builtins::to_property_descriptor_record(self, modules, &descriptor_obj)?;
            let record = crate::builtins::complete_property_descriptor_record(record);
            let target_descriptor = self.get_own_property(modules, &proxy.target, key)?;
            let extensible = self.is_extensible_value(modules, &proxy.target)?;
            if !crate::builtins::is_compatible_property_descriptor(
                extensible,
                &record,
                target_descriptor.clone(),
            ) {
                return Err(InterpError::Throw(type_error(
                    "Proxy getOwnPropertyDescriptor trap returned an incompatible descriptor",
                )));
            }
            if !record.descriptor.configurable() {
                let Some(target_descriptor) = target_descriptor else {
                    return Err(InterpError::Throw(type_error(
                        "Proxy reported a new non-configurable property",
                    )));
                };
                if target_descriptor.configurable()
                    || (record.descriptor.is_data()
                        && !record.descriptor.writable()
                        && target_descriptor.is_data()
                        && target_descriptor.writable())
                {
                    return Err(InterpError::Throw(type_error(
                        "Proxy reported an invalid non-configurable property",
                    )));
                }
            }
            Ok(Some(record.descriptor))
        } else {
            self.ensure_deferred_namespace_for_key(modules, source, &key.to_value())?;
            let handle = obj_as_object(source)
                .ok_or_else(|| InterpError::Throw(type_error("GetOwnProperty on a non-object")))?
                .clone();
            let borrowed = handle.borrow();
            Ok(match key {
                js_runtime::object::PropertyKey::String(name) => {
                    if let Some(namespace) = &borrowed.module_namespace_slot() {
                        namespace
                            .get(name)
                            .map(|binding| {
                                binding.get().map(|value| PropertyDescriptor::Data {
                                    value,
                                    attr: js_runtime::object::Attribute {
                                        writable: true,
                                        enumerable: true,
                                        configurable: false,
                                    },
                                })
                            })
                            .transpose()
                            .map_err(binding_error_value)?
                    } else if let Some(view) = &borrowed.typed_array() {
                        match typed_array_index(view, name) {
                            TypedArrayIndex::Valid(index) => {
                                view.get(index).map(|value| PropertyDescriptor::Data {
                                    value,
                                    attr: js_runtime::object::Attribute {
                                        writable: true,
                                        enumerable: true,
                                        configurable: true,
                                    },
                                })
                            }
                            TypedArrayIndex::Invalid => None,
                            TypedArrayIndex::Ordinary => borrowed.properties.get(name).cloned(),
                        }
                    } else {
                        // Dense elements carry default attributes; report
                        // them before the dictionary (a same-index dictionary
                        // key is stale shadowed state).
                        if let Some(elements) = borrowed.elements.as_deref() {
                            if let Some(index) = array_index(name) {
                                if let Some(slot) = elements.get(index) {
                                    if !slot.is_array_hole() {
                                        return Ok(Some(PropertyDescriptor::data(slot.clone())));
                                    }
                                }
                            }
                        }
                        let descriptor = borrowed.properties.get(name).cloned();
                        if let (Some(descriptor), Some(arguments), Some(index)) =
                            (&descriptor, &borrowed.arguments(), array_index(name))
                        {
                            if arguments.mapped
                                && index < arguments.parameter_cells.len()
                                && arguments.parameter_cells[index].is_some()
                                && !arguments.deleted.get(index).copied().unwrap_or(true)
                            {
                                if let PropertyDescriptor::Data { attr, .. } = descriptor {
                                    let value = arguments.parameter_cells[index]
                                        .as_ref()
                                        .and_then(|cell| cell.get().ok())
                                        .unwrap_or_else(Value::undefined);
                                    return Ok(Some(PropertyDescriptor::Data {
                                        value,
                                        attr: *attr,
                                    }));
                                }
                            }
                        }
                        descriptor
                    }
                }
                js_runtime::object::PropertyKey::Symbol(symbol) => {
                    borrowed.symbol_properties.get(&symbol.id).cloned()
                }
            })
        }
    }

    /// `CreateDataPropertyOrThrow(target, key, value)` — installs a fresh
    /// writable/enumerable/configurable data property. Routes through
    /// `validate_and_apply_property_descriptor` so the target's
    /// `[[DefineOwnProperty]]` invariants are enforced (extensibility,
    /// non-configurable preservation, etc.). The target is assumed to be an
    /// ordinary object created by the caller.
    pub(crate) fn create_data_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        key: &js_runtime::object::PropertyKey,
        value: Value,
    ) -> Result<(), InterpError> {
        self.ensure_deferred_namespace_for_key(modules, target, &key.to_value())?;
        if let Some(proxy) = self.active_proxy(target)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("defineProperty"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.create_data_property(modules, &proxy.target, key, value);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy defineProperty trap is not callable",
                )));
            }
            let descriptor = PropertyDescriptor::Data {
                value: value.clone(),
                attr: js_runtime::object::Attribute::writable(),
            };
            let accepted = self.call_value(
                modules,
                trap,
                vec![
                    proxy.target.clone(),
                    key.to_value(),
                    property_descriptor_value(&descriptor),
                ],
                proxy.handler,
            )?;
            if !is_truthy(&accepted) {
                return Err(InterpError::Throw(type_error(
                    "Proxy rejected CreateDataProperty",
                )));
            }
            let target_descriptor = self.get_own_property(modules, &proxy.target, key)?;
            let extensible = self.is_extensible_value(modules, &proxy.target)?;
            let record = crate::builtins::DescriptorRecord {
                descriptor,
                presence: crate::builtins::Presence {
                    value: true,
                    writable: true,
                    enumerable: true,
                    configurable: true,
                    ..crate::builtins::Presence::default()
                },
            };
            if !crate::builtins::proxy_define_property_is_valid(
                extensible,
                &record,
                target_descriptor,
            ) {
                return Err(InterpError::Throw(type_error(
                    "Proxy defineProperty trap violated the target invariant",
                )));
            }
            return Ok(());
        }
        let handle = obj_as_object(target)
            .ok_or_else(|| {
                InterpError::Internal("CreateDataProperty target is not an object".into())
            })?
            .clone();
        // ArraySetLength is part of an Array exotic object's
        // [[DefineOwnProperty]], not a convenience performed by callers.  A
        // successful definition of an index at or beyond the current length
        // grows `length`; a non-writable length rejects the definition before
        // mutating the indexed property.
        let array_length_after = if handle.borrow().is_exotic_array() {
            let index = match key {
                js_runtime::object::PropertyKey::String(name) => array_index(name),
                js_runtime::object::PropertyKey::Symbol(_) => None,
            };
            if let Some(index) = index {
                let data = handle.borrow();
                let (old_length, writable) = data
                    .properties
                    .get("length")
                    .and_then(|descriptor| match descriptor {
                        PropertyDescriptor::Data { value, attr } => {
                            let length = match value.data() {
                                ValueData::Integer(length) => *length as u32,
                                ValueData::Number(length) => *length as u32,
                                _ => return None,
                            };
                            Some((length, attr.writable))
                        }
                        PropertyDescriptor::Accessor { .. } => None,
                    })
                    .ok_or_else(|| {
                        InterpError::Internal("Array exotic object lost its length".into())
                    })?;
                if index as u32 >= old_length {
                    if !writable {
                        return Err(InterpError::Throw(type_error(
                            "cannot define an array index with non-writable length",
                        )));
                    }
                    Some(index as u32 + 1)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let extensible = !handle.borrow().non_extensible();
        let descriptor = PropertyDescriptor::Data {
            value,
            attr: js_runtime::object::Attribute::writable(),
        };
        crate::builtins::validate_and_apply_property_descriptor(
            &handle,
            key.clone(),
            descriptor,
            crate::builtins::Presence {
                value: true,
                writable: true,
                enumerable: true,
                configurable: true,
                get: false,
                set: false,
            },
            extensible,
        )?;
        if let Some(length) = array_length_after {
            if !set_array_length(target, length) {
                return Err(InterpError::Internal(
                    "Array index definition could not update length".into(),
                ));
            }
        }
        Ok(())
    }

    /// ECMA-262 `CopyDataProperties ( target, source, excludedItems )`.
    ///
    /// Full observable implementation routed through the Interpreter's own
    /// property primitives:
    ///   - `ToObject(source)`; null/undefined → return Ok(()) immediately;
    ///   - `source.[[OwnPropertyKeys]]()` (Proxy `ownKeys` trap honoured);
    ///   - for each key not in `excluded` (SameValue property-key compare),
    ///     `source.[[GetOwnProperty]](key)` (Proxy `getOwnPropertyDescriptor`
    ///     trap honoured); skip if absent or non-enumerable;
    ///   - `Get(source, key)` — invokes accessor getters and the Proxy `get`
    ///     trap via `get_property_value`;
    ///   - `CreateDataProperty(target, key, value)` —
    ///     `validate_and_apply_property_descriptor`.
    ///
    /// `target` is a fresh current-realm ordinary object created by the caller.
    /// `excluded` is a slice of already-evaluated property keys (strings or
    /// symbols). Returns `Ok(())` on normal completion; any abrupt completion
    /// raised by an observed getter/trap propagates as `Err(Throw(...))`.
    pub(crate) fn copy_data_properties(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        source: &Value,
        excluded: &[Value],
    ) -> Result<(), InterpError> {
        // 1. If source is null or undefined, return normal.
        if matches!(source.data(), ValueData::Null | ValueData::Undefined) {
            return Ok(());
        }

        // 2. ToObject(source). Agent C provides boxing for primitives; for the
        //    milestone subset null/undefined are already rejected above and
        //    non-object primitives are boxed by `to_object` (Numbers/Strings/
        //    Booleans/Symbols) or rejected with TypeError.
        let source_obj = crate::builtins::to_object(source, &self.ctx.realm.borrow())?;

        // 3. Build the exclusion set as PropertyKey values once, comparing with
        //    SameValue-on-property-key semantics (string equality or symbol
        //    identity by `id`). Repeated/computed keys collapse by identity.
        let excluded_keys: Vec<js_runtime::object::PropertyKey> = excluded
            .iter()
            .filter_map(|v| self.value_to_property_key(v))
            .collect();

        // 4. source.[[OwnPropertyKeys]]() in observable order. Proxy trap order
        //    is preserved exactly.
        let keys = self.own_property_keys(modules, &source_obj)?;

        // 5. For each nextKey, in order:
        //    a. skip if excluded (SameValue property-key comparison);
        //    b. [[GetOwnProperty]] (Proxy getOwnPropertyDescriptor trap); skip
        //       if absent or non-enumerable;
        //    c. Get(source, nextKey) — observes accessor getters and the Proxy
        //       get trap;
        //    d. CreateDataProperty(target, nextKey, propValue).
        for key in keys {
            // 5a. Exclusion test.
            if excluded_keys.iter().any(|e| e.same_key(&key)) {
                continue;
            }

            // 5b. GetOwnProperty + enumerability.
            let Some(descriptor) = self.get_own_property(modules, &source_obj, &key)? else {
                continue;
            };
            let enumerable = match &descriptor {
                PropertyDescriptor::Data { attr, .. } => attr.enumerable,
                PropertyDescriptor::Accessor { attr, .. } => attr.enumerable,
            };
            if !enumerable {
                continue;
            }

            // 5c. Get(source, key). `get_property_value` invokes accessor
            //     getters (call_value) and the Proxy `get` trap.
            let key_value = key.to_value();
            let prop_value =
                self.get_property_value(modules, &source_obj, &key_value, &source_obj)?;

            // 5d. CreateDataPropertyOrThrow on the target.
            self.create_data_property(modules, target, &key, prop_value)?;
        }

        Ok(())
    }

    pub(crate) fn has_property_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
    ) -> Result<bool, InterpError> {
        self.has_property_value_seen(modules, object, key, &mut Vec::new())
    }

    /// EnumerateObjectProperties through observable internal methods. Candidate
    /// keys are snapshotted per prototype level, while enumerability is read
    /// live through `[[GetOwnProperty]]`; visited names shadow prototype names
    /// even when the nearer descriptor is non-enumerable.
    pub(crate) fn enumerate_object_properties(
        &mut self,
        modules: &BytecodeGraph<'_>,
        start: Value,
    ) -> Result<Vec<String>, InterpError> {
        let mut result = Vec::new();
        let mut visited = HashSet::new();
        let mut seen_objects = HashSet::new();
        let mut current = start;
        loop {
            let object = obj_as_object(&current).ok_or_else(|| {
                InterpError::Internal("EnumerateObjectProperties reached a non-object".into())
            })?;
            if !seen_objects.insert(object.addr()) {
                break;
            }
            for key in self.own_property_keys(modules, &current)? {
                let js_runtime::object::PropertyKey::String(name) = key else {
                    continue;
                };
                if !visited.insert(name.clone()) {
                    continue;
                }
                if self
                    .get_own_property(
                        modules,
                        &current,
                        &js_runtime::object::PropertyKey::String(name.clone()),
                    )?
                    .is_some_and(|descriptor| descriptor.enumerable())
                {
                    result.push(name);
                }
            }
            let prototype = self.get_prototype_of_value(modules, &current)?;
            if prototype.is_null() {
                break;
            }
            current = prototype;
        }
        Ok(result)
    }

    pub(crate) fn has_property_observable(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
    ) -> Result<bool, InterpError> {
        self.has_property_value_seen(modules, object, key, &mut Vec::new())
    }

    pub(crate) fn has_property_value_seen(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
        seen: &mut Vec<usize>,
    ) -> Result<bool, InterpError> {
        let Some(handle) = obj_as_object(object).cloned() else {
            return Ok(has_property(object, key));
        };
        let identity = handle.addr();
        if seen.contains(&identity) {
            return Ok(false);
        }
        seen.push(identity);
        if let Some(proxy) = self.active_proxy(object)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("has"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.has_property_value_seen(modules, &proxy.target, key, seen);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy has trap is not callable",
                )));
            }
            let result = self
                .call_value(
                    modules,
                    trap,
                    vec![proxy.target.clone(), proxy_trap_key(key)],
                    proxy.handler,
                )?
                .to_boolean();
            if !result {
                let property_key = self.value_to_property_key(key).ok_or_else(|| {
                    InterpError::Internal("Proxy has received a non-property key".into())
                })?;
                if let Some(target_descriptor) =
                    self.get_own_property(modules, &proxy.target, &property_key)?
                {
                    if !target_descriptor.configurable()
                        || !self.is_extensible_value(modules, &proxy.target)?
                    {
                        return Err(InterpError::Throw(type_error(
                            "Proxy has trap cannot hide target property",
                        )));
                    }
                }
            }
            return Ok(result);
        }
        self.ensure_deferred_namespace_for_key(modules, object, key)?;
        let (has_own, prototype) = {
            let data = handle.borrow();
            let has_own = match key.data() {
                ValueData::Symbol(symbol) => data.symbol_properties.contains_key(&symbol.id),
                _ => {
                    let name = prop_name(key);
                    if let Some(view) = &data.typed_array() {
                        match typed_array_index(view, &name) {
                            TypedArrayIndex::Valid(_) => return Ok(true),
                            TypedArrayIndex::Invalid => return Ok(false),
                            TypedArrayIndex::Ordinary => {}
                        }
                    }
                    // A live dense element is an own property; holes are not.
                    if let Some(elements) = data.elements.as_deref() {
                        if let Some(index) = array_index(&name) {
                            if let Some(slot) = elements.get(index) {
                                if !slot.is_array_hole() {
                                    return Ok(true);
                                }
                            }
                        }
                    }
                    data.module_namespace_slot()
                        .as_ref()
                        .is_some_and(|namespace| namespace.contains_key(&name))
                        || data.properties.contains_key(&name)
                        || crate::builtins::builtin_method_id(object, &name).is_some()
                }
            };
            (has_own, data.proto.clone())
        };
        if has_own {
            return Ok(true);
        }
        if let Some(prototype) = prototype {
            return self.has_property_value_seen(modules, &prototype, key, seen);
        }
        Ok(false)
    }

    pub(crate) fn set_property_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
        value: Value,
        receiver: &Value,
    ) -> Result<bool, InterpError> {
        // ── Integer-key dense write ─────────────────────────────────────
        // `a[i] = v` 的 dense live slot 形态:零字符串化直写。hole/越界
        // (hole-fill/degrade 语义)落到完整路径由 prop_name 兜底。
        if let ValueData::Integer(index) = key.data() {
            if *index >= 0 {
                if let Some(handle) = obj_as_object(object) {
                    if obj_as_object(receiver).is_some_and(|r| Gc::ptr_eq(r, handle)) {
                        let mut data = handle.borrow_mut();
                        if data.proxy().is_none()
                            && data.arguments().is_none()
                            && data.typed_array().is_none()
                        {
                            if let Some(elements) = data.elements.as_deref_mut() {
                                if let Some(slot) = elements.get_mut(*index as usize) {
                                    if !slot.is_array_hole() {
                                        *slot = value;
                                        return Ok(true);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // ── Ordinary-object own-write fast path ─────────────────────────
        // `obj.x = v` 的主形态:String key、普通对象、receiver 就是 object
        // 本身、own Data 可写属性。单次 borrow_mut 原地换值 —— 等价于
        // OrdinarySet 找到自身 data 描述符后的写回,但跳过完整路径的
        // proto 链遍历 + set_receiver_data_property → set_property_checked
        // 二次全查(~10 次 borrow + 2 次键 String 分配)。Array 的 length
        // 写、hole/越界索引(hole-fill/degrade 语义)与一切 miss 落到
        // 下方完整路径兜底。
        if let ValueData::String(name) = key.data() {
            if let Some(handle) = obj_as_object(object) {
                if obj_as_object(receiver).is_some_and(|r| Gc::ptr_eq(r, handle)) {
                    let mut data = handle.borrow_mut();
                    if data.proxy().is_none()
                        && data.arguments().is_none()
                        && data.typed_array().is_none()
                        && data.module_namespace_slot().is_none()
                        && data.deferred_module().is_none()
                    {
                        if data.is_exotic_array() {
                            if let Some(index) = array_index(name.as_str()) {
                                if let Some(elements) = data.elements.as_deref_mut() {
                                    if let Some(slot) = elements.get_mut(index) {
                                        if !slot.is_array_hole() {
                                            *slot = value;
                                            return Ok(true);
                                        }
                                    }
                                }
                                // hole/越界/无 elements:hole-fill、
                                // extensibility 与 degrade 判定交给完整路径。
                            } else if name.as_str() == "length" {
                                // `length` 写走 set_array_length(收缩删元素)。
                            } else if let Some(PropertyDescriptor::Data {
                                value: slot,
                                attr,
                            }) = data.properties.get_mut(name.as_str())
                            {
                                if !attr.writable {
                                    return Ok(false);
                                }
                                *slot = value;
                                return Ok(true);
                            }
                        } else if let Some(PropertyDescriptor::Data { value: slot, attr }) =
                            data.properties.get_mut(name.as_str())
                        {
                            if !attr.writable {
                                return Ok(false);
                            }
                            *slot = value;
                            return Ok(true);
                        }
                    }
                }
            }
        }
        if let Some(proxy) = self.active_proxy(object)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("set"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.set_property_value(modules, &proxy.target, key, value, receiver);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy set trap is not callable",
                )));
            }
            let accepted = self
                .call_value(
                    modules,
                    trap,
                    vec![
                        proxy.target.clone(),
                        proxy_trap_key(key),
                        value.clone(),
                        receiver.clone(),
                    ],
                    proxy.handler,
                )
                .map(|result| is_truthy(&result))?;
            if accepted {
                let property_key = self.value_to_property_key(key).ok_or_else(|| {
                    InterpError::Internal("Proxy set received a non-property key".into())
                })?;
                if let Some(target_descriptor) =
                    self.get_own_property(modules, &proxy.target, &property_key)?
                {
                    match target_descriptor {
                        PropertyDescriptor::Data {
                            value: current,
                            attr,
                        } if !attr.configurable
                            && !attr.writable
                            && !same_value_runtime(&value, &current) =>
                        {
                            return Err(InterpError::Throw(type_error(
                                "Proxy set trap changed a frozen data property",
                            )));
                        }
                        PropertyDescriptor::Accessor {
                            set: None, attr, ..
                        } if !attr.configurable => {
                            return Err(InterpError::Throw(type_error(
                                "Proxy set trap changed an accessor without a setter",
                            )));
                        }
                        _ => {}
                    }
                }
            }
            return Ok(accepted);
        }
        let Some(handle) = obj_as_object(object).cloned() else {
            return self.set_receiver_data_property(modules, receiver, key, value);
        };
        if let Some(view) = handle.borrow().typed_array().cloned() {
            if !matches!(key.data(), ValueData::Symbol(_)) {
                let name = prop_name(key);
                let index = typed_array_index(&view, &name);
                if !matches!(index, TypedArrayIndex::Ordinary) {
                    return self.set_typed_array_target_property(
                        modules, object, receiver, &view, key, &name, index, &value,
                    );
                }
            }
        }
        // Symbol-keyed properties live in `symbol_properties`; string keys
        // (incl. numeric indices) in `properties`. `set_property_value` must
        // consult the right table so a symbol-keyed accessor's setter is
        // invoked (e.g. `obj[symbol] = v` on an object with a `set [sym](){}`).
        let symbol_key = match key.data() {
            ValueData::Symbol(symbol) => Some(symbol.id),
            _ => None,
        };
        // String key borrows the canonical name (interned constants resolve
        // without an allocation); only numeric keys materialize one.
        let owned_name;
        let name = match key.data() {
            ValueData::String(s) => s.as_str(),
            _ => {
                owned_name = prop_name(key);
                owned_name.as_str()
            }
        };
        let mut current = Some(handle);
        while let Some(candidate) = current {
            let candidate_value = Value::object(candidate.clone());
            // Prototype traversal crosses an internal-method boundary. A
            // Proxy found anywhere on the chain must receive [[Set]] rather
            // than being inspected as though it were an ordinary object.
            if self.active_proxy(&candidate_value)?.is_some() {
                return self.set_property_value(modules, &candidate_value, key, value, receiver);
            }
            if let Some(view) = candidate.borrow().typed_array().cloned() {
                let index = typed_array_index(&view, &name);
                if !matches!(index, TypedArrayIndex::Ordinary) {
                    return self.set_typed_array_target_property(
                        modules,
                        &candidate_value,
                        receiver,
                        &view,
                        key,
                        &name,
                        index,
                        &value,
                    );
                }
            }
            let (descriptor, prototype, namespace) = {
                let data = candidate.borrow();
                let descriptor = if let Some(id) = symbol_key {
                    data.symbol_properties.get(&id).cloned()
                } else {
                    // A live dense element is a default-writable data
                    // property: found → the receiver-write path takes over
                    // (OrdinarySetWithOwnDescriptor). A dictionary key at
                    // the same index is stale shadowed state and must not
                    // veto the write; holes keep walking.
                    let dense_hit = data.elements.as_deref().is_some_and(|elements| {
                        array_index(&name).is_some_and(|index| {
                            elements
                                .get(index)
                                .is_some_and(|slot| !slot.is_array_hole())
                        })
                    });
                    if dense_hit {
                        Some(PropertyDescriptor::Data {
                            value: Value::undefined(),
                            attr: js_runtime::object::Attribute::writable(),
                        })
                    } else {
                        data.properties.get(name).cloned()
                    }
                };
                (
                    descriptor,
                    data.proto.clone(),
                    data.module_namespace_slot().is_some(),
                )
            };
            if namespace {
                return Ok(false);
            }
            if let Some(descriptor) = descriptor {
                return match descriptor {
                    PropertyDescriptor::Accessor {
                        set: Some(setter), ..
                    } => {
                        self.call_value(modules, setter, vec![value], receiver.clone())?;
                        Ok(true)
                    }
                    PropertyDescriptor::Accessor { set: None, .. } => Ok(false),
                    PropertyDescriptor::Data { attr, .. } if !attr.writable => Ok(false),
                    PropertyDescriptor::Data { .. } => {
                        self.set_receiver_data_property(modules, receiver, key, value)
                    }
                };
            }
            current = prototype.as_ref().and_then(obj_as_object).cloned();
        }
        self.set_receiver_data_property(modules, receiver, key, value)
    }

    /// ECMAScript object `[[Delete]]`, including an observable Proxy
    /// `deleteProperty` trap. Callers decide whether a false result becomes a
    /// TypeError (strict delete and DeletePropertyOrThrow do; Reflect does not).
    pub(crate) fn delete_property_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        object: &Value,
        key: &Value,
    ) -> Result<bool, InterpError> {
        if let Some(proxy) = self.active_proxy(object)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("deleteProperty"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.delete_property_value(modules, &proxy.target, key);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy deleteProperty trap is not callable",
                )));
            }
            let accepted = self
                .call_value(
                    modules,
                    trap,
                    vec![proxy.target.clone(), proxy_trap_key(key)],
                    proxy.handler,
                )
                .map(|result| result.to_boolean())?;
            if accepted {
                let property_key = self.value_to_property_key(key).ok_or_else(|| {
                    InterpError::Internal("Proxy delete received a non-property key".into())
                })?;
                if let Some(target_descriptor) =
                    self.get_own_property(modules, &proxy.target, &property_key)?
                {
                    if !target_descriptor.configurable()
                        || !self.is_extensible_value(modules, &proxy.target)?
                    {
                        return Err(InterpError::Throw(type_error(
                            "Proxy deleteProperty trap cannot delete target property",
                        )));
                    }
                }
            }
            return Ok(accepted);
        }
        delete_property_strict(object, key, false)
    }

    pub(crate) fn set_typed_array_target_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        receiver: &Value,
        view: &js_runtime::object::TypedArrayData,
        key: &Value,
        name: &str,
        index: TypedArrayIndex,
        value: &Value,
    ) -> Result<bool, InterpError> {
        if !same_value_runtime(target, receiver) {
            return match index {
                TypedArrayIndex::Ordinary => unreachable!("ordinary key reached typed setter"),
                TypedArrayIndex::Invalid => Ok(true),
                TypedArrayIndex::Valid(_) => {
                    self.set_receiver_data_property(modules, receiver, key, value.clone())
                }
            };
        }
        let numeric =
            crate::builtins::coerce_typed_array_element(self, modules, view.kind, value.clone())?;
        if matches!(index, TypedArrayIndex::Valid(_)) && view.storage.borrow().immutable {
            return Err(InterpError::Throw(type_error(
                "cannot write to an immutable ArrayBuffer",
            )));
        }
        if let TypedArrayIndex::Valid(index) = typed_array_index(view, name) {
            let _ = crate::builtins::write_typed_array_element(view, index, &numeric);
        }
        Ok(true)
    }

    /// Complete the receiver-side half of OrdinarySetWithOwnDescriptor for a
    /// data property. A module namespace's [[GetOwnProperty]] reads its live
    /// export binding even though the eventual write must fail; that read is
    /// observable when the binding is still in TDZ.
    pub(crate) fn set_receiver_data_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        receiver: &Value,
        key: &Value,
        value: Value,
    ) -> Result<bool, InterpError> {
        // OrdinarySetWithOwnDescriptor cannot create a data property when the
        // receiver is a primitive. PutValue turns this false result into a
        // TypeError only for a strict Reference; sloppy assignment ignores it.
        if obj_as_object(receiver).is_none() {
            return Ok(false);
        }
        if let Some(proxy) = self.active_proxy(receiver)? {
            let property_key = self.value_to_property_key(key).ok_or_else(|| {
                InterpError::Internal("Proxy receiver received a non-property key".into())
            })?;
            let existing = self.get_own_property(modules, receiver, &property_key)?;
            if let Some(existing) = existing {
                match existing {
                    PropertyDescriptor::Accessor { .. } => return Ok(false),
                    PropertyDescriptor::Data { attr, .. } if !attr.writable => return Ok(false),
                    PropertyDescriptor::Data { .. } => {
                        return self
                            .define_proxy_receiver_property(modules, proxy, key, value, false);
                    }
                }
            }
            return self.define_proxy_receiver_property(modules, proxy, key, value, true);
        }
        if let Some(view) =
            obj_as_object(receiver).and_then(|object| object.borrow().typed_array().cloned())
        {
            if !matches!(key.data(), ValueData::Symbol(_)) {
                let name = prop_name(key);
                let index = typed_array_index(&view, &name);
                if !matches!(index, TypedArrayIndex::Ordinary) {
                    return self
                        .set_typed_array_receiver_property(modules, &view, &name, index, &value);
                }
            }
        }
        if let Some(namespace) =
            obj_as_object(receiver).and_then(|object| object.borrow().module_namespace_slot().cloned())
        {
            self.ensure_deferred_namespace_for_key(modules, receiver, key)?;
            let ValueData::String(name) = key.data() else {
                return Ok(false);
            };
            if let Some(cell) = namespace.get(name.as_str()) {
                cell.get().map_err(binding_error_value)?;
            }
            return Ok(false);
        }
        if !matches!(key.data(), ValueData::Symbol(_))
            && prop_name(key) == "length"
            && obj_as_object(receiver).is_some_and(|object| object.borrow().is_exotic_array())
        {
            let primitive = self.to_primitive(modules, value, ToPrimitiveHint::Number)?;
            let number = to_number_of_primitive(&primitive)?;
            let number = match number.data() {
                ValueData::Integer(value) => *value as f64,
                ValueData::Number(value) => *value,
                _ => unreachable!("ToNumber returned a non-number"),
            };
            if !number.is_finite()
                || number < 0.0
                || number.fract() != 0.0
                || number > u32::MAX as f64
            {
                return Err(InterpError::Throw(range_error("invalid array length")));
            }
            return Ok(set_array_length(receiver, number as u32));
        }
        Ok(set_property_checked(receiver, key, value))
    }

    pub(crate) fn set_typed_array_receiver_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        view: &js_runtime::object::TypedArrayData,
        name: &str,
        index: TypedArrayIndex,
        value: &Value,
    ) -> Result<bool, InterpError> {
        let index = match index {
            TypedArrayIndex::Ordinary => unreachable!("ordinary key reached typed receiver"),
            TypedArrayIndex::Invalid => return Ok(false),
            TypedArrayIndex::Valid(index) => index,
        };
        let numeric =
            crate::builtins::coerce_typed_array_element(self, modules, view.kind, value.clone())?;
        if view.storage.borrow().immutable {
            return Err(InterpError::Throw(type_error(
                "cannot write to an immutable ArrayBuffer",
            )));
        }
        if matches!(typed_array_index(view, name), TypedArrayIndex::Valid(current) if current == index)
        {
            let _ = crate::builtins::write_typed_array_element(view, index, &numeric);
        }
        Ok(true)
    }

    pub(crate) fn define_proxy_receiver_property(
        &mut self,
        modules: &BytecodeGraph<'_>,
        proxy: js_runtime::object::ProxyData,
        key: &Value,
        value: Value,
        create: bool,
    ) -> Result<bool, InterpError> {
        let trap = self.get_property_value(
            modules,
            &proxy.handler,
            &Value::string("defineProperty"),
            &proxy.handler,
        )?;
        if trap.is_nullish() {
            return self.set_receiver_data_property(modules, &proxy.target, key, value);
        }
        if !trap.is_function() {
            return Err(InterpError::Throw(type_error(
                "Proxy defineProperty trap is not callable",
            )));
        }
        let descriptor_object = js_runtime::object::ObjectData::new_handle();
        descriptor_object.borrow_mut().proto = self.object_prototype();
        let descriptor = Value::object(descriptor_object);
        set_property(&descriptor, &Value::string("value"), value.clone());
        if create {
            set_property(
                &descriptor,
                &Value::string("writable"),
                Value::boolean(true),
            );
            set_property(
                &descriptor,
                &Value::string("enumerable"),
                Value::boolean(true),
            );
            set_property(
                &descriptor,
                &Value::string("configurable"),
                Value::boolean(true),
            );
        }
        let accepted = self
            .call_value(
                modules,
                trap,
                vec![proxy.target.clone(), proxy_trap_key(key), descriptor],
                proxy.handler,
            )
            .map(|result| is_truthy(&result))?;
        if !accepted {
            return Ok(false);
        }
        let property_key = self.value_to_property_key(key).ok_or_else(|| {
            InterpError::Internal("Proxy defineProperty received a non-property key".into())
        })?;
        let target_descriptor = self.get_own_property(modules, &proxy.target, &property_key)?;
        let extensible = self.is_extensible_value(modules, &proxy.target)?;
        let record = crate::builtins::DescriptorRecord {
            descriptor: PropertyDescriptor::Data {
                value,
                attr: js_runtime::object::Attribute {
                    writable: create,
                    enumerable: create,
                    configurable: create,
                },
            },
            presence: crate::builtins::Presence {
                value: true,
                writable: create,
                enumerable: create,
                configurable: create,
                ..crate::builtins::Presence::default()
            },
        };
        if !crate::builtins::proxy_define_property_is_valid(extensible, &record, target_descriptor)
        {
            return Err(InterpError::Throw(type_error(
                "Proxy defineProperty trap violated the target invariant",
            )));
        }
        Ok(true)
    }

    pub(crate) fn construct_builtin_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        args: &[Value],
        new_target: &Value,
        native: Option<u16>,
    ) -> Result<Option<Value>, InterpError> {
        if matches!(native, Some(crate::builtins::id::AGGREGATE_ERROR_CTOR)) {
            let prototype = self.get_property_value(
                modules,
                new_target,
                &Value::string("prototype"),
                new_target,
            )?;
            let prototype = if prototype.is_object() {
                Some(prototype)
            } else {
                self.function_realm_error_prototype(new_target, "AggregateError")?
            };
            let value = crate::builtins::aggregate_error_create(self, modules, args, prototype)?;
            set_constructor_chain(&value, target);
            return Ok(Some(value));
        }
        if matches!(native, Some(crate::builtins::id::WEAK_REF_CTOR)) {
            let target_value = args.first().cloned().unwrap_or_else(Value::undefined);
            if !crate::builtins::can_be_held_weakly(self, &target_value) {
                return Err(InterpError::Throw(type_error(
                    "WeakRef target cannot be held weakly",
                )));
            }
            let prototype = self.get_property_value(
                modules,
                new_target,
                &Value::string("prototype"),
                new_target,
            )?;
            let prototype = if prototype.is_object() {
                Some(prototype)
            } else {
                self.function_realm_weak_ref_prototype(new_target)?
            };
            let value = crate::builtins::weak_ref_create(target_value, prototype);
            set_constructor_chain(&value, target);
            return Ok(Some(value));
        }
        if matches!(
            native,
            Some(crate::builtins::id::FINALIZATION_REGISTRY_CTOR)
        ) {
            let cleanup_callback = args.first().cloned().unwrap_or_else(Value::undefined);
            if !cleanup_callback.is_function() {
                return Err(InterpError::Throw(type_error(
                    "FinalizationRegistry cleanup callback is not callable",
                )));
            }
            let prototype = self.get_property_value(
                modules,
                new_target,
                &Value::string("prototype"),
                new_target,
            )?;
            let prototype = if prototype.is_object() {
                Some(prototype)
            } else {
                self.function_realm_finalization_registry_prototype(new_target)?
            };
            let value = crate::builtins::finalization_registry_create(cleanup_callback, prototype);
            set_constructor_chain(&value, target);
            return Ok(Some(value));
        }
        let realm = self.ctx.realm.clone();
        let array_proto = self.array_prototype();
        let Some(value) =
            crate::builtins::construct_builtin(self, modules, target, args, array_proto, &realm)?
        else {
            return Ok(None);
        };
        let prototype =
            self.get_property_value(modules, new_target, &Value::string("prototype"), new_target)?;
        if prototype.is_object() {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = Some(prototype);
            }
        } else if matches!(native, Some(crate::builtins::id::GENERATOR_FUNCTION_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto =
                    self.function_realm_generator_function_prototype(new_target)?;
            }
        } else if matches!(native, Some(crate::builtins::id::ASYNC_FUNCTION_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto =
                    self.function_realm_async_function_prototype(new_target)?;
            }
        } else if matches!(
            native,
            Some(crate::builtins::id::ASYNC_GENERATOR_FUNCTION_CTOR)
        ) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto =
                    self.function_realm_async_generator_function_prototype(new_target)?;
            }
        } else if matches!(native, Some(crate::builtins::id::DATE_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_date_prototype(new_target)?;
            }
        } else if matches!(native, Some(crate::builtins::id::FUNCTION_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_function_prototype(new_target)?;
            }
        } else if let Some(name) = native.and_then(crate::builtins::error_ctor_name) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_error_prototype(new_target, name)?;
            }
        } else if matches!(native, Some(crate::builtins::id::REGEXP_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_regexp_prototype(new_target)?;
            }
        } else if matches!(native, Some(crate::builtins::id::PROMISE_CTOR)) {
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self.function_realm_promise_prototype(new_target)?;
            }
        } else if let Some(native_id) = native.filter(|id| {
            self.function_realm_intrinsic_prototype(new_target, *id)
                .map(|proto| proto.is_some())
                .unwrap_or(false)
        }) {
            // Every remaining constructor family (wrappers, Array, ArrayBuffer
            // family, DataView, TypedArrays, Map/Set/Weak*) resolves its
            // intrinsic fallback through the shared id→realm-field table.
            if let Some(object) = obj_as_object(&value) {
                object.borrow_mut().proto = self
                    .function_realm_intrinsic_prototype(new_target, native_id)?;
            }
        } else if obj_as_object(&value).is_some() {
            // GetPrototypeFromConstructor's realm fallback consults
            // GetFunctionRealm(newTarget), which throws a TypeError for a
            // revoked Proxy newTarget even when the constructed kind has no
            // explicit fallback branch here. `active_proxy` performs exactly
            // that revoked check (a no-op for ordinary newTargets).
            self.active_proxy(new_target)?;
        }
        if let Some(view) =
            obj_as_object(&value).and_then(|object| object.borrow().data_view().cloned())
        {
            let storage = view.storage.borrow();
            if storage.detached {
                return Err(InterpError::Throw(type_error(
                    "cannot construct a DataView over a detached ArrayBuffer",
                )));
            }
            let available = storage.bytes.len().checked_sub(view.byte_offset);
            let in_bounds = match (available, view.fixed_byte_length) {
                (Some(available), Some(length)) => length <= available,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if !in_bounds {
                return Err(InterpError::Throw(range_error(
                    "DataView range exceeds the buffer",
                )));
            }
        }
        let pending_buffer_allocation = obj_as_object(&value)
            .and_then(|object| object.borrow().array_buffer().cloned())
            .is_some_and(|storage| storage.borrow().pending_allocation_error);
        if pending_buffer_allocation {
            return Err(InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string(
                    "ArrayBuffer allocation exceeds the host limit",
                )],
                "RangeError",
            )));
        }
        set_constructor_chain(&value, target);
        if matches!(
            native,
            Some(
                crate::builtins::id::MAP_CTOR
                    | crate::builtins::id::SET_CTOR
                    | crate::builtins::id::WEAK_MAP_CTOR
                    | crate::builtins::id::WEAK_SET_CTOR
            )
        ) {
            if let Some(iterable) = args.first().filter(|value| !value.is_nullish()) {
                self.initialize_collection_from_iterable(
                    modules,
                    &value,
                    iterable.clone(),
                    matches!(
                        native,
                        Some(crate::builtins::id::MAP_CTOR | crate::builtins::id::WEAK_MAP_CTOR)
                    ),
                )?;
            }
        }
        Ok(Some(value))
    }

    /// ECMAScript Construct(target, argumentsList, newTarget). All constructor
    /// entry points (`new`, `super()`, and `Reflect.construct`) share this path
    /// so allocation uses `newTarget.prototype` and the active frame observes
    /// the same `new.target` value through an inheritance chain.
    pub(crate) fn construct_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: Value,
        args: Vec<Value>,
        new_target: Value,
    ) -> Result<Value, InterpError> {
        let target_realm = target
            .as_function()
            .and_then(|function| function.object.borrow().function_realm().copied())
            .unwrap_or(self.realm_id);
        self.activate_realm(target_realm)?;
        let target_function = target
            .as_function()
            .map(|f| f.clone())
            .ok_or_else(|| InterpError::Throw(type_error("value is not a constructor")))?;
        if !target_function.is_constructor
            || !new_target
                .as_function()
                .is_some_and(|function| function.is_constructor)
        {
            return Err(InterpError::Throw(type_error("value is not a constructor")));
        }

        // Proxy exotic [[Construct]] delegates to the target or invokes the
        // handler's `construct` trap. The Proxy's own function payload exists
        // only to carry callability/constructability; target execution always
        // flows through this internal-method boundary.
        if let Some(proxy) = self.active_proxy(&target)? {
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("construct"),
                &proxy.handler,
            )?;
            if trap.is_nullish() {
                return self.construct_value(modules, proxy.target, args, new_target);
            }
            if !trap.is_function() {
                return Err(InterpError::Throw(type_error(
                    "Proxy construct trap is not callable",
                )));
            }
            let arguments = make_array(args, self.array_prototype());
            let result = self.call_value(
                modules,
                trap,
                vec![proxy.target, arguments, new_target],
                proxy.handler,
            )?;
            if !result.is_object() {
                return Err(InterpError::Throw(type_error(
                    "Proxy construct trap must return an object",
                )));
            }
            return Ok(result);
        }

        // BoundFunctionExoticObject.[[Construct]] delegates to its target,
        // prepending bound arguments. When the bound function itself is the
        // newTarget, replace it with the target so allocation consults the
        // target's `prototype` (bound functions deliberately have no own one).
        if let Some(bound_target) = target_function.bound_target.as_deref().cloned() {
            let mut combined = target_function.bound_args.clone();
            combined.extend(args);
            let same_new_target = match (obj_as_object(&target), obj_as_object(&new_target)) {
                (Some(target), Some(new_target)) => Gc::ptr_eq(target, new_target),
                _ => false,
            };
            let effective_new_target = if same_new_target {
                bound_target.clone()
            } else {
                new_target
            };
            return self.construct_value(modules, bound_target, combined, effective_new_target);
        }

        // `%Iterator%` has deliberately unusual [[Construct]] semantics: it
        // rejects `new Iterator()` but remains usable as a base class. The
        // target/newTarget pair is only simultaneously available at this
        // boundary, so enforce the active-function identity rule here rather
        // than guessing inside the native body.
        if matches!(
            target_function.native,
            Some(crate::builtins::id::ITERATOR_CTOR)
        ) {
            let same_target = match (obj_as_object(&target), obj_as_object(&new_target)) {
                (Some(target), Some(new_target)) => Gc::ptr_eq(target, new_target),
                _ => false,
            };
            if same_target {
                return Err(InterpError::Throw(type_error(
                    "Iterator cannot be constructed directly",
                )));
            }
            let prototype = self.get_property_value(
                modules,
                &new_target,
                &Value::string("prototype"),
                &new_target,
            )?;
            let prototype = if prototype.is_object() {
                prototype
            } else {
                self.function_realm_iterator_prototype(&new_target)?
            };
            let instance = js_runtime::object::ObjectData::new_handle();
            instance.borrow_mut().proto = Some(prototype);
            let value = Value::object(instance);
            set_constructor_chain(&value, &target);
            return Ok(value);
        }

        // Wrapper/collection constructors create branded exotic values in the
        // builtin layer. Their allocation algorithms validate/coerce arguments
        // before OrdinaryCreateFromConstructor observes `newTarget.prototype`,
        // so create the branded value first and only then re-home it. When the
        // observed prototype is not an Object, retain the intrinsic prototype
        // selected by the builtin rather than falling back to Object.prototype.
        if let Some(value) = self.construct_builtin_value(
            modules,
            &target,
            &args,
            &new_target,
            target_function.native,
        )? {
            return Ok(value);
        }

        // 27.5.3.1 step 2 runs before OrdinaryCreateFromConstructor: a
        // non-callable executor must TypeError without reading
        // NewTarget.prototype (whose getter may be observably abrupt).
        if matches!(target_function.native, Some(crate::builtins::id::PROMISE_CTOR))
            && !self.is_callable_value(args.first().unwrap_or(&Value::undefined()))?
        {
            return Err(InterpError::Throw(type_error(
                "Promise executor is not callable",
            )));
        }
        let prototype = self.get_property_value(
            modules,
            &new_target,
            &Value::string("prototype"),
            &new_target,
        )?;
        let prototype = if prototype.is_object() {
            prototype
        } else if matches!(target_function.native, Some(crate::builtins::id::PROMISE_CTOR)) {
            self.function_realm_promise_prototype(&new_target)?
                .unwrap_or_else(Value::null)
        } else if let Some(name) = target_function.native.and_then(crate::builtins::error_ctor_name)
        {
            // The Error family's intrinsicDefaultProto is the constructor
            // realm's `%XxxErrorPrototype%`, not `%ObjectPrototype%`.
            self.function_realm_error_prototype(&new_target, name)?
                .unwrap_or_else(|| {
                    js_runtime::value::Value::object(js_runtime::object::ObjectData::new_handle())
                })
        } else {
            self.function_realm_object_prototype(&new_target)?
        };

        let derived = target_function.superclass.is_some();
        let this = if derived {
            Value::undefined()
        } else {
            let instance = js_runtime::object::ObjectData::new_handle();
            instance.borrow_mut().proto = Some(prototype);
            let this = Value::object(instance);
            self.initialize_instance_elements(modules, &target, &this)?;
            set_constructor_chain(&this, &target);
            this
        };
        self.call_value_mode(modules, target, args, this, true, Some(new_target))
    }

    /// CreateListFromArrayLike for host-visible invocation APIs such as
    /// `Reflect.construct`. Unlike the bytecode helper used for compiler-made
    /// argument arrays, this accepts any Object and performs observable
    /// `[[Get]]` operations for `length` and each indexed element.
    pub(crate) fn create_list_from_array_like(
        &mut self,
        modules: &BytecodeGraph<'_>,
        arguments: Value,
    ) -> Result<Vec<Value>, InterpError> {
        if !arguments.is_object() {
            return Err(InterpError::Throw(type_error(
                "argument list is not an object",
            )));
        }
        let length =
            self.get_property_value(modules, &arguments, &Value::string("length"), &arguments)?;
        let primitive = self.to_primitive(modules, length, ToPrimitiveHint::Number)?;
        let numeric = to_number_of_primitive(&primitive)?;
        let number = match numeric.data() {
            ValueData::Integer(value) => *value as f64,
            ValueData::Number(value) => *value,
            _ => unreachable!("ToNumber returned a non-number"),
        };
        let length = if number.is_nan() || number <= 0.0 {
            0
        } else {
            number.floor().min(9_007_199_254_740_991.0) as usize
        };
        // Engines may impose an implementation limit on argument-list size;
        // reject before allocation/iteration rather than risking host OOM.
        if length > 1_000_000 {
            return Err(InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string("argument list is too large")],
                "RangeError",
            )));
        }
        let mut values = Vec::with_capacity(length);
        for index in 0..length {
            values.push(self.get_property_value(
                modules,
                &arguments,
                &Value::string(index.to_string()),
                &arguments,
            )?);
        }
        Ok(values)
    }

    /// AddEntriesFromIterable for Map/Set construction. The adder is obtained
    /// from the newly-created receiver after its `newTarget.prototype` has been
    /// installed, so subclass overrides are observable. Every abrupt completion
    /// after iterator acquisition closes the iterator while preserving the
    /// original error.
    pub(crate) fn initialize_collection_from_iterable(
        &mut self,
        modules: &BytecodeGraph<'_>,
        target: &Value,
        iterable: Value,
        map: bool,
    ) -> Result<(), InterpError> {
        let adder_name = if map { "set" } else { "add" };
        let adder = self.get_property_value(modules, target, &Value::string(adder_name), target)?;
        if !adder.is_function() {
            return Err(InterpError::Throw(type_error(
                "collection adder is not callable",
            )));
        }
        let record = self.get_iterator_record(modules, iterable, false)?;
        let record = iterator_record_value(record);
        loop {
            let result = match self.iterator_step(modules, &record) {
                Ok(Some(result)) => result,
                Ok(None) => return Ok(()),
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            };
            let item = match self.iterator_value(modules, &result) {
                Ok(item) => item,
                Err(error) => {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(error);
                }
            };
            let arguments = if map {
                if !item.is_object() {
                    self.iterator_close_on_abrupt(modules, &record);
                    return Err(InterpError::Throw(type_error(
                        "Map iterable entry is not an object",
                    )));
                }
                let key = match self.get_property_value(modules, &item, &Value::string("0"), &item)
                {
                    Ok(value) => value,
                    Err(error) => {
                        self.iterator_close_on_abrupt(modules, &record);
                        return Err(error);
                    }
                };
                let value =
                    match self.get_property_value(modules, &item, &Value::string("1"), &item) {
                        Ok(value) => value,
                        Err(error) => {
                            self.iterator_close_on_abrupt(modules, &record);
                            return Err(error);
                        }
                    };
                vec![key, value]
            } else {
                vec![item]
            };
            if let Err(error) = self.call_value(modules, adder.clone(), arguments, target.clone()) {
                self.iterator_close_on_abrupt(modules, &record);
                return Err(error);
            }
        }
    }

    /// ArraySpeciesCreate step 6.a: a foreign realm's intrinsic `%Array%`
    /// constructor is treated as `undefined`, causing allocation in the
    /// current realm without consulting the foreign constructor's @@species.
    pub(crate) fn is_foreign_intrinsic_array_constructor(
        &self,
        candidate: &Value,
    ) -> Result<bool, InterpError> {
        let Some(function) = candidate.as_function() else {
            return Ok(false);
        };
        let realm_id = function
            .object
            .borrow()
            .function_realm()
            .copied()
            .unwrap_or(self.realm_id);
        if realm_id == self.realm_id {
            return Ok(false);
        }
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let is_intrinsic = context
            .realm
            .borrow()
            .globals
            .get("Array")
            .is_some_and(|intrinsic| same_value_runtime(candidate, intrinsic));
        Ok(is_intrinsic)
    }

}



/// One prototype-chain level's lookup result inside `get_property_value`'s
/// single-borrow walk. `Proxy` / `Deferred` need their own borrow or `&mut
/// self`, so they pass out of the borrow scope as markers.
enum WalkOutcome {
    /// Own data-property hit — the value, ready to return.
    Value(Value),
    /// Own accessor hit — the getter (possibly absent → `undefined`).
    Accessor(Option<Value>),
    /// This level is a Proxy — re-enter `get_property_value` for the trap.
    Proxy,
    /// This level is a deferred namespace — materialize, then re-read once.
    Deferred,
    /// Not found here; keep walking with the next prototype.
    Miss(Option<Value>),
}

/// Proxy trap arguments carry the spec's property-key form (String/Symbol).
/// `ToPropertyKey`'s Integer pass-through (array-index `a[i]`) is normalized
/// to its decimal string here, at the JS-observable boundary.
pub(crate) fn proxy_trap_key(key: &Value) -> Value {
    match key.data() {
        ValueData::Integer(i) => Value::string(i.to_string()),
        _ => key.clone(),
    }
}

/// Convert a property-key value to its canonical string name.
pub(crate) fn prop_name(key: &Value) -> String {
    match key.data() {
        ValueData::String(s) => s.as_str().to_string(),
        ValueData::Integer(i) => i.to_string(),
        ValueData::Number(n) => format_number(*n),
        ValueData::Boolean(b) => b.to_string(),
        ValueData::Null => "null".to_string(),
        ValueData::Undefined => "undefined".to_string(),
        _ => to_string(key),
    }
}

/// Parse `name` as an ECMA-262 array index (6.1.7.1 / 9.4.2): a string that is
/// the canonical `ToString(ToUint32(P))` form AND not `2^32-1`. "00", "01",
/// "1.0", "+1", "-1", "1e0" and friends all fail (their canonical form differs),
/// so `arguments["00"]` is an ordinary property, never a mapped index.
pub(crate) fn array_index(name: &str) -> Option<usize> {
    js_runtime::object::canonical_array_index(name)
}

/// Canonical array index of a not-yet-stringified property key. Integer and
/// integral-number keys convert without allocating; string keys parse. A
/// non-canonical key (negative, fractional, `>= 2^32-1`, "01") yields `None`
/// and the caller falls back to ordinary named-property handling.
pub(crate) fn key_as_array_index(key: &Value) -> Option<usize> {
    match key.data() {
        ValueData::Integer(i) if *i >= 0 => Some(*i as usize),
        ValueData::Number(n)
            if n.fract() == 0.0 && *n >= 0.0 && *n <= (u32::MAX - 1) as f64 =>
        {
            Some(*n as usize)
        }
        ValueData::String(s) => array_index(s.as_str()),
        _ => None,
    }
}

/// Dense-element lookup on `object` at `index`: `Some(value)` for a live
/// element, `None` for a hole, an out-of-vector index, or a non-dense object
/// (callers then continue with the dictionary/proto walk). Shared by the get
/// fast paths.
pub(crate) fn dense_element(object: &Value, index: usize) -> Option<Value> {
    let handle = obj_as_object(object)?;
    let data = handle.borrow();
    let elements = data.elements.as_deref()?;
    let slot = elements.get(index)?;
    if slot.is_array_hole() {
        None
    } else {
        Some(slot.clone())
    }
}

/// Result of interpreting a string property key on an integer-indexed exotic
/// object. Canonical numeric strings never fall through to ordinary property
/// lookup, even when they do not denote a valid element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypedArrayIndex {
    Ordinary,
    Invalid,
    Valid(usize),
}

/// ECMA-262 CanonicalNumericIndexString, followed by IsValidIntegerIndex for
/// the supplied TypedArray view. `-0` is canonical but never a valid index.
pub(crate) fn typed_array_index(
    view: &js_runtime::object::TypedArrayData,
    name: &str,
) -> TypedArrayIndex {
    let number = if name == "-0" {
        -0.0
    } else {
        let Ok(number) = name.parse::<f64>() else {
            return TypedArrayIndex::Ordinary;
        };
        if prop_name(&Value::number(number)) != name {
            return TypedArrayIndex::Ordinary;
        }
        number
    };
    if !number.is_finite()
        || number.fract() != 0.0
        || number < 0.0
        || (number == 0.0 && number.is_sign_negative())
        || number > usize::MAX as f64
    {
        return TypedArrayIndex::Invalid;
    }
    let index = number as usize;
    if index as f64 != number || index >= view.current_length().unwrap_or(0) {
        TypedArrayIndex::Invalid
    } else {
        TypedArrayIndex::Valid(index)
    }
}

/// `obj[key]` / `obj.key`. Walks the prototype chain; returns `undefined` for
/// missing properties (no throw in the milestone subset). Strings expose
/// `.length` and integer indexing.
pub(crate) fn get_property(obj: &Value, key: &Value) -> Value {
    get_property_checked(obj, key).unwrap_or_else(|_| Value::undefined())
}

pub(crate) fn get_property_checked(
    obj: &Value,
    key: &Value,
) -> Result<Value, js_runtime::value::BindingError> {
    if let ValueData::Symbol(symbol) = key.data() {
        let Some(handle) = obj_as_object(obj) else {
            return Ok(Value::undefined());
        };
        let mut current = Some(handle.clone());
        while let Some(object) = current {
            let data = object.borrow();
            if let Some(PropertyDescriptor::Data { value, .. }) =
                data.symbol_properties.get(&symbol.id)
            {
                return Ok(value.clone());
            }
            current = data.proto.as_ref().and_then(obj_as_object).cloned();
        }
        return Ok(Value::undefined());
    }
    let name = prop_name(key);
    Ok(get_property_string_checked(obj, &name)?.unwrap_or_else(Value::undefined))
}

/// String-keyed [[Get]] without allocating a temporary UTF-16 `Value` or an
/// owned property name. Bytecode name operands already live in the constant
/// pool, so global lookup can borrow their `&str` for the entire operation.
/// `None` distinguishes a missing property from a present property whose value
/// is `undefined`.
pub(crate) fn get_property_string_checked(
    obj: &Value,
    name: &str,
) -> Result<Option<Value>, js_runtime::value::BindingError> {
    if let Some(value) = crate::builtins::native_static_value(obj, name) {
        return Ok(Some(value));
    }
    // Known builtin instance methods on arrays/strings resolve to shared
    // singleton native fns (one cached Value per id, no per-lookup alloc).
    if let Some(bid) = crate::builtins::builtin_method_id(obj, name) {
        return Ok(Some(crate::builtins::builtin_method_value(bid, name)));
    }
    // Primitive string: `.length` and index access.
    if let ValueData::String(s) = obj.data() {
        if name == "length" {
            return Ok(Some(Value::integer(s.len() as i32)));
        }
        if let Ok(i) = name.parse::<usize>() {
            if let Some(code_unit) = s.code_units().get(i) {
                return Ok(Some(Value::string(JsString::from_code_units(vec![
                    *code_unit,
                ]))));
            }
        }
        return Ok(None);
    }
    // Objects (incl. arrays): dictionary lookup + proto chain.
    let Some(handle) = obj_as_object(obj) else {
        return Ok(None);
    };
    if let Some(view) = handle.borrow().typed_array().cloned() {
        match typed_array_index(&view, &name) {
            TypedArrayIndex::Valid(index) => {
                return Ok(Some(view.get(index).unwrap_or_else(Value::undefined)));
            }
            TypedArrayIndex::Invalid => return Ok(None),
            TypedArrayIndex::Ordinary => {}
        }
    }
    // Arguments Exotic Object: a live mapped numeric index delegates to the
    // shared parameter cell (two-way binding with the formal parameter). Only
    // canonical array indices map; "00"/"01"/"1.0" are ordinary properties.
    // `length`/`callee`/`caller` are REAL own properties installed at call
    // entry, so they fall through to the ordinary walk below.
    if let Some(args) = handle.borrow().arguments().cloned() {
        if let Some(index) = array_index(&name) {
            if args.mapped
                && index < args.parameter_cells.len()
                && !args.deleted.get(index).copied().unwrap_or(true)
            {
                if let Some(cell) = &args.parameter_cells[index] {
                    return Ok(Some(cell.get().unwrap_or_else(|_| Value::undefined())));
                }
            }
        }
    }
    let mut cur = Some(handle.clone());
    while let Some(h) = cur {
        let b = h.borrow();
        if let Some(namespace) = &b.module_namespace_slot() {
            return match namespace.get(name) {
                Some(cell) => cell.get().map(Some),
                None => Ok(None),
            };
        }
        // Dense elements on this chain level answer before the dictionary.
        if let Some(elements) = b.elements.as_deref() {
            if let Some(index) = array_index(name) {
                if let Some(slot) = elements.get(index) {
                    if !slot.is_array_hole() {
                        return Ok(Some(slot.clone()));
                    }
                }
            }
        }
        if let Some(desc) = b.properties.get(name) {
            return Ok(Some(match desc {
                js_runtime::object::PropertyDescriptor::Data { value, .. } => value.clone(),
                js_runtime::object::PropertyDescriptor::Accessor { get, .. } => {
                    // Accessors aren't invoked in the milestone subset.
                    get.clone().unwrap_or_else(Value::undefined)
                }
            }));
        }
        cur = b.proto.as_ref().and_then(|v| obj_as_object(v)).cloned();
    }
    Ok(None)
}

pub(crate) fn is_object_value(value: &Value) -> bool {
    matches!(
        value.data(),
        ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(..)
    )
}

/// ECMAScript `HasProperty`: own lookup followed by the prototype chain.
pub(crate) fn has_property(obj: &Value, key: &Value) -> bool {
    if let ValueData::Symbol(symbol) = key.data() {
        let Some(handle) = obj_as_object(obj) else {
            return false;
        };
        let mut current = Some(handle.clone());
        while let Some(object) = current {
            let data = object.borrow();
            if data.symbol_properties.contains_key(&symbol.id) {
                return true;
            }
            current = data.proto.as_ref().and_then(obj_as_object).cloned();
        }
        return false;
    }
    let name = prop_name(key);
    if crate::builtins::builtin_method_id(obj, &name).is_some() {
        return true;
    }
    let Some(handle) = obj_as_object(obj) else {
        return false;
    };
    // Arguments Exotic Object: an index exists only when an argument was
    // supplied — an arbitrary numeric index must NOT be reported present
    // (ECMA-262 HasProperty → [[GetOwnProperty]] → the installed data-property
    // snapshot). `length`/`callee`/`caller` are real own properties and resolve
    // through the ordinary own/proto walk below.
    let mut current = Some(handle.clone());
    while let Some(object) = current {
        let data = object.borrow();
        if let Some(view) = &data.typed_array() {
            match typed_array_index(view, &name) {
                TypedArrayIndex::Valid(_) => return true,
                TypedArrayIndex::Invalid => return false,
                TypedArrayIndex::Ordinary => {}
            }
        }
        if data
            .module_namespace_slot()
            .as_ref()
            .is_some_and(|namespace| namespace.contains_key(&name))
            || data.properties.contains_key(&name)
        {
            return true;
        }
        // Dense elements report present unless the slot is a hole.
        if let Some(elements) = data.elements.as_deref() {
            if let Some(index) = array_index(&name) {
                if let Some(slot) = elements.get(index) {
                    if !slot.is_array_hole() {
                        return true;
                    }
                }
            }
        }
        current = data.proto.as_ref().and_then(obj_as_object).cloned();
    }
    false
}

/// Delete an own property, respecting its `[[Configurable]]` attribute, with
/// strict-mode semantics: a non-configurable own property in strict mode throws
/// `TypeError` instead of returning `false` (ECMA-262 [[Delete]] for
/// ordinary objects — the arguments-object `[[Delete]]` delegates to it).
///
/// `strict` selects the caller's reference semantics. The sloppy `Ok(false)`
/// return is what `Reflect.deleteProperty` observes (it never throws on a
/// failed delete); the strict `Err(Throw(TypeError))` is what a `delete`
/// expression compiled under strict mode raises.
pub(crate) fn delete_property_strict(
    obj: &Value,
    key: &Value,
    strict: bool,
) -> Result<bool, InterpError> {
    let Some(handle) = obj_as_object(obj) else {
        return Ok(true);
    };
    if let ValueData::Symbol(symbol) = key.data() {
        let configurable = match handle.borrow().symbol_properties.get(&symbol.id) {
            Some(js_runtime::object::PropertyDescriptor::Data { attr, .. })
            | Some(js_runtime::object::PropertyDescriptor::Accessor { attr, .. }) => {
                attr.configurable
            }
            None => return Ok(true),
        };
        if configurable {
            handle.borrow_mut().remove_symbol_property(symbol.id);
            return Ok(true);
        }
        if strict {
            return Err(InterpError::Throw(type_error(
                "Cannot delete property: property is non-configurable",
            )));
        }
        return Ok(false);
    }
    let name = prop_name(key);
    if let Some(view) = handle.borrow().typed_array().cloned() {
        match typed_array_index(&view, &name) {
            TypedArrayIndex::Valid(_) => {
                if strict {
                    return Err(InterpError::Throw(type_error(
                        "Cannot delete a TypedArray element",
                    )));
                }
                return Ok(false);
            }
            TypedArrayIndex::Invalid => return Ok(true),
            TypedArrayIndex::Ordinary => {}
        }
    }
    // Arguments Exotic Object: `delete arguments[i]` on a mapped index breaks
    // the parameter-cell mapping (the property is configurable, so the delete
    // succeeds) — subsequent reads/writes no longer touch the formal parameter
    // (ECMA-262 §10.4.4 arguments [[Delete]]). The mapping is only broken on a
    // SUCCESSFUL delete: a non-configurable mapped index (from a prior
    // `defineProperty(arguments, i, {configurable:false})`) returns false (or
    // throws in strict mode) and keeps the mapping live.
    let breaks_mapping = if let Some(index) = crate::interp::array_index(&name) {
        handle.borrow().arguments().is_some_and(|args| {
            args.mapped
                && index < args.parameter_cells.len()
                && !args.deleted.get(index).copied().unwrap_or(true)
        })
    } else {
        false
    };
    let configurable = {
        let data = handle.borrow();
        if let Some(namespace) = &data.module_namespace_slot() {
            // Module namespace exotic [[Delete]]: deleting an exported binding
            // returns false (strict mode: throws TypeError — module code is
            // always strict). A non-exported key deletes successfully.
            let exported = namespace.contains_key(&name);
            if exported && strict {
                return Err(InterpError::Throw(type_error(
                    "Cannot delete property: module namespace export is non-configurable",
                )));
            }
            return Ok(!exported);
        }
        match data.properties.get(&name) {
            Some(js_runtime::object::PropertyDescriptor::Data { attr, .. })
            | Some(js_runtime::object::PropertyDescriptor::Accessor { attr, .. }) => {
                attr.configurable
            }
            // Dense-mode deletes (a live element slot) go through the same
            // `remove_string_property` tail below; a miss there is an absent
            // property and trivially succeeds.
            None => true,
        }
    };
    if !configurable {
        if strict {
            return Err(InterpError::Throw(type_error(
                "Cannot delete property: property is non-configurable",
            )));
        }
        return Ok(false);
    }
    handle.borrow_mut().remove_string_property(&name);
    // Break the mapping only now that the delete actually succeeded (it must be
    // configurable, which we just verified). Mark the index broken via a
    // copy-on-write `Rc::make_mut` of the ArgumentsData (cheap: only this one
    // object holds the Rc).
    if breaks_mapping {
        let mut data = handle.borrow_mut();
        if let Some(args_rc) = data.arguments_mut() {
            let args_mut = std::rc::Rc::make_mut(args_rc);
            if let Some(index) = crate::interp::array_index(&name) {
                if index < args_mut.deleted.len() {
                    args_mut.deleted[index] = true;
                }
            }
        }
    }
    Ok(true)
}

/// Sloppy-mode delete: never throws, returns whether the property was removed.
pub(crate) fn delete_property(obj: &Value, key: &Value) -> bool {
    delete_property_strict(obj, key, false).unwrap_or(false)
}

pub(crate) fn set_property_checked(obj: &Value, key: &Value, value: Value) -> bool {
    let Some(handle) = obj_as_object(obj) else {
        return true; // silently ignore writes to primitives.
    };
    if handle.borrow().module_namespace_slot().is_some() {
        return false;
    }
    if let ValueData::Symbol(symbol) = key.data() {
        if handle.borrow().non_extensible()
            && !handle.borrow().symbol_properties.contains_key(&symbol.id)
        {
            return false;
        }
        let mut data = handle.borrow_mut();
        if let Some(PropertyDescriptor::Data { value: slot, attr }) =
            data.symbol_properties.get_mut(&symbol.id)
        {
            if !attr.writable {
                return false;
            }
            *slot = value;
            return true;
        }
        data.symbol_properties.insert(
            symbol.id,
            js_runtime::object::PropertyDescriptor::data(value),
        );
        return true;
    }
    let name = prop_name(key);
    set_property_string_checked(obj, &name, value)
}

/// String-keyed [[Set]] counterpart to `get_property_string_checked`. Existing
/// properties are updated through a borrowed name; allocation occurs only when
/// a genuinely new property is created.
pub(crate) fn set_property_string_checked(obj: &Value, name: &str, value: Value) -> bool {
    let Some(handle) = obj_as_object(obj) else {
        return true;
    };
    if handle.borrow().module_namespace_slot().is_some() {
        return false;
    }
    // Arguments Exotic Object: writing a mapped numeric index forwards to
    // the shared parameter cell (two-way binding with the formal parameter)
    // — but only while the mapping is live (not deleted). A `None` cell means
    // that index is not mapped (missing arg / duplicate name / non-identifier
    // formal) and the write falls through to an ordinary own-property
    // assignment. Once deleted, the write is an ordinary own-property
    // assignment too.
    if let Some(args) = handle.borrow().arguments().cloned() {
        if let Some(index) = crate::interp::array_index(name) {
            if args.mapped
                && index < args.parameter_cells.len()
                && !args.deleted.get(index).copied().unwrap_or(true)
            {
                if let Some(cell) = &args.parameter_cells[index] {
                    let _ = cell.set_mutable(value);
                    return true;
                }
            }
        }
    }
    let is_array = handle.borrow().is_exotic_array();
    if is_array && name == "length" {
        let length = match value.data() {
            ValueData::Integer(value) if *value >= 0 => Some(*value as u32),
            ValueData::Number(value)
                if value.is_finite()
                    && *value >= 0.0
                    && value.fract() == 0.0
                    && *value <= u32::MAX as f64 =>
            {
                Some(*value as u32)
            }
            _ => None,
        };
        return length.is_some_and(|length| set_array_length(obj, length));
    }
    // Dense element write: a canonical index on a dense array (or an array
    // that can become dense) writes the vector directly — no dictionary key,
    // no allocation. A live slot always writes in place (dense slots carry
    // default writable attributes; freeze/seal degrade first). Adding at a
    // hole or past the end needs extensibility and a tolerable gap;
    // otherwise degrade and let the dictionary path below take over.
    if is_array {
        if let Some(index) = array_index(name) {
            let mut b = handle.borrow_mut();
            if let Some(elements) = b.elements.as_deref_mut() {
                if let Some(slot) = elements.get_mut(index) {
                    if !slot.is_array_hole() {
                        *slot = value;
                        return true;
                    }
                }
            }
            if !b.non_extensible() && !b.properties.contains_key(name) {
                if b.set_dense_element(index, value.clone()) {
                    return true;
                }
                b.degrade_elements();
            } else if b.elements.is_some() {
                b.degrade_elements();
            }
        }
    }
    let new_len = if is_array { array_index(name) } else { None };
    let mut b = handle.borrow_mut();
    if b.non_extensible() && !b.properties.contains_key(name) {
        return false;
    }
    if let Some(descriptor) = b.properties.get_mut(name) {
        match descriptor {
            PropertyDescriptor::Data { value: slot, attr } if attr.writable => *slot = value,
            PropertyDescriptor::Data { .. } | PropertyDescriptor::Accessor { .. } => return false,
        }
    } else {
        b.insert_string_property(
            name.to_owned(),
            js_runtime::object::PropertyDescriptor::data(value),
        );
    }
    if let Some(idx) = new_len {
        let cur = b
            .properties
            .get("length")
            .and_then(|d| match d {
                js_runtime::object::PropertyDescriptor::Data { value, .. } => Some(value.clone()),
                _ => None,
            })
            .and_then(|v| match v.data() {
                ValueData::Integer(i) => Some(*i as usize),
                ValueData::Number(n) => Some(*n as usize),
                _ => None,
            })
            .unwrap_or(0);
        if idx >= cur {
            if let Some(PropertyDescriptor::Data { value, .. }) = b.properties.get_mut("length") {
                *value = array_length_value((idx + 1) as u32);
            }
        }
    }
    true
}

pub(crate) fn array_length_value(length: u32) -> Value {
    if let Ok(length) = i32::try_from(length) {
        Value::integer(length)
    } else {
        Value::number(length as f64)
    }
}

pub(crate) fn set_array_length(array: &Value, new_length: u32) -> bool {
    let Some(object) = obj_as_object(array) else {
        return false;
    };
    let mut data = object.borrow_mut();
    let Some(PropertyDescriptor::Data { value, attr }) = data.properties.get("length") else {
        return false;
    };
    if !attr.writable {
        return false;
    }
    let old_length = match value.data() {
        ValueData::Integer(value) => (*value).max(0) as u32,
        ValueData::Number(value) => *value as u32,
        _ => 0,
    };
    // Dense mode: shrink truncates the materialized vector (dense slots are
    // always configurable, so the non-configurable bail-out below cannot
    // trigger). GROWING must NOT materialize: `a.length = 1e9` is legal and
    // lazily-backed, so `elements` stays a possibly-short prefix cache and
    // every read path treats `index >= elements.len()` as a hole.
    if new_length < old_length {
        if let Some(elements) = &mut data.elements {
            elements.truncate(new_length as usize);
        }
    }
    if new_length < old_length {
        let mut indices: Vec<u32> = data
            .properties
            .keys()
            .filter_map(|name| array_index(&name).map(|index| index as u32))
            .filter(|index| *index >= new_length)
            .collect();
        indices.sort_unstable_by(|a, b| b.cmp(a));
        for index in indices {
            let name = index.to_string();
            if data
                .properties
                .get(&name)
                .is_some_and(|descriptor| !descriptor.configurable())
            {
                if let Some(PropertyDescriptor::Data { value, .. }) =
                    data.properties.get_mut("length")
                {
                    *value = array_length_value(index + 1);
                }
                return false;
            }
            data.remove_string_property(&name);
        }
    }
    if let Some(PropertyDescriptor::Data { value, .. }) = data.properties.get_mut("length") {
        *value = array_length_value(new_length);
    }
    true
}

pub(crate) fn define_own_property(
    object: &js_runtime::object::JsObject,
    key: &Value,
    descriptor: PropertyDescriptor,
) -> bool {
    let mut data = object.borrow_mut();
    let current = match key.data() {
        ValueData::Symbol(symbol) => data.symbol_properties.get(&symbol.id),
        _ => data.properties.get(&prop_name(key)),
    };
    if current.is_none() && data.non_extensible() {
        return false;
    }
    if let Some(current) = current {
        let current_attr = match current {
            PropertyDescriptor::Data { attr, .. } | PropertyDescriptor::Accessor { attr, .. } => {
                *attr
            }
        };
        let new_attr = match &descriptor {
            PropertyDescriptor::Data { attr, .. } | PropertyDescriptor::Accessor { attr, .. } => {
                *attr
            }
        };
        if !current_attr.configurable
            && (new_attr.configurable || new_attr.enumerable != current_attr.enumerable)
        {
            return false;
        }
        if let PropertyDescriptor::Data {
            value: current_value,
            attr: current_attr,
        } = current
        {
            if !current_attr.configurable && !current_attr.writable {
                let PropertyDescriptor::Data {
                    value: new_value,
                    attr: new_attr,
                } = &descriptor
                else {
                    return false;
                };
                if new_attr.writable || !same_value_runtime(current_value, new_value) {
                    return false;
                }
            }
        } else if !current_attr.configurable
            && matches!(descriptor, PropertyDescriptor::Data { .. })
        {
            return false;
        }
    }
    match key.data() {
        ValueData::Symbol(symbol) => {
            data.insert_symbol_property(symbol.id, descriptor);
        }
        _ => {
            data.insert_string_property(prop_name(key), descriptor);
        }
    }
    true
}

pub(crate) fn property_descriptor_value(descriptor: &PropertyDescriptor) -> Value {
    let value = Value::object(js_runtime::object::ObjectData::new_handle());
    match descriptor {
        PropertyDescriptor::Data {
            value: property_value,
            attr,
        } => {
            set_property(&value, &Value::string("value"), property_value.clone());
            set_property(
                &value,
                &Value::string("writable"),
                Value::boolean(attr.writable),
            );
            set_property(
                &value,
                &Value::string("enumerable"),
                Value::boolean(attr.enumerable),
            );
            set_property(
                &value,
                &Value::string("configurable"),
                Value::boolean(attr.configurable),
            );
        }
        PropertyDescriptor::Accessor { get, set, attr } => {
            set_property(
                &value,
                &Value::string("get"),
                get.clone().unwrap_or_else(Value::undefined),
            );
            set_property(
                &value,
                &Value::string("set"),
                set.clone().unwrap_or_else(Value::undefined),
            );
            set_property(
                &value,
                &Value::string("enumerable"),
                Value::boolean(attr.enumerable),
            );
            set_property(
                &value,
                &Value::string("configurable"),
                Value::boolean(attr.configurable),
            );
        }
    }
    value
}

/// Construct an array-object from a vec of values (sets numeric indices + length).
///
/// `array_proto` is the realm's `%ArrayPrototype%`, threaded explicitly so the
/// result links to the *current* realm's prototypes without any thread-local
/// (which would break multi-realm isolation on one thread). Callers with an
/// interpreter pass [`Interpreter::array_prototype`]; the few creation paths
/// that have no realm (host bootstrapping) pass `None`.
pub(crate) fn make_array(vals: Vec<Value>, array_proto: Option<Value>) -> Value {
    let o = js_runtime::object::ObjectData::new_handle();
    {
        let mut b = o.borrow_mut();
        b.class = "Array";
        b.set_is_exotic_array(true);
        b.proto = array_proto;
        // Insert through `insert_string_property` so `property_order` stays in
        // lockstep (a raw HashMap insert desynchronizes the two and forces the
        // lexicographic rebuild, losing the spec's index→length→creation
        // order). Array [[OwnPropertyKeys]]: indices ascending, then `length`
        // (it exists from creation, before any later string key).
        for (i, v) in vals.iter().enumerate() {
            b.insert_string_property(
                i.to_string(),
                js_runtime::object::PropertyDescriptor::data(v.clone()),
            );
        }
        b.insert_string_property(
            "length".to_string(),
            js_runtime::object::PropertyDescriptor::data_with(
                Value::integer(vals.len() as i32),
                // Array `length` is non-enumerable, non-configurable (spec).
                js_runtime::object::Attribute {
                    writable: true,
                    enumerable: false,
                    configurable: false,
                },
            ),
        );
    }
    Value::object(o)
}

/// Allocate an Array exotic object with holes and the requested `length`.
/// This is the one-numeric-argument branch of the Array constructor; unlike
/// `make_array(vec![n], ...)`, it must not create an own property at index 0.
pub(crate) fn make_array_with_length(length: u32, array_proto: Option<Value>) -> Value {
    let value = make_array(Vec::new(), array_proto);
    let updated = set_array_length(&value, length);
    debug_assert!(updated, "fresh array length must be writable");
    value
}

/// Read an array/object's numeric length (0 for non-arrays).
pub(crate) fn array_len(arr: &Value) -> usize {
    match arr.data() {
        ValueData::Object(o) => {
            let b = o.borrow();
            if let Some(view) = &b.typed_array() {
                return view.current_length().unwrap_or(0);
            }
            // The `length` property is the logical truth: dense `elements`
            // may be a lazily-materialized prefix shorter than it
            // (`new Array(1e9)` allocates nothing).
            b.properties
                .get("length")
                .and_then(|d| match d {
                    js_runtime::object::PropertyDescriptor::Data { value, .. } => {
                        Some(value.clone())
                    }
                    _ => None,
                })
                .and_then(|v| match v.data() {
                    ValueData::Integer(i) => Some(*i as usize),
                    ValueData::Number(n) => Some(*n as usize),
                    _ => None,
                })
                .unwrap_or(0)
        }
        ValueData::String(s) => s.len(),
        _ => 0,
    }
}

/// Read element `i` of an array (undefined if missing).
pub(crate) fn array_get(arr: &Value, i: usize) -> Value {
    if let ValueData::Object(_) = arr.data() {
        if let Some(value) = dense_element(arr, i) {
            return value;
        }
    }
    get_property(arr, &Value::string(i.to_string()))
}

pub(crate) fn array_append(arr: &Value, v: Value) {
    let Some(handle) = obj_as_object(arr) else {
        return;
    };
    let mut b = handle.borrow_mut();
    // Append position is the LOGICAL length (`length` property): dense
    // `elements` may lag it (lazily materialized prefix), and the gap fill
    // inside `set_dense_element` materializes the hole span up to it.
    let len = b
        .properties
        .get("length")
        .and_then(|d| match d {
            js_runtime::object::PropertyDescriptor::Data { value, .. } => Some(value.clone()),
            _ => None,
        })
        .and_then(|v| match v.data() {
            ValueData::Integer(i) => Some(*i as usize),
            ValueData::Number(n) => Some(*n as usize),
            _ => None,
        })
        .unwrap_or(0);
    if b.set_dense_element(len, v.clone()) {
        return;
    }
    b.insert_string_property(
        len.to_string(),
        js_runtime::object::PropertyDescriptor::data(v),
    );
    if let Some(js_runtime::object::PropertyDescriptor::Data { value, .. }) =
        b.properties.get_mut("length")
    {
        *value = array_length_value((len + 1) as u32);
    }
}

/// Borrow the `JsObject` handle from an object Value, if it is one.
pub(crate) fn obj_as_object(v: &Value) -> Option<&js_runtime::object::JsObject> {
    match v.data() {
        ValueData::Object(o) => Some(o),
        // 阶段 6:object 身份经 as_immutable 逃逸(包装后句柄冻结)。
        ValueData::Function(f) => Some(&unsafe { f.as_immutable() }.object),
        ValueData::Generator(g) => Some(&unsafe { g.as_immutable() }.object),
        _ => None,
    }
}

pub(crate) fn same_value_runtime(left: &Value, right: &Value) -> bool {
    let left_number = match left.data() {
        ValueData::Integer(value) => Some(*value as f64),
        ValueData::Number(value) => Some(*value),
        _ => None,
    };
    let right_number = match right.data() {
        ValueData::Integer(value) => Some(*value as f64),
        ValueData::Number(value) => Some(*value),
        _ => None,
    };
    match (left_number, right_number) {
        (Some(left), Some(right)) => {
            (left.is_nan() && right.is_nan())
                || (left == right
                    && (left != 0.0 || left.is_sign_positive() == right.is_sign_positive()))
        }
        (None, None) => eq_strict(left.clone(), right.clone()),
        // SameValue never coerces across ECMAScript types.
        _ => false,
    }
}

// ===== 属性 inline cache（阶段 9b）=====
//
// 自由函数（不挂 Interpreter）：dispatch 快臂里 `self.top()` 已持有
// `&mut self`，IC 探测只需要模块/函数表与对象句柄，避开借用交叉。
//
// 命中条件（全部满足才走槽位直读/直写）：
//  1. key 是 String 且指针 == entry.key（常量池驻留名稳定；computed
//     动态串每次新指针，天然退化为 miss → megamorphic）；
//  2. 对象是 `ValueData::Object` 且 `plain_for_ic`（无 exotic 冷槽、
//     非数组、无稠密元素、可扩展——Proxy/typedArray/arguments 等全部
//     排除）；
//  3. 对象 shape 地址 == entry.shape（shape 永生 + non-moving，地址
//     即身份，条目永不失效）；
//  4. 槽位在 shape entries 范围内且为 Data（shape 形态恒 TTT Data）。
//
// IC 只缓存 own 命中：继承属性/getter/setter 场景 `shape_key_slot`
// 必 miss（own 表无该 key），fill 被跳过，慢路径语义完整保留。

/// LoadIC 探测：命中返回槽位值，miss 返回 `None`（调用方走慢路径 +
/// [`ic_fill`]）。
#[inline]
pub(crate) fn ic_load_probe(
    module: &BytecodeModule,
    func_index: usize,
    ic_idx: u16,
    object: &Value,
    key: &Value,
) -> Option<Value> {
    // 仅 String key：Integer 走稠密元素路径，Symbol 走 symbol 表。
    let ValueData::String(key_str) = key.data() else {
        return None;
    };
    let ValueData::Object(handle) = object.data() else {
        return None;
    };
    let entry = func_ref(module, func_index).feedback[ic_idx as usize].get();
    // 0 = 空槽（未填），1 = megamorphic（永久放弃）。
    if entry.shape <= 1 || entry.key != key_str.gc_addr() {
        return None;
    }
    let data = handle.borrow();
    if !data.plain_for_ic() {
        return None;
    }
    if data.shape_addr() != Some(entry.shape) {
        return None;
    }
    match data.properties.shape_slot(entry.slot as usize)? {
        PropertyDescriptor::Data { value, .. } => Some(value.clone()),
        // shape 形态恒 Data；防御分支。
        _ => None,
    }
}

/// StoreIC 探测：命中原地写槽位并返回 `true`（own 可写 Data 满足
/// strict 语义），miss 返回 `false`。
#[inline]
pub(crate) fn ic_store_probe(
    module: &BytecodeModule,
    func_index: usize,
    ic_idx: u16,
    object: &Value,
    key: &Value,
    value: &Value,
) -> bool {
    let ValueData::String(key_str) = key.data() else {
        return false;
    };
    let ValueData::Object(handle) = object.data() else {
        return false;
    };
    let entry = func_ref(module, func_index).feedback[ic_idx as usize].get();
    let key_addr = key_str.gc_addr();
    // 态一（own 覆写）：对象已处于"含该 key"的 shape → 槽位原地写。
    if entry.shape > 1 && entry.key == key_addr {
        let mut data = handle.borrow_mut();
        if data.plain_for_ic()
            && data.shape_addr() == Some(entry.shape)
            && data
                .properties
                .shape_slot_store(entry.slot as usize, value.clone())
        {
            return true;
        }
    }
    // 态二（transition 新增）：对象处于"写入前"shape 且 key 指针匹配
    // → 先确认 key 不在 proto 链上（OrdinarySet 的 proto 拦截语义），
    // 再沿既有转移边 push + 换 shape，跳过完整插入路径。
    if entry.trans_from > 1 && entry.trans_key == key_addr {
        let mut data = handle.borrow_mut();
        if data.plain_for_ic()
            && data.shape_addr() == Some(entry.trans_from)
            && data
                .proto
                .as_ref()
                .is_none_or(|proto| proto_chain_absent(proto, key_str.as_str()))
        {
            if let Some(child) = data.properties.shape_transition_child(key_str.as_str()) {
                if data.properties.shape_transition_store(child, value.clone()) {
                    return true;
                }
            }
        }
    }
    false
}

/// StoreIC transition 命中的 proto 链只读检查：key 在链上任何一层
///（可能是 setter/accessor，写入应走 [[Set]] 拦截）或链上出现
/// Proxy/exotic（trap 语义）时返回 `false`（调用方走慢路径）。链上
/// 各层只做借用查找，不跑任何用户代码。
fn proto_chain_absent(start: &Value, key: &str) -> bool {
    let mut current = start.clone();
    loop {
        let ValueData::Object(handle) = current.data() else {
            return false;
        };
        let next = {
            let data = handle.borrow();
            // Proxy / exotic 中间层：[[Set]] 语义可能被 trap 拦截，放弃。
            if !data.plain_for_ic() {
                return false;
            }
            if data.properties.contains_key(key) {
                return false;
            }
            data.proto.clone()
        };
        match next {
            Some(node) => current = node,
            None => return true,
        }
    }
}

/// 慢路径前的对象 shape 快照（StoreIC transition 态的判定输入）。
#[inline]
pub(crate) fn obj_shape_addr(object: &Value) -> Option<usize> {
    match object.data() {
        ValueData::Object(handle) => handle.borrow().shape_addr(),
        _ => None,
    }
}

/// 慢路径完成后的 fill（Load/Store 共用）：重查 plain + shape + own
/// 槽位（慢路径里的 getter/setter/Proxy 代码可能已改变对象形态，
/// 以事后状态为准）。own miss（继承/getter 场景）与字典形态不填。
/// 连续 miss 到 [`MEGAMORPHIC_THRESHOLD`] 个不同 shape → 站点标记
/// megamorphic，此后不再探测。
pub(crate) fn ic_fill(
    module: &BytecodeModule,
    func_index: usize,
    ic_idx: u16,
    object: &Value,
    key: &Value,
    before_shape: Option<usize>,
) {
    // own 态 megamorphic 且 transition 态不存在/已放弃（`<= 1`：load
    // 站点的 trans_from 恒 0）：零税返回。
    let cell = &func_ref(module, func_index).feedback[ic_idx as usize];
    let mut entry = cell.get();
    if entry.shape == 1 && entry.trans_from <= 1 {
        return;
    }
    let ValueData::String(key_str) = key.data() else {
        return;
    };
    let ValueData::Object(handle) = object.data() else {
        return;
    };
    let key_addr = key_str.gc_addr();
    let after_info: Option<(usize, Option<usize>)> = {
        let data = handle.borrow();
        if data.plain_for_ic() {
            data.shape_addr()
                .map(|after| (after, data.properties.shape_key_slot(key_str.as_str())))
        } else {
            None
        }
    };
    let Some((after, slot)) = after_info else {
        return;
    };
    // own 表不含该 key（继承属性 / getter 场景）：两态都不缓存。
    let Some(slot) = slot else {
        return;
    };

    // ---- transition 态：写入使 shape 增长（属性新增）----
    if let Some(before) = before_shape {
        if before != after && entry.trans_from != 1 {
            if entry.trans_from == before && entry.trans_key != key_addr {
                // 震荡（同触发 shape、computed 动态 key）：该态放弃。
                entry.trans_from = 1;
                cell.set(entry);
                return;
            }
            entry.trans_from = before;
            entry.trans_key = key_addr;
        }
    }

    // ---- own 态（覆写命中形态）----
    if entry.shape != 1 {
        if entry.shape != 0 && entry.shape == after && entry.key != key_addr {
            // 震荡：同 shape 异 key 指针（computed 动态 key）。
            entry.shape = 1;
        } else if entry.shape != 0 && entry.shape != after {
            entry.misses += 1;
            if entry.misses >= js_bytecode::MEGAMORPHIC_THRESHOLD {
                entry.shape = 1;
                entry.trans_from = 1;
            }
        } else {
            entry.shape = after;
            entry.key = key_addr;
            entry.slot = slot as u16;
            entry.misses = 0;
        }
    }
    cell.set(entry);
}

