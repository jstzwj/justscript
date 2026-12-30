//! 调用域：invoke/invoke_native/invoke_bytecode/ordinary_call_bind_this/Arguments 安装/绑定与环境解析（with/sloppy-eval/static）（阶段 3 从原 interp.rs 机械搬出）



use super::*;



impl Interpreter {
    /// The base for a prepared identifier is chosen before the RHS. Only
    /// specialize an own data property on the active global, and check the
    /// live descriptor again after any intervening user code. A miss leaves
    /// the reference intact for ordinary GetBindingValue / SetMutableBinding.
    pub(super) fn try_global_reference(
        &mut self,
        op: Opcode,
        a: u16,
        b: u16,
        fallback: u16,
    ) -> Option<()> {
        let frame = self.frames.last_mut()?;
        let realm = self.ctx.realm.borrow();
        match op {
            Opcode::PrepareNameRef | Opcode::PrepareNameRefStrict => {
                if fallback != 0 || !frame.with_environments.is_empty() {
                    return None;
                }
                let module = frame.stored_module()?;
                let body = func_ref(module, frame.func_index);
                let ValueData::String(key) = module.constants.get(b).data() else {
                    return None;
                };
                let name = key.as_str();
                // Closures retain their caller's variable environment even
                // when it is empty. Only a binding of this particular name
                // changes resolution. Check it afresh before preparing the
                // reference, never again after evaluating the RHS.
                if body.locals.get(name).is_some()
                    || body.upvalue_names.iter().any(|n| n == name)
                    || frame.dynamic_environment.iter()
                        .chain(&frame.outer_dynamic_environments)
                        .any(|env| env.borrow().contains_key(name))
                    || realm.global_lexical.borrow().contains(name)
                    || !matches!(
                        realm.global_object.borrow().properties.get(name),
                        Some(PropertyDescriptor::Data { .. })
                    )
                {
                    return None;
                }
                frame.binding_references.prepare_global(
                    a, realm.global_object.clone(), key.clone(),
                    op == Opcode::PrepareNameRefStrict || body.is_strict || module.is_module,
                );
            }
            Opcode::GetNameRef | Opcode::PutNameRef => {
                let store = op == Opcode::PutNameRef;
                let id = if store { a } else { b };
                let (handle, name) = frame.binding_references.global(id)?;
                if !Gc::ptr_eq(handle, &realm.global_object) {
                    return None;
                }
                if store {
                    {
                        let mut data = handle.borrow_mut();
                        let PropertyDescriptor::Data { value, attr } = data.properties.get_mut(name)? else {
                            return None;
                        };
                        if !attr.writable {
                            return None;
                        }
                        *value = frame.registers[b as usize].clone();
                    }
                    frame.binding_references.finish_global(id);
                } else {
                    let data = handle.borrow();
                    let PropertyDescriptor::Data { value, .. } = data.properties.get(name)? else {
                        return None;
                    };
                    frame.registers[a as usize] = value.clone();
                }
            }
            _ => return None,
        }
        Some(())
    }


    /// Object Environment Record `HasBinding`, including @@unscopables.
    pub(crate) fn with_binding_object(
        &mut self,
        modules: &BytecodeGraph<'_>,
        name: &str,
        outside: u16,
    ) -> Result<Option<Value>, InterpError> {
        let environments = self.top().with_environments
            .get(usize::from(outside)..)
            .ok_or_else(|| InterpError::Internal("invalid object environment depth".into()))?
            .to_vec();
        let name_key = Value::string(name);
        for object in environments.into_iter().rev() {
            if !self.has_property_value(modules, &object, &name_key)? {
                continue;
            }
            let unscopables_key = Value::symbol(js_runtime::value::JsSymbol::unscopables());
            let unscopables =
                self.get_property_value(modules, &object, &unscopables_key, &object)?;
            if is_object_value(&unscopables) {
                let blocked =
                    self.get_property_value(modules, &unscopables, &name_key, &unscopables)?;
                if blocked.to_boolean() {
                    continue;
                }
            }
            return Ok(Some(object));
        }
        Ok(None)
    }

    /// Resolve an identifier CallExpression to its `thisValue` and function
    /// value. Kept outside the main dispatch loop so the temporary Reference
    /// record does not inflate every recursive VM `step` frame.
    pub(crate) fn resolve_name_for_call(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module: &BytecodeModule,
        name: String,
        fallback: Option<u16>,
        outside: u16,
    ) -> Result<(Value, Value), InterpError> {
        let Some(object) = self.with_binding_object(modules, &name, outside)? else {
            return Ok((
                Value::undefined(),
                self.static_name_value(modules, module, &name, false, fallback)?,
            ));
        };
        let strict = {
            let frame = self.frames.last().expect("active frame");
            func_ref(module, frame.func_index).is_strict || module.is_module
        };
        let function = self.get_binding_reference_value(
            modules,
            &BindingReference::Object {
                base: object.clone(),
                name,
                strict,
            },
        )?;
        Ok((object, function))
    }

    /// ResolveBinding for an identifier Reference whose base must survive RHS
    /// evaluation. The returned record deliberately retains the selected cell
    /// or object Environment Record instead of re-running name lookup later.
    pub(crate) fn resolve_binding_reference(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module: &BytecodeModule,
        name: &str,
        force_strict: bool,
        fallback: Option<u16>,
        outside: u16,
    ) -> Result<BindingReference, InterpError> {
        let strict = force_strict || {
            let frame = self.frames.last().expect("active frame");
            func_ref(module, frame.func_index).is_strict || module.is_module
        };
        if let Some(base) = self.with_binding_object(modules, name, outside)? {
            return Ok(BindingReference::Object {
                base,
                name: name.to_string(),
                strict,
            });
        }

        let (local, upvalue) = {
            // BindingReference 要把 cell 带出本帧（跨 RHS 求值存活），
            // Inline 局部必须先提升为 Shared 再克隆，否则提升后双方各持
            // 独立副本，RHS 期间闭包/eval 的写入对 put 不可见。
            let frame = self.frames.last_mut().expect("active frame");
            let function = func_ref(module, frame.func_index);
            (
                fallback.or_else(|| function.locals.get(name))
                    .map(|slot| frame.locals[slot as usize].ensure_shared()),
                function
                    .upvalue_names
                    .iter()
                    .position(|candidate| candidate == name)
                    .map(|index| frame.upvalues[index].clone()),
            )
        };
        if let Some(cell) = local {
            return Ok(BindingReference::Declarative { cell, strict });
        }
        if let Some(cell) = self.current_dynamic_binding_cell(name) {
            return Ok(BindingReference::Declarative { cell, strict });
        }
        if let Some(cell) = upvalue {
            return Ok(BindingReference::Declarative { cell, strict });
        }
        if let Some(cell) = self.outer_dynamic_binding_cell(name) {
            return Ok(BindingReference::Declarative { cell, strict });
        }
        let lexical = self
            .ctx
            .realm
            .borrow()
            .global_lexical
            .borrow()
            .get(name)
            .cloned();
        if let Some(cell) = lexical {
            return Ok(BindingReference::Declarative { cell, strict });
        }

        let global = Value::object(self.ctx.realm.borrow().global_object.clone());
        let key = Value::string(name);
        if self.has_property_value(modules, &global, &key)? {
            Ok(BindingReference::Object {
                base: global,
                name: name.to_string(),
                strict,
            })
        } else {
            Ok(BindingReference::Unresolvable {
                name: name.to_string(),
                strict,
            })
        }
    }

