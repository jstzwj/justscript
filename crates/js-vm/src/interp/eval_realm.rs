//! eval/Realm 域：direct/indirect eval、ShadowRealm、跨 realm 原型解析（function_realm_* 全家）、动态 import attributes（阶段 3 从原 interp.rs 机械搬出）



use super::*;



impl Interpreter {

    /// Evaluate the already-computed second argument of `import(specifier,
    /// options)` into the normalized import-attributes list. All reflective
    /// operations are observable and any abrupt is returned to the opcode,
    /// which applies IfAbruptRejectPromise.
    pub(crate) fn dynamic_import_attributes(
        &mut self,
        modules: &BytecodeGraph<'_>,
        options: Value,
    ) -> Result<Vec<(String, String)>, InterpError> {
        if options.is_undefined() {
            return Ok(Vec::new());
        }
        if obj_as_object(&options).is_none() {
            return Err(InterpError::Throw(type_error(
                "dynamic import options must be an object",
            )));
        }
        let attributes =
            self.get_property_value(modules, &options, &Value::string("with"), &options)?;
        if attributes.is_undefined() {
            return Ok(Vec::new());
        }
        if obj_as_object(&attributes).is_none() {
            return Err(InterpError::Throw(type_error(
                "dynamic import attributes must be an object",
            )));
        }

        let mut normalized = Vec::new();
        for key in self.own_property_keys(modules, &attributes)? {
            let js_runtime::object::PropertyKey::String(name) = key else {
                continue;
            };
            let key = js_runtime::object::PropertyKey::String(name.clone());
            let Some(descriptor) = self.get_own_property(modules, &attributes, &key)? else {
                continue;
            };
            if !descriptor.enumerable() {
                continue;
            }
            let value = self.get_property_value(
                modules,
                &attributes,
                &Value::string(name.clone()),
                &attributes,
            )?;
            let ValueData::String(value) = value.data() else {
                return Err(InterpError::Throw(type_error(
                    "dynamic import attribute values must be strings",
                )));
            };
            normalized.push((name, value.as_str().to_string()));
        }
        normalized.sort();
        Ok(normalized)
    }

    /// Direct-eval syntax recognizes only the `%eval%` intrinsic of the
    /// currently running realm. A foreign realm's native has the same dispatch
    /// id but is a different function object and must take the ordinary
    /// indirect-call path.
    pub(crate) fn is_current_realm_eval(&self, candidate: &Value) -> bool {
        self.ctx
            .realm
            .borrow()
            .intrinsic_eval
            .as_ref()
            .is_some_and(|intrinsic| same_value_runtime(candidate, intrinsic))
    }

    /// GetPrototypeFromConstructor's intrinsic fallback uses the realm of the
    /// `newTarget` function, not the currently executing constructor/caller.
    /// GetFunctionRealm follows both bound functions and callable proxies.
    /// A revoked proxy throws at any depth, including behind a bound target.
    pub(crate) fn constructor_realm_id(
        &self,
        constructor: &Value,
    ) -> Result<js_runtime::code::RealmId, InterpError> {
        let mut current = constructor.clone();
        loop {
            if let Some(proxy) = self.active_proxy(&current)? {
                current = proxy.target;
                continue;
            }
            let Some(function) = current.as_function() else {
                return Ok(self.realm_id);
            };
            if let Some(next) = function.bound_target.as_deref().cloned() {
                drop(function);
                current = next;
                continue;
            }
            let realm = function.object.borrow().function_realm().copied();
            return Ok(realm.unwrap_or(self.realm_id));
        }
    }

