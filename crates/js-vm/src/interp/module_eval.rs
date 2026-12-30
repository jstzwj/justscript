//! 模块求值域：run_module 驱动、图内启动/恢复、PromiseJobs drain、动态 import 完成接口、import-defer 同步评估（阶段 3 从原 interp.rs 机械搬出）



use super::*;



impl Interpreter {

    pub fn resolve_host_promise(
        &mut self,
        modules: &BytecodeGraph<'_>,
        promise: js_runtime::object::JsObject,
        value: Value,
    ) -> Result<(), InterpError> {
        crate::builtins::resolve_promise(self, modules, promise, value)
    }

    pub fn resolve_host_promise_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        promise: js_runtime::object::JsObject,
        value: Value,
    ) -> Result<(), RuntimeError> {
        self.resolve_host_promise(modules, promise, value)
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    pub fn reject_host_promise(&mut self, promise: js_runtime::object::JsObject, reason: Value) {
        crate::builtins::reject_promise(self, promise, reason);
    }

    /// Instantiate a top-level function declaration against an already-created
    /// module environment. This is used during module linking, before any body
    /// evaluation, as required by ModuleDeclarationInstantiation.
    pub fn instantiate_module_function_in_realm(
        &mut self,
        module: &BytecodeModule,
        module_index: usize,
        function_id: u32,
        locals: &mut [js_runtime::value::Cell],
        code_id: js_runtime::code::CodeId,
        module_instance: Option<js_runtime::code::ModuleInstanceId>,
    ) -> Result<Value, String> {
        if module_instance.is_some() {
            return self.with_module_realm(module_index, |vm| {
                vm.instantiate_module_function(module, module_index, function_id, locals, code_id, module_instance)
                    .map_err(InterpError::Internal)
            }).map_err(|error| format!("{error:?}"));
        }
        self.instantiate_module_function(module, module_index, function_id, locals, code_id, module_instance)
    }

    /// Entry, resumption after await and hoisted declarations must all
    /// use the module's intrinsics. Restore the caller even on a JS throw.
    fn with_module_realm<T>(
        &mut self,
        module_index: usize,
        run: impl FnOnce(&mut Self) -> Result<T, InterpError>,
    ) -> Result<T, InterpError> {
        let Some(target) = self.module_realms.get(module_index).copied().flatten() else {
            return run(self);
        };
        let prior = self.realm_id;
        self.activate_realm(target)?;
        let result = run(self);
        self.activate_realm(prior)?;
        result
    }

    pub fn instantiate_module_function(
        &self,
        module: &BytecodeModule,
        _module_index: usize,
        function_id: u32,
        locals: &mut [js_runtime::value::Cell],
        code_id: js_runtime::code::CodeId,
        module_instance: Option<js_runtime::code::ModuleInstanceId>,
    ) -> Result<Value, String> {
        let function = func_ref(module, function_id as usize);
        let mut upvalues = Vec::with_capacity(function.upvalues.len());
        for spec in &function.upvalues {
            if !spec.is_local {
                return Err(format!(
                    "top-level function {} has a non-local upvalue",
                    function.name
                ));
            }
            // 顶层函数声明的 upvalue 引用随闭包离开 locals 向量：Inline
            // 槽先提升为 Shared（引擎侧传入的模块环境 cells 天生 Shared，
            // ensure_shared 幂等直通）。
            let cell = locals
                .get_mut(spec.index as usize)
                .map(|slot| slot.ensure_shared())
                .ok_or_else(|| {
                    format!(
                        "top-level function {} captures missing slot {}",
                        function.name, spec.index
                    )
                })?;
            upvalues.push(cell);
        }
        let mut value = JsFunction::new_with_length(
            function.name.clone(),
            function_id,
            function.param_count,
            function.function_length,
        );
        value.object.borrow_mut().set_function_realm(Some(self.realm_id));
        value.module_instance = module_instance;
        value.code = code_id;
        value.code_owner = self.persistent.borrow().code_owner(code_id);
        value.upvalues = std::rc::Rc::new(upvalues);
        value.is_generator = function.is_generator;
        value.generator_default_proto = if function.is_generator {
            if function.is_async {
                self.ctx.realm.borrow().async_generator_proto.clone()
            } else {
                self.ctx.realm.borrow().generator_proto.clone()
            }
        } else {
            None
        };
        value.is_constructor = function.is_class_constructor
            || (!function.is_arrow
                && !function.is_async
                && !function.is_generator
                && !function.is_method);
        value.object.borrow_mut().proto = if function.is_generator {
            if function.is_async {
                self.async_generator_function_prototype()
            } else {
                self.generator_function_prototype()
            }
        } else if function.is_async {
            self.async_function_prototype()
        } else {
            self.function_prototype()
        };
        if !value.is_constructor && !function.is_generator {
            value
                .object
                .borrow_mut()
                .remove_string_property("prototype");
        } else if let Some(PropertyDescriptor::Data {
            value: prototype, ..
        }) = value.object.borrow().properties.get("prototype").cloned()
        {
            if let Some(prototype) = obj_as_object(&prototype) {
                prototype.borrow_mut().proto = if function.is_generator {
                    if function.is_async {
                        self.async_generator_prototype()
                    } else {
                        self.generator_prototype()
                    }
                } else {
                    self.object_prototype()
                };
                if !function.is_generator {
                    prototype.borrow_mut().insert_string_property(
                        "constructor".into(),
                        PropertyDescriptor::Data {
                            value: Value::function(value.clone()),
                            attr: js_runtime::object::Attribute {
                                writable: true,
                                enumerable: false,
                                configurable: true,
                            },
                        },
                    );
                }
            }
        }
        if !function.is_strict
            && !function.is_arrow
            && !function.is_generator
            && !function.is_async
            && !function.is_method
        {
            value.object.borrow_mut().insert_string_property(
                "caller".into(),
                PropertyDescriptor::Data {
                    value: Value::undefined(),
                    attr: js_runtime::object::Attribute::read_only(),
                },
            );
        }
        Ok(Value::function(value))
    }

    /// ECMA-262 GlobalDeclarationInstantiation for a classic Script: install
    /// the Script's top-level declarations into the realm's
    /// GlobalEnvironmentRecord before the body runs. Module and direct-eval
    /// bodies never call this — their top-level bindings are local-scoped.
    ///
    /// Object sub-record (global object): `var` names → configurable/writable/
    /// enumerable `undefined` properties when absent; function declarations →
    /// pre-instantiated and defined (overwriting any var placeholder), so a
    /// forward reference resolves to the function value (hoisting). Declarative
    /// sub-record (`global_lexical`): each `let`/`const`/`class` → a TDZ cell
    /// (mutable for `let`/`class`, immutable for `const`/`using`), finalized by
    /// `InitGlobalLexical` at the declaration site.
    ///
    /// Conflict checks surface `SyntaxError`: a lexical name redeclares an
    /// existing lexical; a var/function name collides with an existing lexical;
    /// a function name collides with a non-configurable global property.
    pub fn global_declaration_instantiation(
        &mut self,
        module: &BytecodeModule,
        code_id: js_runtime::code::CodeId,
        deletable: bool,
    ) -> Result<(), InterpError> {
        self.instantiate_global_bindings(module, code_id, deletable, false)
    }

    pub(super) fn instantiate_global_bindings(
        &mut self,
        module: &BytecodeModule,
        code_id: js_runtime::code::CodeId,
        deletable: bool,
        active_frame: bool,
    ) -> Result<(), InterpError> {
        let decls = &module.global_declarations;
        if decls.var_names.is_empty() && decls.functions.is_empty() && decls.lexical.is_empty() {
            return Ok(());
        }
        let syntax_error = |message: String| {
            InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string(message)],
                "SyntaxError",
            ))
        };

        // 1. Declaration conflicts against both halves of the existing Global
        //    Environment Record. A lexical name conflicts with an earlier
        //    global var/function declaration (`HasVarDeclaration`) and with a
        //    non-configurable own property (`HasRestrictedGlobalProperty`), in
        //    addition to the Declarative sub-record checks shared by var and
        //    function declarations.
        {
            let realm = self.ctx.realm.borrow();
            let lex = realm.global_lexical.borrow();
            let var_names = realm.global_var_names.borrow();
            for (name, _) in &decls.lexical {
                let restricted = realm
                    .global_object
                    .borrow()
                    .properties
                    .get(name)
                    .is_some_and(|descriptor| match descriptor {
                        PropertyDescriptor::Data { attr, .. }
                        | PropertyDescriptor::Accessor { attr, .. } => !attr.configurable,
                    });
                if lex.contains(name) || var_names.contains(name) || restricted {
                    return Err(syntax_error(format!(
                        "Identifier '{name}' has already been declared"
                    )));
                }
            }
            for name in &decls.var_names {
                if lex.contains(name) {
                    return Err(syntax_error(format!(
                        "Identifier '{name}' has already been declared"
                    )));
                }
            }
            for (name, _) in &decls.functions {
                if lex.contains(name) {
                    return Err(syntax_error(format!(
                        "Identifier '{name}' has already been declared"
                    )));
                }
            }
        }

        // 2. CanDeclareGlobalFunction (ECMA-262 19.2.1.2): a function
        //    declaration may take a name only if no existing own property
        //    blocks it. An existing property blocks it UNLESS it is
        //    configurable, OR a writable+enumerable data property. NaN/
        //    Infinity/undefined are non-configurable AND non-enumerable → block
        //    (`function NaN(){}` throws TypeError), reported as TypeError.
        let global_handle = self.ctx.realm.borrow().global_object.clone();
        for (name, _) in &decls.functions {
            let can_declare = {
                let data = global_handle.borrow();
                match data.properties.get(name) {
                    None => !data.non_extensible(),
                    Some(PropertyDescriptor::Data { attr, .. }) => {
                        attr.configurable || (attr.writable && attr.enumerable)
                    }
                    Some(PropertyDescriptor::Accessor { attr, .. }) => attr.configurable,
                }
            };
            if !can_declare {
                return Err(InterpError::Throw(crate::builtins::error_ctor(
                    &Value::undefined(),
                    &[Value::string(format!(
                        "Identifier '{name}' has already been declared"
                    ))],
                    "TypeError",
                )));
            }
        }

        // 3. CanDeclareGlobalVar: an existing own property is always a valid
        // var binding target; otherwise the Object Record must be extensible.
        // Perform every check before creating lexical/function/var bindings so
        // a rejected declaration instantiation leaves the global environment
        // unchanged.
        for name in &decls.var_names {
            let can_declare = {
                let data = global_handle.borrow();
                data.properties.contains_key(name) || !data.non_extensible()
            };
            if !can_declare {
                return Err(InterpError::Throw(crate::builtins::error_ctor(
                    &Value::undefined(),
                    &[Value::string(format!(
                        "Cannot declare global variable '{name}'"
                    ))],
                    "TypeError",
                )));
            }
        }

        // 4. Install Declarative sub-record TDZ cells.
        {
            let realm = self.ctx.realm.borrow();
            let mut lex = realm.global_lexical.borrow_mut();
            for (name, kind) in &decls.lexical {
                let mutable = matches!(*kind, js_bytecode::local::BindingKind::Let);
                lex.insert(
                    name.clone(),
                    js_runtime::value::Cell::uninitialized(mutable),
                );
            }
        }

        // 5. Pre-instantiate top-level functions and define them on the global
        //    object (CreateGlobalFunctionBinding: configurable+writable+
        //    enumerable; overwrites any var placeholder from step 5/earlier).
        let mut locals = if active_frame { Vec::new() } else { build_locals(&module.main, &[]) };
        for (name, fid) in &decls.functions {
            let value = if active_frame {
                // A direct eval can capture an enclosing catch parameter,
                // block lexical or an eval-local cell. Use the live frame.
                Value::function(self.function_value(module, None, *fid)?)
            } else {
                self.instantiate_module_function(module, 0, *fid, &mut locals, code_id, None)
                    .map_err(|message| {
                        InterpError::Throw(crate::builtins::error_ctor(
                            &Value::undefined(),
                            &[Value::string(message)],
                            "Error",
                        ))
                    })?
            };
            // CreateGlobalFunctionBinding (ECMA-262 9.1.1.2): if the existing
            // own property is absent OR configurable, define with the full
            // descriptor whose `configurable` is `D` (= `deletable`). Otherwise
            // the existing property is non-configurable — CanDeclareGlobalFunction
            // (step 2 above) already guaranteed it is a writable+enumerable data
            // property — so the spec's descriptor OMITS [[Configurable]], leaving
            // the existing `configurable:false` in place. Forcing
            // `configurable:deletable` here would, for a global eval
            // (`deletable=true`), trip `define_own_property`'s
            // non-configurable→configurable rejection and silently drop the
            // function binding.
            let existing_configurable =
                global_handle
                    .borrow()
                    .properties
                    .get(name)
                    .map(|d| match d {
                        PropertyDescriptor::Data { attr, .. }
                        | PropertyDescriptor::Accessor { attr, .. } => attr.configurable,
                    });
            let preserve_non_configurable = matches!(existing_configurable, Some(false));
            define_own_property(
                &global_handle,
                &Value::string(name.as_str()),
                PropertyDescriptor::Data {
                    value,
                    // `configurable` is the `D` (deletable) argument — `false`
                    // for a Script declaration (non-deletable global function,
                    // `delete f` → false), `true` for a global-eval declaration
                    // (deletable). Preserved as `false` when an existing
                    // non-configurable writable+enumerable property is being
                    // rebound (see above). writable+enumerable are always true.
                    attr: js_runtime::object::Attribute {
                        writable: true,
                        enumerable: true,
                        configurable: if preserve_non_configurable {
                            false
                        } else {
                            deletable
                        },
                    },
                },
            );
            // Only Script declarations become persistent
            // `[[VarDeclaredNames]]`. Non-strict global eval creates deletable
            // object bindings and intentionally does not make a later Script
            // lexical declaration conflict with them.
            if !deletable {
                self.ctx
                    .realm
                    .borrow()
                    .global_var_names
                    .borrow_mut()
                    .insert(name.clone());
            }
        }

        // 6. CreateGlobalVarBinding: a `var` name becomes an undefined
        //    configurable+writable+enumerable property ONLY when no own data
        //    property exists yet (never overwrites an existing binding).
        for name in &decls.var_names {
            let exists = global_handle.borrow().properties.contains_key(name);
            if !exists {
                define_own_property(
                    &global_handle,
                    &Value::string(name.as_str()),
                    PropertyDescriptor::Data {
                        value: Value::undefined(),
                        // CreateGlobalVarBinding: `configurable` is the `D`
                        // (deletable) argument — false for Script (non-deletable
                        // `var`), true for global eval.
                        attr: js_runtime::object::Attribute {
                            writable: true,
                            enumerable: true,
                            configurable: deletable,
                        },
                    },
                );
            }
            if !deletable {
                self.ctx
                    .realm
                    .borrow()
                    .global_var_names
                    .borrow_mut()
                    .insert(name.clone());
            }
        }
        Ok(())
    }

    /// Record Test262's `$DONE` signal. When `error` is `Some`, `$DONE` was
    /// invoked with a failure value; that value is retained so the host runner
    /// can classify the test as failed even though the throw is swallowed by
    /// the surrounding Promise reaction. First error wins.
    pub(crate) fn mark_test262_done(&mut self, error: Option<Value>) {
        let mut realm = self.ctx.realm.borrow_mut();
        realm.test262_done_called = true;
        if realm.test262_done_error.is_none() {
            realm.test262_done_error = error;
        }
    }

    /// Execute a compiled module's top-level function.
    pub fn run_module(&mut self, module: Rc<BytecodeModule>) -> Result<Value, InterpError> {
        let code_id = self
            .persistent
            .borrow_mut()
            .register_code(module.clone())
            .map_err(|_| InterpError::Internal("code store id space exhausted".into()))?;
        // GlobalDeclarationInstantiation for a classic Script: install var/
        // function/lexical declarations before the body runs. Module bodies
        // keep their top-level bindings module-scoped and skip this.
        if !module.is_module {
            self.global_declaration_instantiation(&module, code_id, false)?;
        }
        let modules = [&*module];
        let locals = build_locals(&module.main, &[]);
        self.run_module_in_graph(&modules, 0, locals, code_id)
    }

    /// Run bytecode that is ALREADY registered under `code_id`. The module is
    /// resolved from the `PersistentVmState` code store — the SINGLE source of
    /// bytecode identity — so a caller CANNOT submit two competing identities
    /// (a `module` argument AND a `code_id` that disagree, where GDI/locals use
    /// one and frame resolution uses the other). Two interpreters (e.g. two
    /// realms sharing one `PersistentVmState`) can therefore execute the SAME
    /// `CodeId` and differ ONLY by realm, which is what makes the per-realm
    /// tagged-template cache isolatable.
    ///
    /// An unregistered `code_id` returns `InterpError::Internal` rather than
    /// running against stale or wrong bytecode: a well-formed execution never
    /// hands out an id without registering it, so a store miss is an invariant
    /// violation (surfaced as a test failure, not silent misexecution or an
    /// out-of-bounds risk). Does everything `run_module` does
    /// (GlobalDeclarationInstantiation for classic Scripts, local-cell setup)
    /// except registering a new id.
    pub fn run_registered_code(
        &mut self,
        code_id: js_runtime::code::CodeId,
    ) -> Result<Value, InterpError> {
        // Resolve the ONE module for this id from the store. The returned Rc is
        // a cloned handle, so the `PersistentVmState` borrow is released at the
        // end of this statement — GDI/run below hold no borrow across a RefCell
        // boundary into dispatch.
        let module = self
            .persistent
            .borrow()
            .resolve_code(code_id)
            .ok_or_else(|| {
                InterpError::Internal(format!(
                    "run_registered_code: code id is not registered in the code store"
                ))
            })?;
        if !module.is_module {
            self.global_declaration_instantiation(&module, code_id, false)?;
        }
        let modules = [&*module];
        let locals = build_locals(&module.main, &[]);
        self.run_module_in_graph(&modules, 0, locals, code_id)
    }

    /// Execute one top-level module using pre-instantiated environment cells.
    /// Functions created during execution retain `module_index`, so imports can
    /// call bytecode defined in another module from the same graph.
    pub fn run_module_in_graph(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        locals: Vec<js_runtime::value::Cell>,
        code_id: js_runtime::code::CodeId,
    ) -> Result<Value, InterpError> {
        let Some(module) = modules.get(module_index).copied() else {
            return Err(InterpError::Internal(format!(
                "module index {module_index} is outside the bytecode graph"
            )));
        };
        if locals.len() != module.main.locals.slot_count() as usize {
            return Err(InterpError::Internal(format!(
                "module environment has {} cells, expected {}",
                locals.len(),
                module.main.locals.slot_count()
            )));
        }
        if let Err(errors) = js_bytecode::verify_module(module) {
            let detail = errors
                .iter()
                .take(3)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(InterpError::Internal(format!("invalid bytecode: {detail}")));
        }
        let mut outcome = self.start_module_in_graph(modules, module_index, locals, code_id)?;
        loop {
            match outcome {
                ModuleExecution::Completed(value) => {
                    // Drive any promise jobs (including async-generator
                    // `yield*` continuations suspended on pending promises) to
                    // completion. A top-level script that starts an async chain
                    // must not leave it stranded: run jobs until none remain. A
                    // suspended continuation whose promise never settles (no
                    // host event loop to resolve it) has no job queued, so the
                    // loop exits instead of spinning.
                    while self.has_promise_jobs() {
                        self.drain_jobs(modules)?;
                    }
                    return Ok(value);
                }
                ModuleExecution::Suspended => {
                    self.drain_jobs(modules)?;
                    outcome = self.resume_module_in_graph(modules, module_index)?;
                }
            }
        }
    }

    pub fn start_module_in_graph(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        locals: Vec<js_runtime::value::Cell>,
        code_id: js_runtime::code::CodeId,
    ) -> Result<ModuleExecution, InterpError> {
        self.with_module_realm(module_index, |vm| {
            vm.prepare_module_frame(modules, module_index, locals, code_id)?;
            vm.dispatch_module(modules, module_index)
        })
    }

    pub(super) fn prepare_module_frame(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        locals: Vec<js_runtime::value::Cell>,
        code_id: js_runtime::code::CodeId,
    ) -> Result<(), InterpError> {
        let module = modules.get(module_index).copied().ok_or_else(|| {
            InterpError::Internal(format!(
                "module index {module_index} is outside the bytecode graph"
            ))
        })?;
        if locals.len() != module.main.locals.slot_count() as usize {
            return Err(InterpError::Internal(format!(
                "module environment has {} cells, expected {}",
                locals.len(),
                module.main.locals.slot_count()
            )));
        }
        // The suspended-state guard only applies to module-graph frames
        // (Script/eval cannot suspend on TLA `await`). When no instance mapping
        // is installed (Script/eval runs), there is by construction nothing
        // suspended for this slot, so skip the check.
        if let Some(instance) = self
            .module_instances
            .as_ref()
            .and_then(|m| m.forward.get(module_index).copied())
        {
            if self.suspended_modules.contains_key(&instance) {
                return Err(InterpError::Internal(format!(
                    "module {module_index} is already suspended"
                )));
            }
        }
        self.error_trace.clear();
        self.steps = 0;
        self.clear_frames();
        let mut frame = CallFrame::with_locals(
            module.is_module.then_some(module_index),
            0,
            locals,
            module.main.span,
        );
        frame.registers =
            vec![Value::undefined(); module.main.register_count as usize];
        frame.realm_id = Some(self.realm_id);
        // Set the top-level module frame's Module Record identity from the
        // current graph's forward mapping (`Some` for module frames; absent for
        // Script/eval runs, where module_instances is None → identity stays
        // `None`). Identity is what import.meta / suspension state keys on;
        // graph_slot is addressing only.
        frame.module_instance = module
            .is_module
            .then(|| {
                self.module_instances
                    .as_ref()
                    .and_then(|m| m.forward.get(module_index).copied())
            })
            .flatten();
        if !code_id.is_null() {
            // Script/eval frame: attach the registered bytecode so dispatch
            // resolves it without a per-instruction store lookup. A non-null id
            // MUST resolve (the store never forgets), else InternalError —
            // never a silent graph fallback.
            frame.set_stored_code(code_id, self.resolve_frame_code(code_id)?);
        }
        // The top-level frame's VariableEnvironment IS the global record iff
        // this bytecode's `<main>` runs in the global scope (compiler's
        // `is_global_body`): a classic Script, or a sloppy indirect/direct-
        // global eval. A direct eval reads its CALLER frame's value here to
        // decide if its own sloppy var/function leak to the global object —
        // replacing the `func_index == 0 && outer_bindings.is_empty()`
        // heuristic. Module top-level and ordinary-function frames stay false.
        frame.runs_in_global_scope = module.is_global_body;
        if !module.is_module {
            let global_this = Value::object(self.ctx.realm.borrow().global_object.clone());
            frame.this = global_this.clone();
            frame.this_binding = js_runtime::value::Cell::inline_mutable(global_this);
        }
        #[cfg(any(feature = "jit", feature = "aot"))]
        {
            frame.native_action = self.native_action(&frame);
        }
        self.push_frame(frame);
        Ok(())
    }

    pub fn start_module_in_graph_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        locals: Vec<js_runtime::value::Cell>,
        code_id: js_runtime::code::CodeId,
    ) -> Result<ModuleExecution, RuntimeError> {
        self.start_module_in_graph(modules, module_index, locals, code_id)
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    pub fn resume_module_in_graph(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<ModuleExecution, InterpError> {
        let instance = self.instance_at(module_index)?;
        let suspended = self.suspended_modules.remove(&instance).ok_or_else(|| {
            InterpError::Internal(format!("module {module_index} is not suspended"))
        })?;
        let push_result = suspended.push_result;
        let site = suspended.site.clone();
        match crate::builtins::promise_result(&suspended.awaited) {
            Some(crate::builtins::AwaitedPromise::Pending) => {
                self.suspended_modules.insert(instance, suspended);
                return Ok(ModuleExecution::Suspended);
            }
            Some(crate::builtins::AwaitedPromise::Fulfilled(value)) => {
                self.step_epoch = self.step_epoch.wrapping_add(1);
                self.frames = suspended.frames;
                // `push_result` (ordinary top-level `await`) pushes the resolved
                // value back for the opcode to consume; a disposer / `for await`
                // close never does (the replayed `DisposeResources` / the
                // following finally reads no value here).
                if push_result {
                    // 注入槽 = 挂起指令（pc-1，Await）的 a 槽。旧实现读
                    // 模块帧的 ret_dst——模块帧没有 caller，ret_dst 是无
                    // 意义值（常为 0），顶层 `class { [await k]() {} }` 的
                    // class@r0 被恢复值覆写 → DefineClassFieldKey 报
                    // "computed class key target is not a function"。
                    let dst = self
                        .frames
                        .last()
                        .map(|f| Self::frame_slot_a(modules, f, -1))
                        .unwrap_or(0);
                    if let Some(frame) = self.frames.last_mut() {
                        let idx = dst as usize;
                        if idx < frame.registers.len() {
                            frame.registers[idx] = value.clone();
                        }
                    }
                }
                self.route_await_completion(modules, &site, push_result, value, false, 0)?;
            }
            Some(crate::builtins::AwaitedPromise::Rejected(value)) => {
                self.step_epoch = self.step_epoch.wrapping_add(1);
                self.frames = suspended.frames;
                self.route_await_completion(modules, &site, push_result, value, true, 0)?;
            }
            None => unreachable!("await continuation must hold a Promise"),
        }
        self.dispatch_module(modules, module_index)
    }

    pub fn resume_module_in_graph_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<ModuleExecution, RuntimeError> {
        self.with_module_realm(module_index, |vm| {
            vm.resume_module_in_graph(modules, module_index)
        })
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    pub fn module_is_ready(&self, module_index: usize) -> bool {
        let Some(instance) = self
            .module_instances
            .as_ref()
            .and_then(|m| m.forward.get(module_index).copied())
        else {
            return false;
        };
        self.suspended_modules
            .get(&instance)
            .is_some_and(|suspended| {
                !matches!(
                    crate::builtins::promise_result(&suspended.awaited),
                    Some(crate::builtins::AwaitedPromise::Pending)
                )
            })
    }

    pub fn run_promise_jobs(&mut self, modules: &BytecodeGraph<'_>) -> Result<(), InterpError> {
        self.drain_jobs(modules)
    }

    pub fn run_promise_jobs_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<(), RuntimeError> {
        self.run_promise_jobs(modules)
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    /// Run at most one Promise job. Module evaluation uses this narrow
    /// checkpoint so a newly-settled top-level await can resume before an
    /// unrelated promise chain drains its later reactions.
    pub fn run_one_promise_job_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<(), RuntimeError> {
        self.drain_promise_jobs_up_to(modules, 1)
            .map_err(|error| self.runtime_error(modules, module_index, error))
    }

    pub(crate) fn runtime_error(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        error: InterpError,
    ) -> RuntimeError {
        let fallback = modules
            .get(module_index)
            .and_then(|module| module.source.clone());
        let stack = std::mem::take(&mut self.error_trace);
        let source = stack
            .first()
            .and_then(|frame| frame.source.clone())
            .or(fallback);
        match error {
            InterpError::Throw(value) => RuntimeError::Exception(JsException {
                value,
                source,
                stack,
            }),
            InterpError::Internal(message) => {
                RuntimeError::Fault(EngineFault::new(message, source, stack))
            }
        }
    }

    pub(crate) fn dispatch_module(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<ModuleExecution, InterpError> {
        match self.dispatch(modules)? {
            Step::Done(value) => Ok(ModuleExecution::Completed(value)),
            Step::Suspend(suspend) => {
                self.step_epoch = self.step_epoch.wrapping_add(1);
                let frames = std::mem::take(&mut self.frames);
                let instance = self.instance_at(module_index)?;
                self.suspended_modules.insert(
                    instance,
                    SuspendedModule {
                        frames,
                        awaited: suspend.awaited,
                        push_result: suspend.push_result,
                        site: suspend.site,
                    },
                );
                Ok(ModuleExecution::Suspended)
            }
            Step::More => unreachable!(),
        }
    }

    pub(super) fn register_script(
        &mut self,
        module: &Rc<BytecodeModule>,
    ) -> Result<js_runtime::code::CodeId, RuntimeError> {
        let code_id = self
            .register_code(module.clone())
            .map_err(|error| self.runtime_error(&[module], 0, error))?;
        // A classic Script installs var/function bindings on the global
        // object and let/const/class in global_lexical. Modules use their
        // own environment, prepared by the module loader.
        if !module.is_module {
            self.global_declaration_instantiation(module, code_id, false)
                .map_err(|error| self.runtime_error(&[module], 0, error))?;
        }
        Ok(code_id)
    }

    pub fn run_module_report(&mut self, module: Rc<BytecodeModule>) -> Result<Value, RuntimeError> {
        // 注册 GC 持久根(栈式,嵌套 Interpreter 安全;guard drop 时恢复外层)。
        let _gc_roots = GcRoots::install(self);
        let code_id = self.register_script(&module)?;
        let modules = [&*module];
        let locals = build_locals(&module.main, &[]);
        self.run_module_in_graph_report(&modules, 0, locals, code_id)
    }

    pub fn run_module_in_graph_report(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
        locals: Vec<js_runtime::value::Cell>,
        code_id: js_runtime::code::CodeId,
    ) -> Result<Value, RuntimeError> {
        let source = modules
            .get(module_index)
            .and_then(|module| module.source.clone());
        match self.run_module_in_graph(modules, module_index, locals, code_id) {
            Ok(value) => Ok(value),
            Err(InterpError::Throw(value)) => {
                let stack = std::mem::take(&mut self.error_trace);
                let source = stack
                    .first()
                    .and_then(|frame| frame.source.clone())
                    .or(source);
                Err(RuntimeError::Exception(JsException {
                    value,
                    source,
                    stack,
                }))
            }
            Err(InterpError::Internal(message)) => {
                let stack = std::mem::take(&mut self.error_trace);
                let source = stack
                    .first()
                    .and_then(|frame| frame.source.clone())
                    .or(source);
                Err(RuntimeError::Fault(EngineFault::new(
                    message, source, stack,
                )))
            }
        }
    }

    pub(crate) fn enqueue_promise_job(&mut self, job: PromiseJob) {
        self.jobs.push_back(job);
    }

    pub(crate) fn drain_jobs(&mut self, modules: &BytecodeGraph<'_>) -> Result<(), InterpError> {
        loop {
            self.drain_promise_jobs_up_to(modules, usize::MAX)?;
            if !self.wait_for_agent_job() {
                return Ok(());
            }
        }
    }

    pub(crate) fn drain_promise_jobs_up_to(
        &mut self,
        modules: &BytecodeGraph<'_>,
        limit: usize,
    ) -> Result<(), InterpError> {
        let mut remaining = limit;
        while remaining > 0 {
            if !self.persistent.borrow().atomics_waiters.is_empty() {
                self.poll_atomic_waiters();
            }
            let Some(job) = self.jobs.pop_front() else {
                break;
            };
            remaining -= 1;
            match job {
                PromiseJob::Reaction {
                    reaction,
                    argument,
                    rejected,
                } => {
                    if let Some(continuation) = reaction.continuation {
                        let task = continuation.as_any().downcast_ref::<AwaitReaction>()
                            .and_then(|state| state.0.take())
                            .ok_or_else(|| InterpError::Internal("invalid or consumed await reaction".into()))?;
                        self.resume_async_continuation(modules, task, argument, rejected)?;
                        continue;
                    }
                    if let Some(element) = reaction.promise_all {
                        if rejected {
                            let result = element.state.borrow().result.clone();
                            crate::builtins::reject_promise(self, result, argument);
                            continue;
                        }
                        let completed = {
                            let mut state = element.state.borrow_mut();
                            if state.already_called[element.index] {
                                None
                            } else {
                                state.already_called[element.index] = true;
                                state.values[element.index] = argument;
                                state.remaining =
                                    state.remaining.checked_sub(1).ok_or_else(|| {
                                        InterpError::Internal(
                                            "Promise.all remaining count underflowed".into(),
                                        )
                                    })?;
                                (state.remaining == 0)
                                    .then(|| (state.result.clone(), state.values.clone()))
                            }
                        };
                        if let Some((result, values)) = completed {
                            let array = make_array(values, self.array_prototype());
                            crate::builtins::fulfill_promise(self, result, array);
                        }
                        continue;
                    }
                    let handler = if rejected {
                        reaction.on_rejected.clone()
                    } else {
                        reaction.on_fulfilled.clone()
                    };
                    let outcome = match handler {
                        Some(handler) => self
                            .call_value(
                                modules,
                                handler,
                                vec![argument.clone()],
                                Value::undefined(),
                            )
                            .map(|value| (false, value)),
                        None => Ok((rejected, argument)),
                    };
                    match outcome {
                        Ok((true, value)) => match &reaction.capability {
                            Some(capability) => {
                                self.call_value(
                                    modules,
                                    capability.reject.clone(),
                                    vec![value],
                                    Value::undefined(),
                                )?;
                            }
                            None => {
                                crate::builtins::reject_promise(self, reaction.result, value)
                            }
                        },
                        Ok((false, value)) => match &reaction.capability {
                            Some(capability) => {
                                self.call_value(
                                    modules,
                                    capability.resolve.clone(),
                                    vec![value],
                                    Value::undefined(),
                                )?;
                            }
                            None => {
                                crate::builtins::resolve_promise(
                                    self, modules, reaction.result, value,
                                )?;
                            }
                        },
                        Err(InterpError::Throw(value)) => match &reaction.capability {
                            Some(capability) => {
                                self.call_value(
                                    modules,
                                    capability.reject.clone(),
                                    vec![value],
                                    Value::undefined(),
                                )?;
                            }
                            None => {
                                crate::builtins::reject_promise(self, reaction.result, value)
                            }
                        },
                        Err(error) => return Err(error),
                    }
                }
                PromiseJob::ResolveThenable {
                    promise,
                    thenable,
                    then,
                } => {
                    let (resolve, reject) = crate::builtins::resolving_functions(self, &promise);
                    if let Err(error) = self.call_value(
                        modules,
                        then,
                        vec![resolve, reject.clone()],
                        thenable,
                    ) {
                        match error {
                            // 27.5.2.2 step 3: reject *through the resolving
                            // function* — a pair already used by an
                            // exception-after-resolve inside `then` is a no-op.
                            InterpError::Throw(reason) => {
                                if let Err(error) = self.call_value(
                                    modules,
                                    reject,
                                    vec![reason],
                                    Value::undefined(),
                                ) {
                                    return Err(error);
                                }
                            }
                            error => return Err(error),
                        }
                    }
                }
                PromiseJob::AsyncGeneratorRequest { generator, request } => {
                    // This is a QUEUED request now starting. It is not active
                    // yet; install it as the active request before running the
                    // body so a nested `.next()` during the request queues.
                    {
                        let mut state = generator.borrow_mut();
                        let async_state =
                            state.async_state.as_mut().expect("async generator state");
                        debug_assert!(
                            async_state.active_request.is_none(),
                            "starting queued request while one is active"
                        );
                        async_state.active_request = Some(request.clone());
                    }
                    if generator.borrow().done {
                        match request.kind {
                            GeneratorResumeKind::Throw => crate::builtins::reject_promise(
                                self,
                                request.promise.clone(),
                                request.value,
                            ),
                            GeneratorResumeKind::Return => {
                                async_generator_await_return(
                                    self,
                                    modules,
                                    request.promise.clone(),
                                    request.value.clone(),
                                )?;
                            }
                            GeneratorResumeKind::Next => crate::builtins::fulfill_promise(
                                self,
                                request.promise.clone(),
                                iter_result(Value::undefined(), true),
                            ),
                        }
                        {
                            let mut state = generator.borrow_mut();
                            state.async_state.as_mut().unwrap().active_request = None;
                        }
                        self.finish_async_generator_request(generator);
                        continue;
                    }
                    let target_depth = self.frames.len();
                    self.checkout_generator(
                        generator.clone(),
                        request.kind,
                        request.value.clone(),
                    )?;
                    self.top().async_generator_promise = Some(request.promise.clone());
                    if request.kind == GeneratorResumeKind::Return {
                        self.suspend_async_generator_return_request(modules, request.value)?;
                    }
                    while self.frames.len() > target_depth {
                        match self.step(modules) {
                            Ok(Step::More) => {}
                            Ok(Step::Done(_)) => break,
                            Ok(Step::Suspend(_)) => {
                                return Err(InterpError::Internal(
                                    "async generator request entered module suspension".into(),
                                ))
                            }
                            Err(error) => self.handle_exception(modules, error, target_depth)?,
                        }
                    }

                }
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_deferred_namespace(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
    ) -> Result<(), InterpError> {
        let module_index = match value.data() {
            ValueData::Object(object) => object.borrow().deferred_module().copied(),
            _ => None,
        };
        let Some(module_index) = module_index else {
            return Ok(());
        };
        // Status + cached error are the single source of truth (shared with the
        // engine's evaluation driver). An already-evaluated module needs no work.
        match self.module_status(module_index)? {
            ModuleStatus::Evaluated => return Ok(()),
            // A module that previously threw re-throws the SAME cached error
            // object — its body is never re-run. The engine's `fail_module` and
            // `evaluate_deferred_sync` both cache the original value on the
            // shared table, so a later namespace `[[Get]]` and a
            // `dynamic import(...)` see one and the same error.
            ModuleStatus::Errored => {
                let cached = self
                    .module_cached_error(module_index)?
                    .unwrap_or_else(|| type_error("deferred module evaluation failed"));
                return Err(InterpError::Throw(cached));
            }
            _ => {}
        }
        // ECMA-262 import-defer EnsureDeferredNamespaceEvaluation: if the module
        // is not yet evaluated and cannot be synchronously evaluated RIGHT NOW
        // (it is mid-evaluation / mid-async-evaluation, has a top-level `await`,
        // or one of its requested dependencies is not sync-ready), a namespace
        // [[Get]] MUST throw TypeError. It must NOT attempt to run a possibly-
        // suspending module inline (the old nested-`step` path panicked here on
        // TLA via `unreachable!("nested module execution cannot suspend")`).
        let mut seen = std::collections::HashSet::new();
        if !self.ready_for_sync_execution(module_index, &mut seen)? {
            return Err(InterpError::Throw(type_error(
                "Cannot evaluate deferred module synchronously: it is evaluating, \
                 awaits, or a requested dependency is not ready",
            )));
        }
        // ReadyForSyncExecution is true → the module and its whole requested-dep
        // cone are Linked with no top-level await, so running them here CANNOT
        // suspend. This is the ONLY path that uses a nested `step` loop, and it
        // is gated so Suspend is unreachable.
        self.evaluate_deferred_sync(modules, module_index)
    }

    /// Deferred namespace operations treat symbols and the special `then`
    /// lookup as ordinary namespace keys. Every other string key first obtains
    /// the module's export list, which synchronously evaluates the deferred
    /// module when possible.
    pub(crate) fn ensure_deferred_namespace_for_key(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: &Value,
        key: &Value,
    ) -> Result<(), InterpError> {
        let is_deferred =
            obj_as_object(value).is_some_and(|object| object.borrow().deferred_module().is_some());
        if !is_deferred
            || matches!(key.data(), ValueData::Symbol(_))
            || matches!(key.data(), ValueData::String(name) if name.as_str() == "then")
        {
            return Ok(());
        }
        self.ensure_deferred_namespace(modules, value)
    }

    /// The shared evaluation-state table, or `Internal` when no module graph is
    /// configured (Script/eval — a deferred namespace is never observed there,
    /// so a read at that point is a corrupted invariant, NOT a silent `Unlinked`).
    pub(crate) fn eval_state_table(
        &self,
    ) -> Result<&Rc<RefCell<Vec<crate::ModuleEvaluationState>>>, InterpError> {
        self.evaluation_status.as_ref().ok_or_else(|| {
            InterpError::Internal(
                "deferred-namespace status read/written with no module evaluation state table"
                    .into(),
            )
        })
    }

    /// Read a module's evaluation status from the shared table (single source).
    /// A missing table or an out-of-bounds index is an `Internal` error — the
    /// graph and the status table MUST stay slot-parallel, so a mismatch is a
    /// bug to surface, never a silent fallback to `Unlinked` (which would mask
    /// the corruption and re-evaluate, or skip, the wrong module).
    pub(crate) fn module_status(&self, index: usize) -> Result<ModuleStatus, InterpError> {
        let state = self.eval_state_table()?.borrow();
        if index >= state.len() {
            return Err(InterpError::Internal(format!(
                "module evaluation state index {index} out of bounds (len {})",
                state.len()
            )));
        }
        Ok(state[index].status)
    }

    /// Read a module's cached evaluation error (`None` unless `Errored`). Same
    /// bounds contract as [`module_status`](Self::module_status).
    pub(crate) fn module_cached_error(&self, index: usize) -> Result<Option<Value>, InterpError> {
        let state = self.eval_state_table()?.borrow();
        if index >= state.len() {
            return Err(InterpError::Internal(format!(
                "module evaluation state index {index} out of bounds (len {})",
                state.len()
            )));
        }
        Ok(state[index].error.clone())
    }

    /// Write a module's evaluation status on the shared table. Same bounds
    /// contract as [`module_status`](Self::module_status) — no silent no-op.
    pub(crate) fn set_module_status(&self, index: usize, status: ModuleStatus) -> Result<(), InterpError> {
        let mut state = self.eval_state_table()?.borrow_mut();
        if index >= state.len() {
            return Err(InterpError::Internal(format!(
                "module evaluation state index {index} out of bounds (len {})",
                state.len()
            )));
        }
        state[index].status = status;
        Ok(())
    }

    /// Atomically mark a module `Errored` and cache the original thrown value
    /// on the shared table, so a later namespace `[[Get]]` or
    /// `dynamic import(...)` re-throws / rejects the SAME error object. Same
    /// bounds contract as [`module_status`](Self::module_status).
    pub(crate) fn set_module_errored(&self, index: usize, error: Value) -> Result<(), InterpError> {
        let mut state = self.eval_state_table()?.borrow_mut();
        if index >= state.len() {
            return Err(InterpError::Internal(format!(
                "module evaluation state index {index} out of bounds (len {})",
                state.len()
            )));
        }
        state[index].status = ModuleStatus::Errored;
        state[index].error = Some(error);
        Ok(())
    }

    /// ECMA-262 import-defer ReadyForSyncExecution: can `module` be evaluated to
    /// completion synchronously (no top-level await, nowhere to suspend)? A
    /// `seen` set terminates cycles (a module re-encountered mid-DFS is treated
    /// as ready — its evaluation is already in progress on an outer frame).
    /// Scans the ALL-phase requested cone (`requested_deps`): a module is
    /// sync-ready only if it AND every requested dependency (including
    /// defer-imported ones) is Linked with no TLA.
    pub(crate) fn ready_for_sync_execution(
        &self,
        module: usize,
        seen: &mut std::collections::HashSet<usize>,
    ) -> Result<bool, InterpError> {
        if !seen.insert(module) {
            return Ok(true); // cycle — already being evaluated (or evaluated) above
        }
        match self.module_status(module)? {
            ModuleStatus::Evaluated => Ok(true),
            ModuleStatus::Evaluating | ModuleStatus::EvaluatingAsync => Ok(false),
            ModuleStatus::Linked => {
                let has_tla = self
                    .deferred_modules
                    .as_ref()
                    .and_then(|graph| graph.has_tla.get(module).copied())
                    .unwrap_or(false);
                if has_tla {
                    return Ok(false);
                }
                let deps = self
                    .deferred_modules
                    .as_ref()
                    .and_then(|graph| graph.requested_deps.get(module).cloned())
                    .unwrap_or_default();
                for dependency in deps {
                    if !self.ready_for_sync_execution(dependency, seen)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            // Unlinked / Linking / Errored → not sync-ready.
            _ => Ok(false),
        }
    }

    /// Synchronously evaluate a deferred module that ReadyForSyncExecution has
    /// confirmed is safe (Linked, no TLA, all requested deps sync-ready).
    /// Mirrors the engine's `inner_evaluation` structure: status guard →
    /// Evaluating → recurse the ordinary (Eval-phase) deps → run body →
    /// Evaluated. The `Evaluating` guard terminates cycles (an outer frame owns
    /// the re-entry). On ANY failure (a dep or the body throwing) the module is
    /// flipped to `Errored` with the ORIGINAL error cached before the error
    /// propagates — so a repeat access re-throws the same value and never
    /// re-runs the body (it was previously left stranded at `Evaluating`, which
    /// made the second access throw a fresh `TypeError` instead).
    pub(crate) fn evaluate_deferred_sync(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<(), InterpError> {
        match self.module_status(module_index)? {
            ModuleStatus::Evaluated | ModuleStatus::Evaluating | ModuleStatus::EvaluatingAsync => {
                return Ok(())
            }
            ModuleStatus::Linked => {}
            other => {
                return Err(InterpError::Internal(format!(
                    "deferred sync evaluation of module {module_index} in unexpected state {other:?}"
                )));
            }
        }
        self.set_module_status(module_index, ModuleStatus::Evaluating)?;
        let outcome = self.with_module_realm(module_index, |vm| {
            vm.run_deferred_module_body(modules, module_index)
        });
        match outcome {
            Ok(()) => {
                self.set_module_status(module_index, ModuleStatus::Evaluated)?;
                Ok(())
            }
            Err(InterpError::Throw(value)) => {
                // The body (or an ordinary Eval dependency) threw: cache the
                // ORIGINAL error and flip to Errored atomically, then propagate
                // the same value. A later namespace [[Get]] / dynamic import
                // reads this cached value back.
                self.set_module_errored(module_index, value.clone())?;
                Err(InterpError::Throw(value))
            }
            Err(error) => {
                // A non-JS-throw internal fault: still mark Errored (no cached
                // value) so re-access fails fast via ReadyForSync=false, and
                // propagate the original internal error for diagnosis.
                self.set_module_status(module_index, ModuleStatus::Errored)?;
                Err(error)
            }
        }
    }

    /// Run the deferred module's ordinary (Eval-phase) dependencies, then its
    /// body. The status guard and the `Evaluating` transition are the caller's
    /// ([`evaluate_deferred_sync`](Self::evaluate_deferred_sync)); this performs
    /// only the work and returns the raw outcome so the caller caches the error
    /// on failure. Uses `evaluation_deps` (NOT the all-phase `requested_deps`):
    /// touching a parent namespace evaluates the parent and its regular imports
    /// but NOT its `import defer` children.
    pub(crate) fn run_deferred_module_body(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module_index: usize,
    ) -> Result<(), InterpError> {
        let (evaluation_deps, locals) = {
            let graph = self.deferred_modules.as_ref().ok_or_else(|| {
                InterpError::Internal("deferred namespace has no registered module graph".into())
            })?;
            // A JSON Module Record already contains the parsed value in
            // its immutable default binding. Executing the placeholder
            // declaration would attempt to initialize that binding twice.
            if graph.preinitialized.contains(&module_index) {
                return Ok(());
            }
            (
                graph
                    .evaluation_deps
                    .get(module_index)
                    .cloned()
                    .unwrap_or_default(),
                graph.locals.get(module_index).cloned().ok_or_else(|| {
                    InterpError::Internal(format!("missing deferred module {module_index}"))
                })?,
            )
        };
        for dependency in evaluation_deps {
            self.evaluate_deferred_sync(modules, dependency)?;
        }
        let module = modules.get(module_index).copied().ok_or_else(|| {
            InterpError::Internal(format!(
                "missing bytecode for deferred module {module_index}"
            ))
        })?;
        let target_depth = self.frames.len();
        let mut frame = CallFrame::with_locals(
            Some(module_index),
            0,
            locals,
            module.main.span,
        );
        frame.registers =
            vec![Value::undefined(); module.main.register_count as usize];
        self.push_frame(frame);
        // Carry the deferred module's instance identity, mirroring the top-level
        // module frame (`start_module_in_graph`): a deferred module runs inside
        // its own Module Record, so a function created in its body inherits the
        // instance id and resolves a graph slot via the instance→slot map at
        // call time. Without this, such a function got `module_instance = None`
        // and (the frame being `ModuleGraph`-sourced) NULL `code`, so `invoke`
        // could only "resolve" it by aliasing slot 0 — exactly the addressing
        // confusion `graph_slot: Option<usize>` removes.
        if let Some(frame) = self.frames.last_mut() {
            frame.realm_id = Some(self.realm_id);
            frame.module_instance = self
                .module_instances
                .as_ref()
                .and_then(|m| m.forward.get(module_index).copied());
        }
        while self.frames.len() > target_depth {
            match self.step(modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(_)) => break,
                // ReadyForSyncExecution excluded TLA from this whole cone, so a
                // suspend is mathematically impossible — a genuine invariant
                // violation if it ever fires (was the panic that made
                // `get-other-while-evaluating-async` INCOMPLETE).
                Ok(Step::Suspend(_)) => unreachable!(
                    "deferred sync evaluation cannot suspend: ReadyForSyncExecution excluded TLA"
                ),
                Err(error) => match self.handle_exception(modules, error, target_depth) {
                    Ok(()) => {}
                    Err(error) => return Err(error),
                },
            }
        }
        Ok(())
    }

}