    pub(crate) fn get_binding_reference_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        reference: &BindingReference,
    ) -> Result<Value, InterpError> {
        match reference {
            BindingReference::Declarative { cell, .. } => cell.get().map_err(binding_error_value),
            BindingReference::Object { base, name, strict } => {
                let key = Value::string(name.as_str());
                if !self.has_property_value(modules, base, &key)? {
                    if *strict {
                        return Err(InterpError::Throw(crate::builtins::error_ctor(
                            &Value::undefined(),
                            &[Value::string(format!("{name} is not defined"))],
                            "ReferenceError",
                        )));
                    }
                    return Ok(Value::undefined());
                }
                self.get_property_value(modules, base, &key, base)
            }
            BindingReference::Unresolvable { name, .. } => {
                Err(InterpError::Throw(crate::builtins::error_ctor(
                    &Value::undefined(),
                    &[Value::string(format!("{name} is not defined"))],
                    "ReferenceError",
                )))
            }
        }
    }

    pub(crate) fn put_binding_reference_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        reference: BindingReference,
        value: Value,
    ) -> Result<(), InterpError> {
        match reference {
            BindingReference::Declarative { cell, strict } => cell
                .set_mutable_with_strict(value, strict)
                .map_err(binding_error_value),
            BindingReference::Object { base, name, strict } => {
                let key = Value::string(name.as_str());
                // SetMutableBinding step 2: HasProperty(bindingObject, N) runs
                // in BOTH strict and sloppy modes (it drives the object
                // environment's [[HasProperty]] trap). Strict mode additionally
                // throws a ReferenceError when the binding is absent.
                let found = self.has_property_value(modules, &base, &key)?;
                if !found && strict {
                    return Err(InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    )));
                }
                let wrote = self.set_property_value(modules, &base, &key, value, &base)?;
                if !wrote && strict {
                    return Err(InterpError::Throw(type_error(&format!(
                        "Cannot assign to read only property '{name}'"
                    ))));
                }
                Ok(())
            }
            BindingReference::Unresolvable { name, strict } => {
                if strict {
                    return Err(InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    )));
                }
                let global = Value::object(self.ctx.realm.borrow().global_object.clone());
                self.set_property_value(modules, &global, &Value::string(name), value, &global)?;
                Ok(())
            }
        }
    }

    /// Resolve a runtime-created declarative binding on the active lexical
    /// chain. Each frame owns its VariableEnvironment; captured records are
    /// ordered innermost first.
    pub(crate) fn dynamic_binding_cell(&self, name: &str) -> Option<js_runtime::value::Cell> {
        self.current_dynamic_binding_cell(name)
            .or_else(|| self.outer_dynamic_binding_cell(name))
    }

    /// Cached lookup of a GlobalEnvironmentRecord Declarative-sub-record
    /// binding. The name MUST come from the constant pool (an interned
    /// `JsString`, stable pointer identity) — the cache keys on that pointer.
    /// A binding's cell is stable per (realm, name) once created, so entries
    /// never invalidate; a miss just runs the record lookup and fills.
    pub(crate) fn global_lexical_cell_cached(
        &mut self,
        name: &js_runtime::value::JsString,
    ) -> Option<js_runtime::value::Cell> {
        let key = (self.realm_id, name.gc_addr());
        if let Some(cell) = self.global_cell_cache.get(&key) {
            return Some(cell.clone());
        }
        let cell = self
            .ctx
            .realm
            .borrow()
            .global_lexical
            .borrow()
            .get(name.as_str())
            .cloned();
        if let Some(cell) = &cell {
            self.global_cell_cache.insert(key, cell.clone());
        }
        cell
    }

    pub(crate) fn current_dynamic_binding_cell(&self, name: &str) -> Option<js_runtime::value::Cell> {
        let frame = self.frames.last()?;
        frame
            .dynamic_environment
            .as_ref()?
            .borrow()
            .get(name)
            .map(|binding| binding.cell.clone())
    }

    pub(crate) fn outer_dynamic_binding_cell(&self, name: &str) -> Option<js_runtime::value::Cell> {
        let frame = self.frames.last()?;
        frame
            .outer_dynamic_environments
            .iter()
            .find_map(|environment| {
                environment
                    .borrow()
                    .get(name)
                    .map(|binding| binding.cell.clone())
            })
    }

    pub(crate) fn delete_dynamic_binding(&self, name: &str) -> Option<bool> {
        let frame = self.frames.last()?;
        for environment in frame
            .dynamic_environment
            .as_ref()
            .into_iter()
            .chain(frame.outer_dynamic_environments.iter())
        {
            let deletable = environment
                .borrow()
                .get(name)
                .map(|binding| binding.deletable);
            if let Some(deletable) = deletable {
                if deletable {
                    environment.borrow_mut().remove(name);
                }
                return Some(deletable);
            }
        }
        None
    }

    pub(super) fn static_name_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        module: &BytecodeModule,
        name: &str,
        allow_missing: bool,
        fallback: Option<u16>,
    ) -> Result<Value, InterpError> {
        let frame = self.frames.last().expect("active frame");
        let function = func_ref(module, frame.func_index);
        if let Some(slot) = fallback.or_else(|| function.locals.get(name)) {
            return frame.locals[slot as usize]
                .get()
                .map_err(binding_error_value);
        }
        if let Some(cell) = self.current_dynamic_binding_cell(name) {
            return cell.get().map_err(binding_error_value);
        }
        if let Some(index) = function
            .upvalue_names
            .iter()
            .position(|candidate| candidate == name)
        {
            return frame.upvalues[index].get().map_err(binding_error_value);
        }
        if let Some(cell) = self.outer_dynamic_binding_cell(name) {
            return cell.get().map_err(binding_error_value);
        }
        // GlobalEnvironmentRecord.HasBinding: a top-level `let`/`const`/`class`
        // (global_lexical) shadows the intrinsics cache and the global object.
        let lexical_cell = self
            .ctx
            .realm
            .borrow()
            .global_lexical
            .borrow()
            .get(name)
            .cloned();
        if let Some(cell) = lexical_cell {
            return cell.get().map_err(binding_error_value);
        }
        self.global_object_value(modules, &Value::string(name), name, allow_missing)
    }

    pub(crate) fn set_static_name(
        &mut self,
        module: &BytecodeModule,
        name: &str,
        value: Value,
        force_strict: bool,
        fallback: Option<u16>,
    ) -> Result<(), InterpError> {
        let (local, upvalue, is_strict) = {
            let frame = self.frames.last().expect("active frame");
            let function = func_ref(module, frame.func_index);
            (
                fallback.or_else(|| function.locals.get(name)),
                function
                    .upvalue_names
                    .iter()
                    .position(|candidate| candidate == name),
                force_strict || function.is_strict,
            )
        };
        if let Some(slot) = local {
            return self.top().locals[slot as usize]
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        if let Some(cell) = self.current_dynamic_binding_cell(name) {
            return cell
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        if let Some(index) = upvalue {
            return self.top().upvalues[index]
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        if let Some(cell) = self.outer_dynamic_binding_cell(name) {
            return cell
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        // A top-level lexical binding (`global_lexical`) takes the assignment
        // through its cell: `let` accepts, `const` rejects (TypeError), TDZ
        // rejects (ReferenceError) — all via the cell's own rules. This is the
        // SetMutableBinding path for a global lexical reached through a dynamic
        // (`with`) name.
        let lexical_cell = self
            .ctx
            .realm
            .borrow()
            .global_lexical
            .borrow()
            .get(name)
            .cloned();
        if let Some(cell) = lexical_cell {
            return cell
                .set_mutable_with_strict(value, is_strict || module.is_module)
                .map_err(binding_error_value);
        }
        // A `var`/`function` global binding lives on the global object. A
        // dynamic (`with`-reached or compile-time-unresolved) name that matches
        // an existing global property assigns there in BOTH strict and sloppy
        // mode; only a truly undeclared name is a strict ReferenceError (sloppy
        // mode creates it as a legacy implicit global).
        let global = Value::object(self.ctx.realm.borrow().global_object.clone());
        let key = Value::string(name);
        if has_property(&global, &key) {
            // PutValue on an existing global property: [[Set]] respects the
            // property's attributes. A non-writable data property (the
            // restricted globals NaN/Infinity/undefined, or any frozen/non-
            // writable property) and an accessor with no setter reject the
            // write — strict mode throws TypeError, sloppy mode silently
            // no-ops (ECMA-262 6.2.6.2 PutValue).
            let wrote = set_property_checked(&global, &key, value);
            if !wrote && is_strict {
                let message = format!("Cannot assign to read only property '{name}'");
                return Err(InterpError::Throw(type_error(&message)));
            }
            return Ok(());
        }
        if is_strict {
            return Err(InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string(format!("{name} is not defined"))],
                "ReferenceError",
            )));
        }
        // Sloppy implicit-global creation: write the global OBJECT property
        // only (the intrinsics `globals` cache is reserved for realm built-ins).
        set_property(&global, &key, value);
        Ok(())
    }

    pub(crate) fn delete_static_name(&mut self, module: &BytecodeModule, name: &str) -> bool {
        let frame = self.frames.last().expect("active frame");
        let function = func_ref(module, frame.func_index);
        if function.locals.get(name).is_some()
            || function
                .upvalue_names
                .iter()
                .any(|candidate| candidate == name)
        {
            return false;
        }
        if let Some(deleted) = self.delete_dynamic_binding(name) {
            return deleted;
        }
        // A top-level `let`/`const`/`class` binding is non-configurable and
        // cannot be deleted.
        if self
            .ctx
            .realm
            .borrow()
            .global_lexical
            .borrow()
            .contains(name)
        {
            return false;
        }
        self.delete_global_object_binding(name)
    }

    /// Delete a binding from the Object Record of the global environment.
    /// The object property is authoritative; `realm.globals` is only a fast
    /// intrinsic lookup cache and must never make deletion of a
    /// non-configurable property (for example `NaN`) report success. Remove a
    /// cached value only after the actual `[[Delete]]` succeeds so subsequent
    /// identifier lookup cannot resurrect a configurable global.
    pub(crate) fn delete_global_object_binding(&mut self, name: &str) -> bool {
        let global = Value::object(self.ctx.realm.borrow().global_object.clone());
        let deleted = delete_property(&global, &Value::string(name));
        if deleted {
            self.ctx.realm.borrow_mut().globals.remove(name);
        }
        deleted
    }

    /// Call a JS `callee` with `args`/`this` and run it to completion
    /// synchronously (used by native builtins that take callbacks, e.g.
    /// `Array.map`). Runs a sub-dispatch loop until the callee's frame returns,
    /// then pops and returns its return value.
    pub(crate) fn call_value(
        &mut self,
        modules: &BytecodeGraph<'_>,
        callee: Value,
        args: Vec<Value>,
        this: Value,
    ) -> Result<Value, InterpError> {
        self.call_value_mode(modules, callee, args, this, false, None)
    }

    pub(crate) fn call_value_mode(
        &mut self,
        modules: &BytecodeGraph<'_>,
        callee: Value,
        args: Vec<Value>,
        this: Value,
        is_construct: bool,
        new_target: Option<Value>,
    ) -> Result<Value, InterpError> {
        let caller_realm = self.realm_id;
        let host_frame = self.frames.is_empty();
        if host_frame {
            // A PromiseJob callback may be a Script/eval function (code !=
            // NULL) whose bytecode lives in the code store, or a module-graph
            // function resolved via `module_index`. The host frame is
            // transient — `invoke` re-resolves the callee — but it must carry
            // the retained handle so any step it runs finds valid bytecode.
            let (graph_slot, code, retained, span, instance) = match callee.as_function() {
                Some(f) if !f.code.is_null() => {
                    let rc = self
                        .persistent
                        .borrow()
                        .resolve_code(f.code)
                        .ok_or_else(|| {
                            InterpError::Internal("host callback CodeId not registered".into())
                        })?;
                    let span = rc.main.span;
                    // Bytecode resolves by `CodeId` (Stored), so no graph slot is
                    // consulted — `None` is correct for both Script/eval callbacks
                    // and module functions whose instance mapping is gone.
                    (None, f.code, Some(rc), span, None)
                }
                Some(f) => {
                    // No CodeId → bytecode must come from the active graph, which
                    // needs a real slot. Propagate `None` when the instance is not
                    // in this graph (a stale callback whose mapping is gone); the
                    // span falls back to DUMMY and any later host-graph op errors
                    // rather than aliasing slot 0.
                    let graph_slot = f.module_instance.and_then(|id| self.slot_for(id));
                    let span = match graph_slot {
                        Some(slot) => match self.module_ptr(modules, slot) {
                            Some(p) => unsafe { &*p }.main.span,
                            None => js_syntax::Span::DUMMY,
                        },
                        None => js_syntax::Span::DUMMY,
                    };
                    let instance = f.module_instance;
                    (
                        graph_slot,
                        js_runtime::code::CodeId::NULL,
                        None,
                        span,
                        instance,
                    )
                }
                None => (
                    None,
                    js_runtime::code::CodeId::NULL,
                    None,
                    js_syntax::Span::DUMMY,
                    None,
                ),
            };
            let mut frame = CallFrame::for_module(graph_slot, 0, span);
            frame.realm_id = Some(self.realm_id);
            frame.module_instance = instance;
            if let Some(module) = retained {
                frame.set_stored_code(code, module);
            }
            self.push_frame(frame);
        }
        let target = self.frames.len();
        // `invoke` returns `Err` directly for a native throw, a non-callable
        // callee, the call-depth limit, or a missing module. Route it through
        // the same handler path as a step-time throw so an enclosing try/catch
        // catches it exactly once (no pending-error side channel).
        // call_value 是 native/迭代器协议的内部调用——无真实寄存器落点，
        // 结果经 scratch 栈顶层暂存（u16::MAX 哨兵 dst），尾部 pop。驱动
        // 循环中被调帧可能嵌套再入 call_value（如 await 的 species getter /
        // Promise 构造器），栈式分层使各层返回值互不覆写。
        self.scratch_stack.push(Value::undefined());
        let invoke_result = self.invoke(
            modules,
            callee,
            args,
            this,
            is_construct,
            new_target,
            u16::MAX,
        );
        self.activate_realm(caller_realm)?;
        if let Err(e) = invoke_result {
            if let Err(e) = self.handle_exception(modules, e, target) {
                self.scratch_stack.pop();
                if host_frame {
                    self.clear_frames();
                }
                return Err(e);
            }
        }
        // `invoke` may have pushed a frame (bytecode callee) or already pushed
        // a result (native/done-generator). Step until the frame unwinds.
        while self.frames.len() > target {
            match self.step(modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(_)) => break,
                Ok(Step::Suspend(_)) => unreachable!("nested module execution cannot suspend"),
                Err(e) => match self.handle_exception(modules, e, target) {
                    Ok(()) => {} // caught inside the callee
                    Err(e) => {
                        self.scratch_stack.pop();
                        if host_frame {
                            self.clear_frames();
                        }
                        return Err(e);
                    } // escaped the callee → propagate
                },
            }
        }
        // The callee's return value was delivered into the caller's
        // ret_dst register by complete_return.
        let value = self.scratch_stack.pop().unwrap_or_else(Value::undefined);
        if host_frame {
            self.pop_frame();
        }
        self.activate_realm(caller_realm)?;
        Ok(value)
    }

    /// Resolve GetSuperBase from the active method environment without reading
    /// `this`. SuperProperty evaluation reads actualThis before evaluating a
    /// computed key, then calls GetSuperBase after that expression; keeping
    /// these operations separate lets bytecode preserve that exact order.
    pub(crate) fn super_base_value(&self) -> Result<Value, InterpError> {
        let frame = self.frames.last().unwrap();
        let base = if let Some(home_object) = &frame.home_object {
            obj_as_object(home_object)
                .and_then(|object| object.borrow().proto.clone())
                .unwrap_or_else(Value::null)
        } else if let Some(superclass) = &frame.superclass {
            get_property(superclass, &Value::string("prototype"))
        } else {
            return Err(InterpError::Throw(type_error(
                "super property access has no superclass",
            )));
        };
        Ok(base)
    }

    /// §9.2.1.2 OrdinaryCallBindThis for sloppy (non-strict) non-arrow ordinary
    /// functions: a null/undefined `this` is replaced with the current realm's
    /// global object, a primitive is wrapped via ToObject, and an object is kept
    /// unchanged. Strict functions, arrows, native calls and `new` invocations
    /// each bind `this` through their own path and never reach here.
    pub(crate) fn ordinary_call_bind_this(&self, this: Value) -> Result<Value, InterpError> {
        match this.data() {
            ValueData::Null | ValueData::Undefined => {
                Ok(Value::object(self.ctx.realm.borrow().global_object.clone()))
            }
            ValueData::Object(_) | ValueData::Function(..) | ValueData::Generator(..) => Ok(this),
            _ => self.to_object(&this),
        }
    }

    /// Ordinary invocations from a native transfer and the interpreter use
    /// the same frame initialization and parameter binding rules.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_ordinary_frame(
        &mut self,
        callee: &Value,
        f: &JsFunction,
        module: &Rc<BytecodeModule>,
        this: Value,
        args: std::ops::Range<usize>,
        borrow_args: bool,
        dst: u16,
    ) -> Result<(), InterpError> {
        let index = f.id as usize;
        let func = func_ref(module, index);
        let caller = self.frames.last().unwrap();
        // Read the actual closure, lexical cells and receiver on every hit.
        let module_index = f.module_instance.and_then(|id| self.slot_for(id));
        let mut frame =
            CallFrame::with_upvalues(module_index, index, func.span, f.upvalues.clone());
        frame.module_instance = f.module_instance;
        frame.realm_id = Some(self.realm_id);
        frame.set_stored_code(f.code, module.clone());
        frame.ret_dst = dst;
        let staged = if borrow_args {
            Some(args)
        } else {
            frame.arguments = self.frame_buffers.arguments(self.frames.len());
            frame.arguments.extend_from_slice(&caller.registers[args]);
            None
        };
        let receiver = if !func.is_strict && !func.is_arrow {
            self.ordinary_call_bind_this(this)?
        } else {
            this
        };
        self.initialize_call_frame(&mut frame, func, callee, f, receiver, staged)?;
        self.push_frame(frame);
        Ok(())
    }

    /// A call into the same code store and realm can read arguments out of
    /// the caller directly, with no values kept by the call cache.
    fn interpret_ordinary(&mut self, modules: &BytecodeGraph<'_>, ins: js_bytecode::Instruction) -> Result<bool, InterpError> {
        let depth = self.frames.len();
        if depth >= MAX_FRAMES {
            return Ok(false);
        }
        let caller = self.frames.last().expect("active caller");
        let base = ins.b as usize;
        let method = ins.op == Opcode::CallMethod;
        let target = base + usize::from(method);
        let callee = caller.registers[target].clone();
        let Some(f) = callee.as_function() else { return Ok(false) };
        if !ordinary_target(caller, &f, self.realm_id)
            || (method && caller.registers[base].is_function())
        {
            return Ok(false);
        }
        let Some(module) = caller.share_code(f.code) else { return Ok(false) };
        let body = func_ref(&module, f.id as usize);
        if body.is_class_constructor || body.is_generator || body.is_async {
            return Ok(false);
        }
        if method {
            if let Some(done) = self.short_method(ins) {
                self.steps += done.steps;
                if self.dispatch_depth == 1 {
                    self.poll_countdown -= done.steps as u32;
                }
                drop(f);
                self.top().registers[ins.a as usize] = done.value;
                return Ok(true);
            }
        }
        let this = if method { caller.registers[base].clone() } else { Value::undefined() };
        let start = target + 1;
        // Non-simple parameters include the rest binding. Class constructors
        // (including implicit argument forwarding) are excluded above.
        let borrow = body.is_simple_params && body.arguments_object_slot.is_none();
        self.push_ordinary_frame(&callee, &f, &module, this, start..start + ins.c as usize, borrow, ins.a)?;
        drop(f);
        self.finish_tail_call(modules, depth);
        Ok(true)
    }

    /// Both dispatchers arrive with the call charged and PC advanced.
    /// Copy operands before running getters, native code or pushing a frame.
    pub(super) fn dispatch_call(
        &mut self,
        modules: &BytecodeGraph<'_>,
        ins: js_bytecode::Instruction,
    ) -> Result<(), InterpError> {
        if ins.op == Opcode::CallMethod && self.frames.last().is_some_and(|f| f.deferred_arguments.is_some())
            && self.forward_arguments(modules, ins)? {
            return Ok(());
        }
        use Opcode::*;
        #[cfg(any(feature = "jit", feature = "aot"))]
        let interpret = !self.native_budget();
        #[cfg(not(any(feature = "jit", feature = "aot")))]
        let interpret = true;
        if interpret && ins.op == New {
            let remaining = self.max_steps.saturating_sub(self.steps);
            if let Some(done) = self.inline_new(ins, remaining, false, |_, _, _| true) {
                self.steps += done.steps;
                if self.dispatch_depth == 1 {
                    self.poll_countdown -= done.cost;
                }
                self.top().registers[ins.a as usize] = done.result;
                return Ok(());
            }
        }
        if interpret && ins.op == Call && ins.c == 1 {
            if let Some(done) = self.recursive_call(ins) {
                done.commit(self, ins.a);
                return Ok(());
            }
        }
        if interpret && matches!(ins.op, Call | CallMethod) && self.interpret_ordinary(modules, ins)? {
            return Ok(());
        }
        let caller = self.frames.last().expect("active caller");
        let regs = &caller.registers;
        if ins.c == 1 && matches!(ins.op, Call | CallMethod) && self.frames.len() < MAX_FRAMES {
            let start = ins.b as usize + usize::from(ins.op == CallMethod);
            let value = regs[start].as_function().and_then(|f| {
                short_call::numeric_builtin(self, &f, &regs[start + 1..start + 2])
            });
            if let Some(value) = value {
                self.top().registers[ins.a as usize] = value;
                return Ok(());
            }
        }
        let (callee, args) = match ins.op {
            Call | New | CallDirectEval => {
                staging_args(regs, self.frame_buffers.arguments(self.frames.len()), ins.b, 1, ins.c)
            }
            CallMethod => staging_args(regs, self.frame_buffers.arguments(self.frames.len()), ins.b, 2, ins.c),
            CallWithArgumentList | NewWithArgumentList | CallDirectEvalWithArgumentList => (
                regs[ins.b as usize].clone(),
                argument_list_values(&regs[ins.c as usize])?,
            ),
            CallMethodWithArgumentList => (
                regs[ins.c as usize].clone(),
                argument_list_values(&regs[ins.d as usize])?,
            ),
            CallSuper | CallSuperWithArgumentList => {
                let base = ins.b as usize;
                let new_target = regs[base].clone();
                let superclass = regs[base + 1].clone();
                let args = if ins.op == CallSuperWithArgumentList {
                    argument_list_values(&regs[ins.c as usize])?
                } else if ins.c == u16::MAX {
                    caller.arguments.clone()
                } else {
                    regs[base + 2..base + 2 + ins.c as usize].to_vec()
                };
                return self.dispatch_new(modules, superclass, args, Some(new_target), ins.a);
            }
            _ => return Err(InterpError::Internal("invalid call PC".into())),
        };
        if matches!(ins.op, CallDirectEval | CallDirectEvalWithArgumentList)
            && self.is_current_realm_eval(&callee)
        {
            let site = caller.pc.saturating_sub(1) as u32;
            let input = args.into_iter().next().unwrap_or_else(Value::undefined);
            let result = self.eval_value(modules, input, true, Some(site))?;
            self.top().registers[ins.a as usize] = result;
            return Ok(());
        }
        if matches!(ins.op, New | NewWithArgumentList) {
            return self.dispatch_new(modules, callee, args, None, ins.a);
        }
        let this = if matches!(ins.op, CallMethod | CallMethodWithArgumentList) {
            let receiver = regs[ins.b as usize].clone();
            bind_static_initializer(&receiver, &callee);
            receiver
        } else {
            Value::undefined()
        };
        let depth = self.frames.len();
        self.invoke(modules, callee, args, this, false, None, ins.a)?;
        self.finish_tail_call(modules, depth);
        Ok(())
    }

    /// A strict caller with no pending handler or cleanup can transfer its
    /// return destination to the callee. Wait until argument evaluation and
    /// frame initialization have succeeded. A host call, an inlined call or
    /// a suspended async function may not have pushed a frame at all.
    #[inline]
    pub(super) fn finish_tail_call(&mut self, modules: &BytecodeGraph<'_>, depth: usize) {
        if self.frames.len() != depth + 1 {
            return;
        }
        let caller = &self.frames[depth - 1];
        if caller.func_index == 0 {
            return;
        }
        let Some(module) = Self::frame_module_ref(modules, caller) else {
            return;
        };
        let body = func_ref(module, caller.func_index);
        if !body.is_strict || body.is_generator || body.is_async || caller.is_construct
            || !matches!(caller.return_action, ReturnAction::Deliver)
            || !caller.disposable_scopes.is_empty() || caller.dispose_continuation.is_some()
            || caller.try_stack.iter().any(|entry| {
                matches!(entry, js_runtime::value::GeneratorTryState::Handler { .. })
            })
        {
            return;
        }
        let next = &self.frames[depth];
        if next.is_construct || next.generator.is_some() || next.async_promise.is_some()
            || !matches!(next.return_action, ReturnAction::Deliver)
        {
            return;
        }
        // Only follow forward jumps and result moves. This covers the join
        // points of conditional, optional, logical and comma expressions.
        let mut pc = caller.pc;
        let mut result = next.ret_dst;
        loop {
            let Some(ins) = body.code.get(pc) else { return };
            match ins.op {
                Opcode::Return if ins.a == result => break,
                Opcode::Mov if ins.b == result => {
                    result = ins.a;
                    pc += 1;
                }
                Opcode::Jump if ins.a as usize > pc => pc = ins.a as usize,
                _ => return,
            }
        }
        self.frames[depth].ret_dst = caller.ret_dst;
        self.frames.swap(depth, depth - 1);
        self.discard_frame();
    }

    /// BindThisValue follows successful construction, including when a
    /// repeated super() must throw before running any more field initializers.
    pub(super) fn finish_super_call(
        &mut self,
        modules: &BytecodeGraph<'_>,
        result: &Value,
    ) -> Result<(), InterpError> {
        if let Some(realm) = self.top().realm_id {
            self.activate_realm(realm)?;
        }
        let frame = self.top();
        // Initialize in place. Cloning an inline cell would leave this in TDZ.
        let this = frame.captured_this.as_ref().unwrap_or(&frame.this_binding);
        this.initialize(result.clone()).map_err(|_| {
            InterpError::Throw(crate::builtins::error_ctor(
                &Value::undefined(),
                &[Value::string("this binding is already initialized")],
                "ReferenceError",
            ))
        })?;
        frame.this = result.clone();
        if let Some(constructor) = frame.constructor.clone() {
            self.initialize_instance_elements(modules, &constructor, result)?;
        }
        Ok(())
    }

    /// Push a new frame for `callee` with the given `this` binding and args.
    /// `is_construct` marks a `new` invocation, which keeps the fresh object as
    /// the result unless the constructor explicitly returns an object.
    pub(crate) fn invoke(
        &mut self,
        modules: &BytecodeGraph<'_>,
        callee: Value,
        args: Vec<Value>,
        this: Value,
        is_construct: bool,
        new_target: Option<Value>,
        ret_dst: u16,
    ) -> Result<(), InterpError> {
        if let Some(proxy) = self.active_proxy(&callee)? {
            if !proxy.target.is_function() {
                return Err(InterpError::Throw(type_error(if is_construct {
                    "value is not a constructor"
                } else {
                    "value is not callable"
                })));
            }
            if is_construct {
                return Err(InterpError::Internal(
                    "Proxy construction bypassed construct_value".into(),
                ));
            }
            let trap = self.get_property_value(
                modules,
                &proxy.handler,
                &Value::string("apply"),
                &proxy.handler,
            )?;
            let result = if trap.is_nullish() {
                self.call_value(modules, proxy.target, args, this)?
            } else {
                if !trap.is_function() {
                    return Err(InterpError::Throw(type_error(
                        "Proxy apply trap is not callable",
                    )));
                }
                let arguments = make_array(args, self.array_prototype());
                self.call_value(
                    modules,
                    trap,
                    vec![proxy.target, this, arguments],
                    proxy.handler,
                )?
            };
            if ret_dst == u16::MAX {
                self.set_scratch(result);
            } else {
                let frame = self.top();
                let idx = ret_dst as usize;
                if idx < frame.registers.len() {
                    frame.registers[idx] = result;
                }
            }
            return Ok(());
        }
        // 借用而非 clone:`JsFunction` 的 derive(Clone) 是深拷贝(name String
        // + upvalues/dynamic_environments/with_environments 三个 Vec,~5 次
        // malloc),曾占调用路径 ~1.2% 画像。下方两条路径对 f 只有读访问
        // (native 经 `&function` 转发,bytecode 见其函数体),无需所有权。
        let f = match callee.as_function() {
            Some(f) => f,
            None => {
                return Err(InterpError::Throw(type_error(if is_construct {
                    "value is not a constructor"
                } else {
                    "value is not callable"
                })));
            }
        };
        if is_construct && !f.is_constructor {
            return Err(InterpError::Throw(type_error("value is not a constructor")));
        }
        if !is_construct && f.bound_target.is_some() {
            // A bound function calls its target with the target's own realm
            // and identity. Flatten consecutive wrappers without crossing a
            // Proxy, whose [[Call]] must still observe its apply trap.
            drop(f);
            let mut target = callee;
            let mut receiver = this;
            let mut args = args;
            loop {
                let Some(function) = target.as_function() else { break };
                let Some(inner) = function.bound_target.as_deref().cloned() else { break };
                if function.object.borrow().proxy().is_some() {
                    break;
                }
                if let Some(bound) = &function.bound_this {
                    receiver = (**bound).clone();
                }
                if !function.bound_args.is_empty() {
                    let mut combined = function.bound_args.clone();
                    combined.extend(args);
                    args = combined;
                }
                drop(function);
                target = inner;
            }
            return self.invoke(modules, target, args, receiver, false, None, ret_dst);
        }
        let callee_realm = f.object.borrow().function_realm().copied().unwrap_or(self.realm_id);
        self.activate_realm(callee_realm)?;
        let mut args = args;
        if !f.bound_args.is_empty() {
            let mut combined = f.bound_args.clone();
            combined.extend(args);
            args = combined;
        }
        let this = if is_construct {
            this
        } else {
            f.bound_this.as_deref().cloned().unwrap_or(this)
        };
        // Bound recursion depth: JS calls drive Rust recursion through
        // `step → invoke → call_value → step`, so this prevents a native
        // stack-overflow abort on deep or runaway recursion.
        if self.frames.len() >= MAX_FRAMES {
            return Err(InterpError::Internal("maximum call depth exceeded".into()));
        }
        // Native (builtin) function: run it and handle the result.
        if let Some(nid) = f.native {
            // native 可重入 interpreter(call_fallback → call_value_mode 的
            // `as_function_mut` 对 this/callee 做类上下文传播),运行时读借
            // 用必须先释放 —— 这里退回一次深拷贝(native 调用频次远低于
            // bytecode 调用,与改造前持平)。
            let owned = JsFunction::clone(&f);
            drop(f);
            return self.invoke_native_function(
                modules,
                nid,
                &owned,
                args,
                this,
                is_construct,
                new_target,
                callee_realm,
                ret_dst,
            );
        }
        self.invoke_bytecode_function(
            modules,
            callee.clone(),
            f,
            args,
            this,
            is_construct,
            new_target,
            callee_realm,
            ret_dst,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn invoke_native_function(
        &mut self,
        modules: &BytecodeGraph<'_>,
        native_id: u16,
        function: &JsFunction,
        args: Vec<Value>,
        this: Value,
        is_construct: bool,
        new_target: Option<Value>,
        callee_realm: js_runtime::code::RealmId,
        ret_dst: u16,
    ) -> Result<(), InterpError> {
        // native 执行期间(含其 Rust 局部/Vec 持值跨 JS 回调)禁止自动 GC:
        // 那些值不在精确根也不在栈上,见 heap::NATIVE_DEPTH 文档。
        let _native_scope = js_runtime::gc::heap::NativeScope::enter();
        let caller_realm = self
            .frames
            .last()
            .and_then(|frame| frame.realm_id)
            .unwrap_or(callee_realm);
        // A native call made from `finally` must not erase the stack of an
        // exception already propagating through that finally block. Give the
        // native invocation a clean trace, then restore the prior one only
        // when the native call completes normally.
        let prior_trace = std::mem::take(&mut self.error_trace);
        // SAFETY: a native call never mutates `self.natives` (the table is
        // fixed after construction), so a `*const` borrow is stable for the
        // call's duration even though `self` is borrowed mutably inside it.
        let native_ptr: *const dyn NativeFn = self.natives[native_id as usize].as_ref();
        self.native_ret_dst.push(ret_dst);
        let result = unsafe {
            (&*native_ptr).call(
                self,
                modules,
                this,
                &function,
                args,
                is_construct,
                new_target,
            )
        };

        // Resumed generators inherit this destination. Pop it even if
        // activation, checkout, or generator execution throws.
        let outcome = (|| {
            self.activate_realm(caller_realm)?;
            match result {
                Ok(NativeResult::Value(value)) => {
                    self.error_trace = prior_trace;
                    if ret_dst == u16::MAX {
                        self.set_scratch(value);
                    } else {
                        let frame = self.top();
                        let idx = ret_dst as usize;
                        if idx < frame.registers.len() {
                            frame.registers[idx] = value;
                        }
                    }
                }
                Ok(NativeResult::ResumeGenerator(generator, kind, argument)) => {
                    self.error_trace = prior_trace;
                    // A native re-entry (Function.prototype.call / apply, Reflect,
                    // IteratorClose, ...) cannot rely on the outer bytecode loop
                    // to advance the resumed frame — drive it HERE to its next
                    // suspension or completion; the iter result lands on the
                    // caller's stack as this call's value.
                    let target_depth = self.frames.len();
                    self.checkout_generator(generator, kind, argument)?;
                    while self.frames.len() > target_depth {
                        match self.step(modules) {
                            Ok(Step::More) => {}
                            Ok(Step::Done(_)) | Ok(Step::Suspend(_)) => break,
                            Err(error) => self.handle_exception(modules, error, target_depth)?,
                        }
                    }
                }
                Ok(NativeResult::ResumeAsyncGenerator(generator, kind, argument, promise)) => {
                    self.error_trace = prior_trace;
                    // `.next()` 立即返回 pending promise（体由请求队列/reaction
                    // 异步推进）；交付到本次调用的 ret_dst。
                    self.deliver_caller_value(ret_dst, Value::object(promise.clone()));
                    self.checkout_generator(generator, kind, argument.clone())?;
                    self.top().async_generator_promise = Some(promise);
                    if kind == GeneratorResumeKind::Return {
                        self.suspend_async_generator_return_request(modules, argument)?;
                    }
                }
                Err(error) => return Err(error),
            }
            Ok(())
        })();
        self.native_ret_dst.pop();
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn invoke_bytecode_function(
        &mut self,
        modules: &BytecodeGraph<'_>,
        callee: Value,
        f: js_runtime::gc::GcRef<'_, JsFunction>,
        args: Vec<Value>,
        this: Value,
        is_construct: bool,
        new_target: Option<Value>,
        callee_realm: js_runtime::code::RealmId,
        ret_dst: u16,
    ) -> Result<(), InterpError> {
        // Resolve the callee's Module Record identity to the active graph's
        // slot, propagating `None`: a Script/eval function (no Module Record),
        // or a module function whose instance was created by a prior
        // `run_module` whose mapping is gone, has no slot in the active graph.
        // Such callees resolve bytecode by `CodeId` and run on captured cells;
        // the few operations that DO need an active host graph check for `None`
        // and report a clear error rather than aliasing another graph's slot 0.
        let module_index = f.module_instance.and_then(|id| self.slot_for(id));
        // Script/eval functions resolve their bytecode by `CodeId` from the
        // engine code store (so a helper declared in one execution stays
        // callable in the next); module-graph functions (code == NULL) resolve
        // via `module_index` against the active graph. The retained `Rc` keeps
        // the bytecode alive for the callee frame's lifetime; borrowing it
        // here (no `Rc::as_ptr`) is sound because `callee_retained` outlives
        // every use of `module` below.
        let mut callee_retained: Option<Rc<BytecodeModule>> = None;
        if !f.code.is_null() {
            callee_retained = Some(
                match self
                    .frames
                    .last()
                    .and_then(|frame| frame.share_code(f.code))
                {
                    Some(module) => module,
                    None => self.resolve_frame_code(f.code)?,
                },
            );
        }
        let module: &BytecodeModule = match &callee_retained {
            Some(rc) => &**rc,
            None => {
                // No CodeId → resolve bytecode from the active graph, which
                // needs a real slot. `None` means the callee's instance is not
                // in this graph (and its `code` would otherwise be non-null) —
                // an internal invariant violation, never slot 0.
                let Some(slot) = module_index else {
                    return Err(InterpError::Internal(
                        "module-graph function has no active graph slot to resolve bytecode".into(),
                    ));
                };
                let Some(module_ptr) = self.module_ptr(modules, slot) else {
                    return Err(InterpError::Internal(format!(
                        "function refers to missing bytecode module {slot}"
                    )));
                };
                // SAFETY: graph modules outlive this dispatch call.
                unsafe { &*module_ptr }
            }
        };
        let id = f.id as usize;
        let func = func_ref(module, id);
        // §9.2.1 [[Call]] step 1: a class constructor invoked without `new`
        // throws TypeError before any parameter or body logic runs (so a stray
        // `Derived()` never reaches `super()` / instance initialization).
        if func.is_class_constructor && !is_construct {
            return Err(InterpError::Throw(type_error(
                "class constructor cannot be invoked without 'new'",
            )));
        }
        // §9.2.1.2 OrdinaryCallBindThis: a sloppy (non-strict) non-arrow
        // ordinary function wraps a null/undefined `this` to the realm's global
        // object and a primitive via ToObject. Strict functions and arrows keep
        // their own `this`; native calls returned above; `new` binds the fresh
        // object. Applied before the generator state / frame is created so both
        // paths observe the bound value (and so a sloppy `function*` also binds
        // the global object).
        let this = if !is_construct && !func.is_strict && !func.is_arrow {
            self.ordinary_call_bind_this(this)?
        } else {
            this
        };
        // Calling a `function*` creates a generator object (it does not run).
        if func.is_generator && !is_construct {
            let prologue_end = func.prologue_end;
            if prologue_end == 0 {
                // Simple parameters: nothing to run before the first `.next()`.
                let state = self.make_generator_state(
                    module,
                    module_index,
                    id,
                    &f,
                    callee.clone(),
                    args,
                    this,
                )?;
                let object = self.generator_instance_object(
                    &f.object,
                    f.generator_default_proto.as_ref(),
                    func.is_async,
                );
                self.deliver_caller_value(
                    ret_dst,
                    Value::generator_with_object(Gc::new(state), object),
                );
                return Ok(());
            }
            // Non-simple parameters (destructuring / defaults / rest): run the
            // parameter prologue synchronously so a parameter-initialization
            // abrupt completion (e.g. `f(null)` where `f` destructures an
            // array) throws at the call site rather than being deferred to the
            // first `.next()`. The body itself stays lazy from `prologue_end`.
            let state = self.make_generator_state(
                module,
                module_index,
                id,
                &f,
                callee.clone(),
                args,
                this,
            )?;
            let gen = Gc::new(state);
            self.checkout_generator(gen.clone(), GeneratorResumeKind::Next, Value::undefined())?;
            let target = self.frames.len();
            let end = prologue_end as usize;
            // prologue 帧执行期间不得持有对函数 GC box 的运行时借用(默认
            // 值表达式可经类上下文传播路径 `as_function_mut` 同一函数):
            // 先快照 generator 对象构造所需句柄,再显式释放。
            let f_object = f.object.clone();
            let f_default_proto = f.generator_default_proto.clone();
            drop(f);
            while self.frames.len() >= target {
                if self.frames.len() == target && self.top().pc >= end {
                    break;
                }
                match self.step(modules) {
                    Ok(Step::More) => {}
                    Ok(Step::Done(_) | Step::Suspend(_)) => break,
                    Err(e) => {
                        // The prologue threw. The frame carries the generator
                        // owner, so handle_exception runs any prologue finally
                        // (e.g. array-pattern IterClose), marks the generator
                        // done, and unwinds past it to the caller
                        // (stop_depth = target - 1), propagating the abrupt
                        // completion to the call site. It returns Err once the
                        // generator frame is gone.
                        if let Err(e) = self.handle_exception(modules, e, target - 1) {
                            return Err(e);
                        }
                    }
                }
            }
            // Prologue completed normally: checkin the frame as a suspended-
            // start state with `pc = prologue_end` (body entry). The generator
            // object is allocated only NOW: FunctionDeclarationInstantiation
            // (including default initializers that mutate `f.prototype`) must
            // finish before GetPrototypeFromConstructor observes that value.
            if self.frames.len() >= target {
                self.checkin_generator_start(gen.clone(), end);
                let generator_object = self.generator_instance_object(
                    &f_object,
                    f_default_proto.as_ref(),
                    func.is_async,
                );
                self.deliver_caller_value(
                    ret_dst,
                    Value::generator_with_object(gen, generator_object),
                );
            }
            return Ok(());
        }
        let mut nf = CallFrame::with_upvalues(module_index, id, func.span, f.upvalues.clone());
        nf.realm_id = Some(callee_realm);
        nf.module_instance = f.module_instance;
        if let Some(rc) = &callee_retained {
            nf.set_stored_code(f.code, rc.clone());
        }
        nf.arguments = args;
        nf.ret_dst = ret_dst;
        nf.is_construct = is_construct;
        nf.new_target = new_target;
        self.initialize_call_frame(&mut nf, func, &callee, &f, this, None)?;
        #[cfg(any(feature = "jit", feature = "aot"))]
        {
            nf.native_action = self.native_action(&nf);
        }
        let initialize = is_construct && func.is_class_constructor && f.superclass.is_none();
        self.push_frame(nf);
        if initialize {
            drop(f);
            let instance = self.top().this.clone();
            self.initialize_instance_elements(modules, &callee, &instance)?;
        }
        Ok(())
    }

    /// Shared by generic calls and native cache hits. Only the latter may
    /// use staging registers directly, after ruling out uses of the original
    /// argument vector. Nothing here retains a slice into the caller.
    pub(super) fn initialize_call_frame(
        &mut self,
        nf: &mut CallFrame,
        func: &BytecodeFunction,
        callee: &Value,
        f: &JsFunction,
        this: Value,
        staged: Option<std::ops::Range<usize>>,
    ) -> Result<(), InterpError> {
        self.frame_buffers.restore(self.frames.len(), nf);
        let args = match staged {
            Some(range) => &self.frames.last().expect("staged caller").registers[range],
            None => nf.arguments.as_slice(),
        };
        fill_locals(&mut nf.locals, func, args);
        // 阶段 10：寄存器文件按 register_count 精确分配，入口填 undefined
        //（GC 扫描安全 + verify 的索引上界成立）。
        nf.registers
            .resize(func.register_count as usize, Value::undefined());
        initialize_function_name_binding(func, callee, &nf.locals)?;
        nf.outer_dynamic_environments.extend_from_slice(&f.dynamic_environments);
        nf.with_environments.extend_from_slice(&f.with_environments);
        if func.is_async {
            nf.async_promise = Some(crate::builtins::promise_pending(self));
        }
        if f.this_cell.is_some() {
            nf.captured_this = f.this_cell.clone();
        } else {
            nf.this = this.clone();
            // Inline 形态：普通调用的 this 绑定极少被捕获（箭头函数捕获
            // 时 class_ops::function_value 的捕获点负责 ensure_shared）。
            nf.this_binding = if nf.is_construct && f.superclass.is_some() {
                js_runtime::value::Cell::inline_uninitialized(true)
            } else {
                js_runtime::value::Cell::inline_mutable(this)
            };
        }
        nf.constructor = if nf.is_construct {
            Some(callee.clone())
        } else if func.is_arrow {
            f.lexical_constructor.as_deref().cloned()
        } else {
            None
        };
        if func.is_arrow {
            nf.new_target = f.lexical_new_target.as_deref().cloned();
        }
        nf.superclass = f.superclass.as_deref().cloned();
        nf.home_object = f.home_object.as_deref().cloned();
        nf.reject_eval_arguments = f.reject_eval_arguments
            || matches!(
                func.name.as_str(),
                "<class-instance-initializer>" | "<class-static-initializer>"
            );
        // 空 HashMap 的 clone 零分配;仅品牌类函数(罕见)付一次真拷贝。
        if !f.private_brands.is_empty() {
            nf.private_brands = f.private_brands.clone();
        }
        // frame 侧懒化:None 直到有类字段 key 的函数被调用;Rc 引用计数
        // 传递(与函数对象共享同一 Vec,class 后续 push 仍可见)。
        nf.class_field_keys = Some(f.class_field_keys.clone());
        // Non-arrow functions get an Arguments exotic object bound to the
        // `arguments` local slot. Arrows resolve `arguments` lexically.
        if !func.is_arrow && func.arguments_object_slot.is_some() {
            if nf.stored_module().is_some_and(|m| Forward::plan(m, func).is_some()) {
                nf.deferred_arguments = Some(callee.clone());
            } else {
                self.install_arguments_object(func, callee, &nf.arguments, &mut nf.locals);
            }
        }
        Ok(())
    }

    /// Build the Arguments exotic object for a non-arrow function call and
    /// install it into the `arguments` local slot (declared by the bytecode
    /// compiler for every non-arrow function). Returns without doing anything
    /// when the function has no `arguments` local (e.g. it is captured as an
    /// upvalue, or the function is an arrow — arrows never reach here).
    ///
    /// Mapped (`!is_strict && is_simple_params`): the numeric indices
    /// `[0, param_count)` share their `Cell` with the corresponding formal
    /// parameter local, so writes to `arguments[i]` and the parameter stay in
    /// sync. Unmapped: arguments are copied as ordinary own data properties.
    pub(crate) fn install_arguments_object(
        &self,
        func: &BytecodeFunction,
        callee: &Value,
        args: &[Value],
        locals: &mut [js_runtime::value::Cell],
    ) {
        // Use the compiler-recorded slot for the implicit Arguments object
        // rather than re-resolving `"arguments"` by name: a function whose
        // PARAMETER is literally named `arguments` has `arguments_object_slot
        // == None` (the identifier binds to the parameter, ES5 S13_A15), and
        // resolving by name would clobber that parameter with the exotic
        // object.
        let Some(slot) = func.arguments_object_slot else {
            return;
        };
        let slot = slot as usize;
        if slot >= locals.len() {
            return;
        }
        let mapped = !func.is_strict && func.is_simple_params;
        // ECMA-262 §10.4.4: arguments exotic objects inherit from
        // `%ObjectPrototype%`, NOT `%ArrayPrototype%`. `@@iterator` is installed
        // as an own symbol property on BOTH mapped and unmapped arguments,
        // valued at `%Array.prototype.values%` (§10.4.4.7/§10.4.4.8 step 7).
        let proto = self
            .ctx
            .realm
            .borrow()
            .object_proto
            .as_ref()
            .map(|handle| Value::object(handle.clone()));
        let object = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.proto = proto;
            data.class = "Arguments";
            let param_count = func.locals.param_count as usize;
            // Which parameter indices are mapped. CreateMappedArgumentsObject
            // walks the formals backwards and skips a name already mapped, so a
            // duplicate parameter name maps only its last occurrence; indices
            // are mapped only while `i < argCount` (fewer args than formals →
            // the trailing formal indices are NOT mapped) and only for
            // identifier params.
            let mapped_cells = if mapped {
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
                let mut cells: Vec<Option<js_runtime::value::Cell>> =
                    vec![None; param_count.min(args.len())];
                for i in (0..param_count.min(args.len())).rev() {
                    let name = func
                        .locals
                        .param_names
                        .get(i)
                        .map(String::as_str)
                        .unwrap_or_default();
                    if name.is_empty() || !seen.insert(name) {
                        continue;
                    }
                    // mapped arguments 的参数槽与形参共享同一 cell；该
                    // 引用随 ArgumentsData 离开帧，Inline 参数必须先提升。
                    cells[i] = Some(locals[i].ensure_shared());
                }
                cells
            } else {
                Vec::new()
            };
            // Install every argument as a real data property so enumeration
            // (Object.keys / spread / for-in) sees them. For mapped indices the
            // get/set exotic path still consults the shared cell first, keeping
            // the live parameter binding authoritative.
            let indexed_attr = js_runtime::object::Attribute {
                writable: true,
                enumerable: true,
                configurable: true,
            };
            for (i, value) in args.iter().enumerate() {
                data.insert_string_property(
                    i.to_string(),
                    js_runtime::object::PropertyDescriptor::Data {
                        value: value.clone(),
                        attr: indexed_attr,
                    },
                );
            }
            // `length` is `{ writable:true, enumerable:false, configurable:true }`
            // for both mapped and unmapped arguments (§10.4.4.6 / §10.4.4.7).
            data.insert_string_property(
                "length".to_string(),
                js_runtime::object::PropertyDescriptor::Data {
                    value: Value::integer(args.len() as i32),
                    attr: js_runtime::object::Attribute {
                        writable: true,
                        enumerable: false,
                        configurable: true,
                    },
                },
            );
            // Both mapped and unmapped arguments install `@@iterator` =
            // `%Array.prototype.values%` (§10.4.4.7 step 7 / §10.4.4.8 step 7).
            // Use the STABLE intrinsic captured at realm bootstrap, so a user
            // overwrite of `Array.prototype[Symbol.iterator]` does not change
            // what freshly-created arguments objects expose.
            let realm = self.ctx.realm.borrow();
            if let Some(iter_fn) = realm.array_iterator_fn.clone() {
                let sym = js_runtime::value::JsSymbol::iterator();
                data.insert_symbol_property(
                    sym.id,
                    js_runtime::object::PropertyDescriptor::Data {
                        value: iter_fn,
                        attr: js_runtime::object::Attribute {
                            writable: true,
                            enumerable: false,
                            configurable: true,
                        },
                    },
                );
            }
            // The shared `%ThrowTypeError%` accessor function, present only for
            // unmapped arguments (installed as the getter AND setter of the
            // own `callee` / `caller` accessors).
            let thrower = if mapped {
                // Sloppy mapped arguments: `callee` is a real data property
                // holding the invoked function, `{writable:true,
                // enumerable:FALSE, configurable:true}` (§10.4.4.7 step 18).
                data.insert_string_property(
                    "callee".to_string(),
                    js_runtime::object::PropertyDescriptor::Data {
                        value: callee.clone(),
                        attr: js_runtime::object::Attribute {
                            writable: true,
                            enumerable: false,
                            configurable: true,
                        },
                    },
                );
                None
            } else {
                // `%ThrowTypeError%` is the realm singleton (minted once at
                // bootstrap), so every unmapped arguments object shares the
                // SAME getter/setter function.
                let thrower = realm
                    .throw_type_error
                    .clone()
                    .expect("realm %ThrowTypeError% not initialized");
                // Unmapped arguments (strict OR non-simple params): `callee` is
                // an own accessor property whose getter AND setter are the
                // shared `%ThrowTypeError%` function — any read or write throws
                // TypeError (§10.4.4.6 / OrdinaryCallBindArguments step 7).
                // `%ThrowTypeError%` is a non-constructable function; the
                // descriptor is { [[Get]]: thrower, [[Set]]: thrower,
                //   [[Enumerable]]: false, [[Configurable]]: false }. `caller`
                // is NOT an own property (§10.4.4.6 defines only `callee`).
                let thrower_attr = js_runtime::object::Attribute {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                };
                let thrower_accessor = js_runtime::object::PropertyDescriptor::Accessor {
                    get: Some(thrower.clone()),
                    set: Some(thrower.clone()),
                    attr: thrower_attr,
                };
                data.insert_string_property("callee".to_string(), thrower_accessor);
                Some(thrower)
            };
            data.set_arguments(Some(Rc::new(js_runtime::object::ArgumentsData {
                parameter_cells: mapped_cells,
                length: args.len(),
                mapped,
                callee: callee.clone(),
                strict: func.is_strict,
                thrower,
                deleted: vec![false; if mapped { param_count } else { 0 }],
            })));
        }
        // The slot is a `Var` initialised to undefined by build_locals; use
        // set_mutable (InitializeBinding-or-assign for an already-initialised
        // mutable binding) to publish the arguments object.
        let _ = locals[slot].set_mutable(Value::object(object));
    }

}



/// Pop `n` args and the callee from the current frame's operand stack.
/// 阶段 10：从调用者帧的连续寄存器 staging 区取参数。
/// `base` 是 Call/CallMethod 的 b 槽；`skip` 是 callee 前的槽位数
/// （Call=1 [callee,args]、CallMethod=2 [this,callee,args]）。
/// 返回 (callee, args)——args 从寄存器区克隆（零反转；完全零分配的
/// `&[Value]` 借用形态是 M3 优化点）。
fn staging_args(
    regs: &[Value],
    mut args: Vec<Value>,
    base: u16,
    skip: usize,
    argc: u16,
) -> (Value, Vec<Value>) {
    let start = base as usize + skip;
    let callee = regs[start - 1].clone();
    debug_assert!(args.is_empty());
    args.extend_from_slice(&regs[start..start + argc as usize]);
    (callee, args)
}

pub(crate) fn argument_list_values(arguments: &Value) -> Result<Vec<Value>, InterpError> {
    let object = obj_as_object(arguments)
        .ok_or_else(|| InterpError::Internal("dynamic argument list is not an Array".into()))?;
    let length = match get_property(arguments, &Value::string("length")).data() {
        ValueData::Integer(value) => *value as usize,
        ValueData::Number(value) => *value as usize,
        _ => 0,
    };
    let _ = object;
    Ok((0..length)
        .map(|index| get_property(arguments, &Value::string(index.to_string())))
        .collect())
}

// Only compiler-generated static initialization runs with the class's
// environment. An inherited or borrowed method keeps its lexical brands,
// including when two evaluations of the same class use the same function id.
fn bind_static_initializer(receiver: &Value, callee: &Value) {
    if !receiver.is_function() || !callee.as_function().is_some_and(|f| {
        matches!(f.name.as_str(), "<class-static-initializer>" | "<class-static-block>")
    }) {
        return;
    }
    let Some((brands, keys, superclass)) = receiver.as_function().map(|r| {
        (r.private_brands.clone(), r.class_field_keys.clone(), r.superclass.clone())
    }) else { return };
    if let Some(mut target) = callee.as_function_mut() {
        target.private_brands.extend(brands);
        target.class_field_keys = keys;
        target.superclass = superclass;
        target.home_object = Some(Box::new(receiver.clone()));
    }
}

/// Stamp every intrinsic callable reachable from a freshly bootstrapped realm
/// with that realm's `[[Realm]]`. The traversal follows descriptor values and
/// prototypes with cycle detection; it never overwrites an existing identity,
/// so a foreign function later assigned into this realm keeps its origin.
pub(crate) fn stamp_realm_callables(realm: &js_runtime::realm::Realm, realm_id: js_runtime::code::RealmId) {
    let mut seen = std::collections::HashSet::new();
    for value in realm.globals.values() {
        stamp_value_callables(value, realm_id, &mut seen);
    }
    stamp_value_callables(
        &Value::object(realm.global_object.clone()),
        realm_id,
        &mut seen,
    );
}

pub(crate) fn stamp_value_callables(
    value: &Value,
    realm_id: js_runtime::code::RealmId,
    seen: &mut std::collections::HashSet<usize>,
) {
    let object = match value.data() {
        ValueData::Function(f) => {
            let object = unsafe { f.as_immutable() }.object.clone();
            let unstamped = object.borrow().function_realm().is_none();
            if unstamped {
                object.borrow_mut().set_function_realm(Some(realm_id));
            }
            object
        }
        ValueData::Object(object) => object.clone(),
        ValueData::Generator(g) => unsafe { g.as_immutable() }.object.clone(),
        _ => return,
    };
    let identity = object.addr();
    if !seen.insert(identity) {
        return;
    }
    let children = {
        let data = object.borrow();
        let mut children = Vec::new();
        if let Some(prototype) = data.proto.clone() {
            children.push(prototype);
        }
        for descriptor in data
            .properties
            .values()
            .chain(data.symbol_properties.values())
        {
            match descriptor {
                PropertyDescriptor::Data { value, .. } => children.push(value.clone()),
                PropertyDescriptor::Accessor { get, set, .. } => {
                    children.extend(get.iter().cloned());
                    children.extend(set.iter().cloned());
                }
            }
        }
        children
    };
    for child in children {
        stamp_value_callables(&child, realm_id, seen);
    }
}

pub(crate) fn func_ref<'a>(module: &'a BytecodeModule, index: usize) -> &'a BytecodeFunction {
    if index == 0 {
        &module.main
    } else {
        &module.functions[index - 1]
    }
}