    pub(crate) fn function_realm_object_prototype(&self, constructor: &Value) -> Result<Value, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .object_proto
            .clone()
            .map(Value::object)
            .unwrap_or_else(Value::null);
        Ok(prototype)
    }

    pub(crate) fn function_realm_date_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context.realm.borrow().date_proto.clone().map(Value::object);
        Ok(prototype)
    }

    /// GetPrototypeFromConstructor's intrinsic fallback for every
    /// constructor whose default prototype is a named realm field (Number /
    /// Boolean / String / BigInt wrappers, Array, ArrayBuffer family, DataView,
    /// TypedArrays, Map/Set/Weak* collections). One mapping table instead of
    /// one hand-written helper per family; `None` (no id match) leaves the
    /// caller's current-realm default untouched.
    pub(crate) fn function_realm_intrinsic_prototype(
        &self,
        constructor: &Value,
        native: u16,
    ) -> Result<Option<Value>, InterpError> {
        use crate::builtins::id as builtin_id;
        // Resolve the realm lazily — only when the id actually maps.
        let proto = |field: &dyn Fn(&js_runtime::realm::Realm) -> Option<js_runtime::object::JsObject>| {
            let realm_id = self.constructor_realm_id(constructor)?;
            let context = self
                .persistent
                .borrow()
                .resolve_realm(realm_id)
                .ok_or_else(|| {
                    InterpError::Internal(format!(
                        "constructor realm {realm_id:?} is not registered"
                    ))
                })?;
            let realm = context.realm.borrow();
            Ok::<_, InterpError>(field(&realm).map(Value::object))
        };
        let kind = crate::builtins::typed_array_kind_from_native(native);
        match native {
            builtin_id::INTL_LOCALE_CTOR..=builtin_id::INTL_LAST_CTOR => {
                let name = crate::builtins::intl::constructor_name(native).unwrap();
                proto(&|r| r.intl_prototypes.get(name).cloned())
            }
            builtin_id::NUMBER_FN => proto(&|r| r.number_proto.clone()),
            builtin_id::BOOLEAN_FN => proto(&|r| r.boolean_proto.clone()),
            builtin_id::STRING_FN => proto(&|r| r.string_proto.clone()),
            builtin_id::BIGINT_FN => proto(&|r| r.bigint_proto.clone()),
            builtin_id::ARRAY_CTOR => proto(&|r| r.array_proto.clone()),
            builtin_id::ARRAY_BUFFER_CTOR => proto(&|r| r.array_buffer_proto.clone()),
            builtin_id::SHARED_ARRAY_BUFFER_CTOR => {
                proto(&|r| r.shared_array_buffer_proto.clone())
            }
            builtin_id::DATA_VIEW_CTOR => proto(&|r| r.data_view_proto.clone()),
            builtin_id::MAP_CTOR => proto(&|r| r.map_proto.clone()),
            builtin_id::SET_CTOR => proto(&|r| r.set_proto.clone()),
            builtin_id::WEAK_MAP_CTOR => proto(&|r| r.weak_map_proto.clone()),
            builtin_id::WEAK_SET_CTOR => proto(&|r| r.weak_set_proto.clone()),
            _ if kind.is_some() => {
                let name = kind.unwrap().class_name();
                proto(&move |r| r.typed_array_protos.get(name).cloned())
            }
            _ => Ok(None),
        }
    }

    /// GetPrototypeFromConstructor's `%FunctionPrototype%` fallback — used by
    /// CreateDynamicFunction, whose fallbackProto depends on the kind; only
    /// the ordinary case lands here.
    pub(crate) fn function_realm_function_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context.realm.borrow().function_proto.clone();
        Ok(prototype)
    }

    pub(crate) fn function_realm_promise_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context.realm.borrow().promise_proto.clone();
        Ok(prototype.map(Value::object))
    }

    pub(crate) fn function_realm_regexp_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .regexp_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    pub(crate) fn function_realm_iterator_prototype(&self, constructor: &Value) -> Result<Value, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .iterator_proto
            .clone()
            .map(Value::object)
            .ok_or_else(|| InterpError::Internal("Iterator prototype is not initialized".into()))?;
        Ok(prototype)
    }

    pub(crate) fn function_realm_generator_function_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .generator_function_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    pub(crate) fn function_realm_async_generator_function_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .async_generator_function_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    pub(crate) fn function_realm_async_function_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .async_function_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    pub(crate) fn function_realm_error_prototype(
        &self,
        constructor: &Value,
        name: &str,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context.realm.borrow().error_prototypes.get(name).cloned();
        Ok(prototype)
    }

    pub(crate) fn function_realm_weak_ref_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .weak_ref_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    pub(crate) fn function_realm_finalization_registry_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .finalization_registry_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    pub(crate) fn function_realm_disposable_stack_prototype(
        &self,
        constructor: &Value,
        async_family: bool,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let realm = context.realm.borrow();
        let prototype = if async_family {
            realm.async_disposable_stack_proto.clone()
        } else {
            realm.disposable_stack_proto.clone()
        }
        .map(Value::object);
        Ok(prototype)
    }

    pub(crate) fn function_realm_shadow_realm_prototype(
        &self,
        constructor: &Value,
    ) -> Result<Option<Value>, InterpError> {
        let realm_id = self.constructor_realm_id(constructor)?;
        let context = self
            .persistent
            .borrow()
            .resolve_realm(realm_id)
            .ok_or_else(|| {
                InterpError::Internal(format!("constructor realm {realm_id:?} is not registered"))
            })?;
        let prototype = context
            .realm
            .borrow()
            .shadow_realm_proto
            .clone()
            .map(Value::object);
        Ok(prototype)
    }

    /// Parse, instantiate and execute a fresh classic Script in the current
    /// realm. This is the Test262 host hook `$262.evalScript`; it deliberately
    /// does not reuse PerformEval because Script GlobalDeclarationInstantiation
    /// has different binding/deletability semantics from eval code.
    pub(crate) fn eval_script_value(
        &mut self,
        enclosing_modules: &BytecodeGraph<'_>,
        input: Value,
    ) -> Result<Value, InterpError> {
        let source_text = match input.data() {
            ValueData::String(value) => value.clone(),
            _ => {
                return Err(InterpError::Throw(type_error(
                    "$262.evalScript source must be a string",
                )))
            }
        };
        self.eval_script_value_inner(enclosing_modules, source_text.to_string(), false)
            .map_err(|(error, _)| error)
    }

    /// Shared body of `eval_script_value`: parse, compile and run a classic
    /// Script in the current realm, returning its completion value. Errors are
    /// tagged with whether they arose during parsing/compilation
    /// (`is_parse_error = true`, a SyntaxError that callers should propagate
    /// unchanged — e.g. ShadowRealm `evaluate` does NOT wrap ParseText
    /// failures) or at runtime (`false`, wrapped by ShadowRealm as TypeError).
    ///
    /// `eval_style` selects how top-level lexical bindings are compiled. Script
    /// style (`false`, used by `$262.evalScript`) targets the realm's global
    /// lexical record — bindings persist across executions and a later Script
    /// re-declaring the same name trips the global redeclaration check. Eval
    /// style (`true`, used by `ShadowRealm.prototype.evaluate`) keeps top-level
    /// `let`/`const` in a temporary environment: they do not persist (a later
    /// evaluate may re-declare the same name) yet closures created by the
    /// evaluated code still capture them.
    pub(crate) fn eval_script_value_inner(
        &mut self,
        enclosing_modules: &BytecodeGraph<'_>,
        source_text: String,
        eval_style: bool,
    ) -> Result<Value, (InterpError, bool)> {
        // 阶段 4:JsString(Gc)→Utf16String(parser 输入)边界转换,冷路径。
        let source = std::sync::Arc::new(js_syntax::SourceFile::from_utf16(
            "<evalScript>",
            &js_syntax::Utf16String::from_code_units(
                JsString::from(source_text).code_units().to_vec(),
            ),
        ));
        let sess = js_parser::ParseSess::from_shared(source.clone());
        // The source is always parsed with the Script goal (an independent
        // script, not a call-site eval): the parser applies Script early errors,
        // not the EvalContext rules.
        let program = js_parser::Parser::new(&sess)
            .parse(js_syntax::ProgramKind::Script)
            .map_err(|errors| {
                let message = errors
                    .iter()
                    .map(|diagnostic| diagnostic.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ");
                (
                    InterpError::Throw(type_error_named("SyntaxError", &message)),
                    true,
                )
            })?;
        let bytecode = if eval_style {
            // Eval compilation (indirect-eval shape: no caller environment) so
            // top-level `let`/`const` land in a temporary environment rather
            // than the realm's persistent global lexical record.
            js_bytecode::compile_eval_program_with_source(
                &program,
                source,
                HashMap::new(),
                Vec::new(),
                false,
                false,
                false,
                false,
                false,
            )
        } else {
            js_bytecode::compile_program_with_source(&program, source)
        }
        .map_err(|errors| {
            let message = errors
                .iter()
                .map(|diagnostic| diagnostic.message.clone())
                .collect::<Vec<_>>()
                .join("; ");
            (
                InterpError::Throw(type_error_named("SyntaxError", &message)),
                true,
            )
        })?;
        let bytecode = Rc::new(bytecode);
        let code_id = self
            .persistent
            .borrow_mut()
            .register_code(bytecode.clone())
            .map_err(|_| InterpError::Internal("code store id space exhausted".into()))
            .map_err(|error| (error, false))?;
        self.global_declaration_instantiation(&bytecode, code_id, false)
            .map_err(|error| (error, false))?;
        let global = Value::object(self.ctx.realm.borrow().global_object.clone());
        self.run_eval_bytecode(
            enclosing_modules,
            code_id,
            bytecode,
            global,
            Default::default(),
            None,
            None,
            None,
            Vec::new(),
            false,
            false,
        )
        .map_err(|error| (error, false))
    }

    /// Test262 `$262.createRealm()`: allocate and bootstrap a distinct Realm
    /// Record under the same agent/persistent state. The returned host object
    /// exposes the realm's actual global object and that realm's own
    /// `$262.evalScript` callable; both therefore route through ordinary
    /// function `[[Realm]]` switching rather than a special caller-side shim.
    /// Create a fresh shadow realm (ES §29.8.2.1 `new ShadowRealm()`): allocate
    /// and bootstrap a distinct Realm Record under the same persistent state.
    /// Returns `(realm_context, ctor_realm_id)` so the caller can store them in
    /// the instance's `[[ShadowRealm]]` slot.
    pub(crate) fn create_shadow_realm(
        &mut self,
    ) -> Result<(js_runtime::context::RealmContext, js_runtime::code::RealmId), InterpError> {
        let realm_id = self
            .persistent
            .borrow_mut()
            .allocate_realm_id()
            .map_err(|_| InterpError::Internal("realm id space exhausted".into()))?;
        let context = RealmContext::fresh(realm_id);
        drop(Interpreter::new(context.clone(), self.persistent.clone()));
        crate::builtins::activate_error_prototypes(&self.ctx.realm);
        Ok((context, self.realm_id))
    }

    /// Parse and execute a classic Script in the given realm, returning the
    /// script's completion value. Used by `ShadowRealm.prototype.evaluate`
    /// (ES §29.8.3.1.1 PerformRealmEval): the script runs in the shadow realm's
    /// global environment with NO caller environment captured. Errors are
    /// tagged so the caller can rebuild them in the correct realm:
    /// `Err((InterpError::Throw(v), true))` is a PARSING failure whose message
    /// the caller re-mints as its own realm's SyntaxError; a runtime abrupt
    /// completion is `Err((Throw(v), false))`.
    pub(crate) fn run_script_in_realm(
        &mut self,
        enclosing_modules: &BytecodeGraph<'_>,
        realm_id: js_runtime::code::RealmId,
        source_text: String,
    ) -> Result<Value, (InterpError, bool)> {
        let caller_realm = self.realm_id;
        self.activate_realm(realm_id)
            .map_err(|error| (error, false))?;
        // ShadowRealm.evaluate runs each source as an independent Script: its
        // top-level `let`/`const` must be NON-persistent (a later evaluate may
        // re-declare the same name) while closures created by the script retain
        // captured bindings. Script compilation targets the global lexical
        // record (persistent), so compile with the eval path instead: eval
        // compilation keeps top-level lexical bindings in a temporary
        // environment that closures capture normally.
        let result = self.eval_script_value_inner(enclosing_modules, source_text, true);
        // Restore the caller realm before returning so errors and results are
        // observed from the correct side.
        let _ = self.activate_realm(caller_realm);
        result
    }

    pub(crate) fn create_test262_realm(&mut self) -> Result<Value, InterpError> {
        let realm_id = self
            .persistent
            .borrow_mut()
            .allocate_realm_id()
            .map_err(|_| InterpError::Internal("realm id space exhausted".into()))?;
        let context = RealmContext::fresh(realm_id);
        // `Interpreter::new` bootstraps this realm's intrinsic graph exactly
        // once and registers the long-lived context in PersistentVmState.
        drop(Interpreter::new(context.clone(), self.persistent.clone()));
        // Creating the child bootstrapped its Error intrinsics on this thread;
        // restore the caller realm's active view before constructing/returning
        // the host result object.
        crate::builtins::activate_error_prototypes(&self.ctx.realm);

        let (global, eval_script) = {
            let realm = context.realm.borrow();
            let global = Value::object(realm.global_object.clone());
            let dollar_262 = realm.globals.get("$262").cloned().ok_or_else(|| {
                InterpError::Internal("new realm has no Test262 host object".into())
            })?;
            let eval_script = get_property(&dollar_262, &Value::string("evalScript"));
            (global, eval_script)
        };
        let result = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = result.borrow_mut();
            data.proto = self.object_prototype();
            data.insert_string_property("global".into(), PropertyDescriptor::data(global));
            data.insert_string_property("evalScript".into(), PropertyDescriptor::data(eval_script));
        }
        Ok(Value::object(result))
    }

    /// Parse, compile and execute ECMAScript eval code in the current realm.
    /// Direct eval additionally inherits `this`, class private brands and the
    /// syntactic permissions of the active class execution context. Lexical
    /// binding cells are intentionally kept behind this boundary so the next
    /// environment-record step can add them without coupling Parser to the VM.
    pub(crate) fn eval_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        input: Value,
        direct: bool,
        direct_site_pc: Option<u32>,
    ) -> Result<Value, InterpError> {
        let ValueData::String(text) = input.data() else {
            return Ok(input);
        };
        self.eval_source(modules, text.code_units().to_vec(), direct, direct_site_pc, None)
    }

    pub(crate) fn eval_dynamic_function(
        &mut self,
        modules: &BytecodeGraph<'_>,
        source: Vec<u16>,
        params_close: usize,
    ) -> Result<Value, InterpError> {
        self.eval_source(modules, source, false, None, Some(params_close))
    }

    fn eval_source(
        &mut self,
        modules: &BytecodeGraph<'_>,
        source_text: Vec<u16>,
        direct: bool,
        direct_site_pc: Option<u32>,
        params_close: Option<usize>,
    ) -> Result<Value, InterpError> {

        let mut private_names = HashMap::new();
        let mut inherited_brands = rustc_hash::FxHashMap::default();
        // Indirect eval (the `EVAL` native path, `direct == false`) runs in the
        // global scope, so its `this` binding is the realm's global object
        // regardless of any `"use strict"` directive in the eval text. A direct
        // eval overwrites this with the caller's `this` below.
        let mut this_value = Value::object(self.ctx.realm.borrow().global_object.clone());
        let mut superclass = None;
        let mut home_object = None;
        let mut eval_new_target = None;
        let mut allow_super_call = false;
        let mut outer_with_depth = 0;
        let mut function_name = "<main>".to_string();
        let mut outer_bindings = HashMap::new();
        let mut site_local_names = std::collections::HashSet::new();
        let mut catch_bindings = std::collections::HashSet::new();
        // Direct eval inherits the caller's strictness for early-error
        // classification: a `"use strict"` directive in the calling function
        // makes the eval'ed code strict too (ECMA-262 18.2.1.3 PerformEval /
        // the eval ParseText step consults the calling context's strict flag).
        let mut caller_strict = false;
        let mut site_reject_var_arguments = false;
        let mut site_var_conflicts = std::collections::HashSet::new();
        if direct {
            let frame = self.frames.last().ok_or_else(|| {
                InterpError::Internal("direct eval has no active execution context".into())
            })?;
            inherited_brands = frame.private_brands.clone();
            // The caller's binding can still be uninitialized. Reading it
            // here would throw even for eval("1") or eval("super()").
            this_value = Value::undefined();
            superclass = frame.superclass.clone();
            home_object = frame.home_object.clone();
            eval_new_target = frame.lexical_new_target();
            allow_super_call = frame.constructor.is_some() && frame.superclass.is_some();
            outer_with_depth = u16::try_from(frame.with_environments.len()).map_err(|_| {
                InterpError::Internal("too many nested object environments".into())
            })?;
            if let Some(module) = Self::frame_module_ref(modules, frame) {
                let function = func_ref(module, frame.func_index);
                caller_strict = function.is_strict;
                function_name = function.name.clone();
                let site_pc = direct_site_pc.ok_or_else(|| {
                    InterpError::Internal("direct eval is missing its call-site pc".into())
                })?;
                let site = function
                    .eval_environments
                    .iter()
                    .find(|site| site.pc == site_pc)
                    .ok_or_else(|| {
                        InterpError::Internal(format!(
                            "direct eval call site {site_pc} has no lexical environment metadata"
                        ))
                    })?;
                site_reject_var_arguments = site.reject_var_arguments;
                site_var_conflicts.extend(site.var_conflicts.iter().cloned());
                for constant in module.constants.items() {
                    let ValueData::String(encoded) = constant.data() else {
                        continue;
                    };
                    let Some((class_id, description)) = encoded.as_str().split_once('\0') else {
                        continue;
                    };
                    let Ok(class_id) = class_id.parse::<u32>() else {
                        continue;
                    };
                    if inherited_brands.contains_key(&class_id) {
                        private_names.insert(description.to_string(), class_id);
                    }
                }
                // Simple catch parameters are lexical slots excluded from
                // var_conflicts. A var of the same name must be created in
                // the caller unless there already is a function-scoped slot.
                for binding in &site.bindings {
                    use js_bytecode::module::EvalBindingSource::*;
                    if let Local(slot) | LocalAfterWith(slot, _) = binding.source {
                        if function.locals.kinds().get(slot as usize)
                            == Some(&js_bytecode::local::BindingKind::Let)
                            && !site_var_conflicts.contains(&binding.name)
                            && function.locals.get(&binding.name).is_none()
                        {
                            catch_bindings.insert(binding.name.clone());
                        }
                    }
                }
                // A block or loop can replace a slot after frame creation.
                // Share the live cell at the eval site, including scripts.
                let bindings = site.bindings.clone();
                let frame = self.frames.last_mut().expect("checked above");
                for binding in bindings {
                    use js_bytecode::module::EvalBindingSource::*;
                    let outside = match binding.source {
                        LocalAfterWith(_, depth) | UpvalueAfterWith(_, depth) => depth,
                        _ => 0,
                    };
                    let cell = match binding.source {
                        Local(slot) | LocalAfterWith(slot, _) => {
                            site_local_names.insert(binding.name.clone());
                            frame.locals.get_mut(slot as usize).map(js_runtime::value::Cell::ensure_shared)
                        }
                        Upvalue(slot) | UpvalueAfterWith(slot, _) => {
                            frame.upvalues.get(slot as usize).cloned()
                        }
                    }
                    .ok_or_else(|| {
                        InterpError::Internal(format!(
                            "direct eval binding `{}` refers to a missing cell",
                            binding.name
                        ))
                    })?;
                    outer_bindings.insert(binding.name, (cell, outside));
                }
            }
        }

        if direct && !private_names.is_empty() {
            // Function-table ids are local to one BytecodeModule. Direct eval
            // compiles a fresh module whose ids start at 1, while its Private
            // Environment may refer to classes in the caller's module. Keeping
            // both in the same `u32` key space lets an eval-local class id
            // alias an enclosing class id. Reserve the high end for inherited
            // bindings; bytecode function operands are u16, so locally
            // compiled class ids can never enter this range.
            let mut inherited: Vec<_> = private_names.into_iter().collect();
            inherited.sort_by(|left, right| left.0.cmp(&right.0));
            let mut remapped_names = HashMap::with_capacity(inherited.len());
            let mut remapped_brands = rustc_hash::FxHashMap::default();
            remapped_brands.reserve(inherited.len());
            for (index, (description, original_id)) in inherited.into_iter().enumerate() {
                let alias = u32::MAX.checked_sub(index as u32).ok_or_else(|| {
                    InterpError::Internal("direct eval private environment is too large".into())
                })?;
                let brand = inherited_brands.get(&original_id).copied().ok_or_else(|| {
                    InterpError::Internal(format!(
                        "direct eval private name `#{description}` has no runtime brand"
                    ))
                })?;
                remapped_names.insert(description, alias);
                remapped_brands.insert(alias, brand);
            }
            private_names = remapped_names;
            inherited_brands = remapped_brands;
        }

        let inside_initializer = function_name == "<class-instance-initializer>"
            || function_name == "<class-static-initializer>";
        // A direct eval's code runs strict iff the caller runs strict (the
        // calling function's `is_strict`, which already folds in `"use strict"`
        // directives, class contexts and inheriting strict contexts). Indirect
        // eval runs strict only inside a strict global context — here the
        // enclosing `module.is_module` carries that flag via the calling
        // function too. `private_names` alone previously forced strict, which
        // wrongly let non-strict callers slip through (e.g. `arguments = 10`
        // in a strict function's eval was accepted).
        let parse_context = js_parser::early_errors::EvalContext {
            strict: caller_strict || (direct && !private_names.is_empty()),
            private_names: private_names.keys().cloned().collect(),
            allow_super_property: direct && (home_object.is_some() || superclass.is_some()),
            allow_super_call,
            allow_new_target: eval_new_target.is_some(),
            reject_arguments: direct
                && (inside_initializer
                    || self
                        .frames
                        .last()
                        .is_some_and(|frame| frame.reject_eval_arguments)),
            reject_var_arguments: direct && site_reject_var_arguments,
            var_declared_name_conflicts: site_var_conflicts,
        };
        let source = std::sync::Arc::new(js_syntax::SourceFile::from_utf16(
            "<eval>",
            &js_syntax::Utf16String::from_code_units(source_text),
        ));
        let sess = js_parser::ParseSess::from_shared(source.clone());
        let parser = js_parser::Parser::new(&sess);
        let syntax = match params_close {
            Some(end) => parser.parse_dynamic_function(end, source.src.len()),
            None => parser.parse_syntax(js_syntax::ProgramKind::Script),
        };
        let program = syntax
            .and_then(|program| {
                let mut errors = js_parser::early_errors::check_eval(&program, &parse_context);
                for diagnostic in &mut errors {
                    diagnostic.classify(js_diagnostics::DiagnosticPhase::EarlyError, "JS-EARLY");
                }
                if errors.is_empty() {
                    Ok(program)
                } else {
                    Err(errors)
                }
            })
            .map_err(|errors| {
                let message = errors
                    .iter()
                    .map(|diagnostic| diagnostic.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ");
                InterpError::Throw(type_error_named("SyntaxError", &message))
            })?;
        // A sloppy direct eval whose caller IS the global environment leaks
        // var/function to the global object. Read the caller frame's explicit
        // `runs_in_global_scope` attribute (set from the bytecode's
        // `is_global_body` when the top-level frame was pushed) rather than
        // guessing from `func_index`/`outer_bindings`, which cannot tell a
        // Script `<main>` from a Module `<main>` (both func_index 0, both empty
        // outer bindings) or from a no-locals ordinary function. Indirect eval
        // ignores the caller (`direct` is false) — its own `is_global_body`
        // decides whether it runs in the global scope.
        let caller_is_global = direct && self.frames.last().is_some_and(|f| f.runs_in_global_scope);
        let eval_has_use_strict = program
            .body
            .iter()
            .map_while(|item| match item {
                js_syntax::ast::ProgramItem::Stmt(js_syntax::ast::Stmt::Expr { expr, .. }) => {
                    match expr.as_ref() {
                        js_syntax::ast::Expr::Lit(js_syntax::ast::Lit::String(_, value, _, _)) => {
                            Some(value.as_str())
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .any(|directive| directive == "use strict");
        let var_target_is_outer =
            direct && !caller_is_global && !caller_strict && !eval_has_use_strict;
        if var_target_is_outer {
            let frame = self.frames.last_mut().ok_or_else(|| {
                InterpError::Internal("direct eval has no caller VariableEnvironment".into())
            })?;
            // EvalDeclarationInstantiation creates new var bindings in THIS
            // VariableEnvironment. An existing local belongs to the same
            // record and is reused. Runtime-created bindings deliberately stay
            // OUT of `outer_bindings`: compiling them as static upvalues would
            // let a closure retain a deleted cell. They resolve dynamically
            // through the captured Environment Record instead.
            for name in js_bytecode::compiler::eval_var_names_in_scope(
                &program,
                &parse_context.var_declared_name_conflicts,
            ) {
                if site_local_names.contains(&name) && !catch_bindings.contains(&name) {
                    continue;
                }
                // A like-named UPVALUE is not a binding in the caller's own
                // VariableEnvironment. Sloppy eval creates a new binding in
                // that nearer record, so the eval compiler must not retain the
                // outer upvalue as its static target. The pre-eval Reference
                // held by a compound assignment still points at that upvalue;
                // subsequent name resolution sees this fresh dynamic cell.
                // The initializer still resolves the catch parameter. A bare
                // var creates the outer binding without assigning to it.
                if !catch_bindings.contains(&name) {
                    outer_bindings.remove(&name);
                }
                frame
                    .dynamic_environment
                    .get_or_insert_with(js_runtime::value::new_dynamic_environment)
                    .borrow_mut()
                    .entry(name)
                    .or_insert_with(|| js_runtime::value::DynamicBinding {
                        cell: js_runtime::value::Cell::mutable(Value::undefined()),
                        deletable: true,
                    });
            }
        }
        let mut ordered_bindings: Vec<_> = outer_bindings.into_iter().collect();
        ordered_bindings.sort_by(|left, right| left.0.cmp(&right.0));
        let (names, outer_cells) = ordered_bindings.into_iter()
            .map(|(name, (cell, outside))| ((name, outside), cell))
            .unzip();
        let mut bytecode = js_bytecode::compile_eval_program_with_scope(
            &program,
            source,
            private_names,
            names,
            direct,
            caller_is_global,
            caller_strict,
            var_target_is_outer,
            outer_with_depth,
            &parse_context.var_declared_name_conflicts,
        )
        .map_err(|errors| {
            let message = errors
                .iter()
                .map(|diagnostic| diagnostic.message.clone())
                .collect::<Vec<_>>()
                .join("; ");
            InterpError::Throw(type_error_named("SyntaxError", &message))
        })?;
        if params_close.is_some() {
            let function = bytecode.functions.first_mut().ok_or_else(|| {
                InterpError::Internal("missing dynamic function body".into())
            })?;
            function.name = "anonymous".into();
        }

        // GlobalDeclarationInstantiation for an eval body that runs in the
        // global scope (an indirect eval, or a direct eval whose caller IS the
        // global environment): its top-level var/function/lexical declarations
        // enter the realm's GlobalEnvironmentRecord. A direct eval inside a
        // function (outer_bindings non-empty) compiles to the slot model with
        // empty global_declarations, so this is a no-op for it and the eval's
        // declarations stay in the caller's environment — never mistaken for a
        // Script global declaration.
        let eval_bytecode = Rc::new(bytecode);
        let eval_code_id = self
            .persistent
            .borrow_mut()
            .register_code(eval_bytecode.clone())
            .map_err(|_| InterpError::Internal("code store id space exhausted".into()))?;
        self.run_eval_bytecode(
            modules,
            eval_code_id,
            eval_bytecode,
            this_value,
            inherited_brands,
            superclass,
            home_object,
            eval_new_target,
            outer_cells,
            direct,
            true,
        )
    }

    pub(crate) fn run_eval_bytecode(
        &mut self,
        enclosing_modules: &BytecodeGraph<'_>,
        eval_code_id: js_runtime::code::CodeId,
        eval_bytecode: Rc<BytecodeModule>,
        this_value: Value,
        private_brands: rustc_hash::FxHashMap<u32, u64>,
        superclass: Option<Value>,
        home_object: Option<Value>,
        new_target: Option<Value>,
        outer_cells: Vec<js_runtime::value::Cell>,
        capture_caller_environment: bool,
        is_eval: bool,
    ) -> Result<Value, InterpError> {
        js_bytecode::verify_module(&eval_bytecode).map_err(|errors| {
            InterpError::Internal(format!("invalid eval bytecode: {}", errors[0]))
        })?;
        let caller_depth = self.frames.len();
        let mut frame = CallFrame::for_module(None, 0, eval_bytecode.main.span);
        frame.registers =
            vec![Value::undefined(); eval_bytecode.main.register_count as usize];
        // eval_value 的驱动结果经 scratch 传递（调用方读 scratch；CallDirectEval
        // 臂随后写自己的 dst 槽）。
        frame.ret_dst = u16::MAX;
        frame.realm_id = Some(self.realm_id);
        frame.set_stored_code(eval_code_id, eval_bytecode.clone());
        // An eval body runs in the global scope only when its declarations
        // leak to the global object (compiler's `is_global_body`): a sloppy
        // INDIRECT eval, or a sloppy DIRECT eval whose caller IS the global
        // environment. A nested direct eval whose caller is a function, and
        // any strict eval, keep their declarations in the eval's own frame.
        frame.runs_in_global_scope = eval_bytecode.is_global_body;
        // Apply per-slot BindingKind so a `let`/`const` declared inside the
        // eval starts in the TDZ, matching direct eval's lexical behavior.
        frame.locals = build_locals(&eval_bytecode.main, &[]);
        frame.this = this_value.clone();
        frame.this_binding = js_runtime::value::Cell::inline_mutable(this_value);
        frame.private_brands = private_brands;
        frame.superclass = superclass;
        frame.home_object = home_object;
        frame.new_target = new_target;
        if capture_caller_environment {
            let caller = self.frames.last_mut().ok_or_else(|| {
                InterpError::Internal("direct eval lost its caller environment".into())
            })?;
            // Direct eval, nested eval and arrows share a single
            // GetThisBinding/BindThisValue environment. Preserve the active
            // constructor so super() initializes the correct instance fields.
            frame.captured_this = Some(caller.captured_this.clone()
                .unwrap_or_else(|| caller.this_binding.ensure_shared()));
            frame.constructor = caller.constructor.clone();
            frame.reject_eval_arguments = caller.reject_eval_arguments;
            frame.outer_dynamic_environments = caller
                .dynamic_environment
                .clone()
                .into_iter()
                .chain(caller.outer_dynamic_environments.iter().cloned())
                .collect();
            frame.with_environments = caller.with_environments.clone();
        }
        frame.upvalues = std::rc::Rc::new(eval_bytecode
            .main
            .upvalues
            .iter()
            .map(|spec| {
                if !spec.is_local {
                    return Err(InterpError::Internal(
                        "eval outer binding unexpectedly references an upvalue".into(),
                    ));
                }
                outer_cells
                    .get(spec.index as usize)
                    .cloned()
                    .ok_or_else(|| {
                        InterpError::Internal(format!(
                            "eval outer binding slot {} is missing",
                            spec.index
                        ))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?);
        // Eval has its own CodeId. A linked caller never lends its table to
        // dynamically parsed code, while a JIT engine can compile that body.
        #[cfg(any(feature = "jit", feature = "aot"))]
        {
            frame.native_action = self.native_action(&frame);
        }
        self.push_frame(frame);
        if is_eval {
            if let Err(error) = self.instantiate_global_bindings(
                &eval_bytecode, eval_code_id, true, true,
            ) {
                self.discard_frame();
                return Err(error);
            }
        }
        // EvalDeclarationInstantiation hoists function declarations into the
        // caller's VariableEnvironment. Instantiate them only after the eval
        // frame is active so `function_value` captures the eval lexical cells
        // and synthetic outer upvalues from that exact environment.
        let mut seen = std::collections::HashSet::new();
        let mut initializers = Vec::new();
        for (name, function_id) in eval_bytecode.eval_function_initializers.iter().rev() {
            if seen.insert(name.as_str()) {
                initializers.push((name.clone(), *function_id));
            }
        }
        initializers.reverse();
        for (name, function_id) in initializers {
            let function = self.function_value(&eval_bytecode, None, function_id)?;
            self.set_static_name(&eval_bytecode, &name, Value::function(function), false, None)?;
        }
        // eval 帧的驱动结果经 scratch 栈传递（见 call_value_mode 的分层说
        // 明——eval 体内嵌套 call_value 不能抽空本层）。
        self.scratch_stack.push(Value::undefined());
        while self.frames.len() > caller_depth {
            match self.step(enclosing_modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(value)) => {
                    self.scratch_stack.pop();
                    return Ok(value);
                }
                Ok(Step::Suspend(_)) => {
                    self.scratch_stack.pop();
                    return Err(InterpError::Internal(
                        "await is not supported in classic eval code".into(),
                    ))
                }
                Err(error) => match self.handle_exception(enclosing_modules, error, caller_depth) {
                    Ok(()) => {}
                    Err(error) => {
                        self.scratch_stack.pop();
                        return Err(error);
                    }
                },
            }
        }
        // 被调帧的 Return 已把值写进 caller 的 ret_dst 寄存器。
        let value = self.scratch_stack.pop().unwrap_or_else(Value::undefined);
        Ok(value)
    }

}