pub(crate) fn runtime_frame(module: &BytecodeModule, frame: &CallFrame) -> RuntimeFrame {
    // The dispatch loop no longer writes `frame.span` per instruction; the
    // span of the LAST EXECUTED instruction is recovered lazily here (the pc
    // has already advanced past it) for error/diagnostic rendering.
    let function = func_ref(module, frame.func_index);
    RuntimeFrame {
        function: function.name.clone(),
        span: function.source_span(frame.pc.saturating_sub(1)),
        source: module.source.clone(),
    }
}

/// Build a fresh local-cell vector for `func`, honoring per-slot
/// [`BindingKind`]:
///
/// - `Var`/synthesized slots → inline mutable cell (hoisted, may be read
///   before their declarator runs).
/// - `Parameter` → inline mutable cell with the argument value, or
///   `undefined` when fewer arguments were supplied than the slot position.
/// - `Let` → inline TDZ cell until `InitLocal`.
/// - `Const` → inline TDZ cell, then immutable.
///
/// 阶段 2b：全部 slot 以 `Inline` 形态物化（零 GC 分配）。slot 一旦被
/// 闭包捕获 / mapped arguments / BindingReference / direct eval 引用而
/// 离开本帧，捕获点负责 `ensure_shared` 提升。
///
/// The top-level `<main>` function has no `kinds` metadata (its slots come
/// from the generic `CallFrame::for_module` path), so callers that need the
/// legacy all-mutable behavior pass an empty kinds slice.
pub(crate) fn build_locals(func: &BytecodeFunction, args: &[Value]) -> Vec<js_runtime::value::Cell> {
    let mut locals = Vec::new();
    fill_locals(&mut locals, func, args);
    locals
}

fn fill_locals(locals: &mut Vec<js_runtime::value::Cell>, func: &BytecodeFunction, args: &[Value]) {
    use js_runtime::value::Cell;
    let kinds = func.locals.kinds();
    // 单趟构造（原实现先全量 undefined 再覆写 = 两趟 + 首趟全部丢弃）。
    // kinds 短于 slot_count 的尾部（scratch 槽无 kind）按 Var 语义补齐。
    let slot_count = func.locals.slot_count() as usize;
    debug_assert!(locals.is_empty());
    locals.reserve(slot_count);
    for (slot, kind) in kinds.iter().enumerate() {
        if slot >= slot_count {
            break;
        }
        locals.push(match kind {
            BindingKind::Var => Cell::inline_mutable(Value::undefined()),
            BindingKind::Parameter => {
                let arg = args.get(slot).cloned().unwrap_or_else(Value::undefined);
                Cell::inline_mutable(arg)
            }
            BindingKind::Let => Cell::inline_uninitialized(true),
            BindingKind::Const => Cell::inline_uninitialized(false),
            BindingKind::FunctionName => Cell::inline_uninitialized_immutable(false),
        });
    }
    for _ in locals.len()..slot_count {
        locals.push(Cell::inline_mutable(Value::undefined()));
    }
}

pub(crate) fn binding_error_value(error: js_runtime::value::BindingError) -> InterpError {
    let value = match error {
        js_runtime::value::BindingError::Uninitialized => crate::builtins::error_ctor(
            &Value::undefined(),
            &[Value::string("cannot access binding before initialization")],
            "ReferenceError",
        ),
        js_runtime::value::BindingError::Immutable => type_error("assignment to immutable binding"),
        js_runtime::value::BindingError::Throw(value) => value,
    };
    InterpError::Throw(value)
}
