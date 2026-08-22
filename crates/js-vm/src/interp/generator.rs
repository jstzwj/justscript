//! 生成器域：suspend/resume/yield* 状态机、async-generator 请求路由、显式资源管理（using/await using）的挂起续体（阶段 3 从原 interp.rs 机械搬出）



use super::*;



impl Interpreter {

    /// 解析帧 `code[pc + delta]` 的 a/b 槽（resume 值注入/读取与
    /// step_yield_star 的 iterable 读取协议）。
    pub(crate) fn frame_slot_a(
        modules: &BytecodeGraph<'_>,
        frame: &CallFrame,
        delta: isize,
    ) -> u16 {
        Self::frame_slot(modules, frame, delta, 0)
    }

    #[allow(dead_code)]
    pub(crate) fn frame_slot_b(
        modules: &BytecodeGraph<'_>,
        frame: &CallFrame,
        delta: isize,
    ) -> u16 {
        Self::frame_slot(modules, frame, delta, 1)
    }

    fn frame_slot(
        modules: &BytecodeGraph<'_>,
        frame: &CallFrame,
        delta: isize,
        slot: usize,
    ) -> u16 {
        let target = frame.pc as isize + delta;
        if target < 0 {
            return 0;
        }
        let read = |module: &BytecodeModule| {
            func_ref(module, frame.func_index)
                .code
                .get(target as usize)
                .map(|ins| match slot {
                    0 => ins.a,
                    _ => ins.b,
                })
        };
        match Self::frame_module_ref(modules, frame) {
            Some(module) => read(module).unwrap_or(0),
            None => frame
                .stored_module()
                .and_then(|m| read(m))
                .unwrap_or(0),
        }
    }

    /// ECMA-262 9.1.4.3 AddDisposableResource. Records the value on top of the
    /// stack as a disposable resource in the innermost
    /// [`DisposableScope`](js_runtime::value::DisposableScope), reading its
    /// dispose method via GetDisposeMethod.
    ///
    /// - `using x = null/undefined` (sync): records nothing — the binding is a
    ///   no-op, no dispose method is read (`using-allows-null-initializer`).
    /// - `await using x = null/undefined` (async): STILL records a resource
    ///   with `method: None` so scope exit performs `Await(undefined)`
    ///   (`await-using-implies-await-if-evaluated`).
    /// - Otherwise: read `@@asyncDispose` (async) with fallback `@@dispose`
    ///   (async when `@@asyncDispose` is null/undefined), or `@@dispose`
    ///   (sync); a non-callable method throws TypeError.
    ///
    /// Returns `None` for a no-op sync null/undefined; otherwise the record
    /// (with `method: None` for the async-null case).
    pub(crate) fn add_disposable_resource(
        &mut self,
        modules: &BytecodeGraph<'_>,
        resource: &Value,
        kind: js_runtime::value::DisposeKind,
    ) -> Result<Option<js_runtime::value::DisposableResourceRecord>, InterpError> {
        if resource.is_nullish() && matches!(kind, js_runtime::value::DisposeKind::Sync) {
            return Ok(None);
        }
        let is_async_null = resource.is_nullish();
        if is_async_null {
            // `await using x = null/undefined`: record an async resource with no
            // method and NO property read — scope exit still performs
            // `Await(undefined)`. Reading `null`'s @@asyncDispose would throw.
            return Ok(Some(js_runtime::value::DisposableResourceRecord {
                resource: Value::undefined(),
                method: None,
                kind,
            }));
        }
        let dispose = Value::symbol(js_runtime::value::JsSymbol::dispose());
        let async_dispose = Value::symbol(js_runtime::value::JsSymbol::async_dispose());
        let mut method = Value::undefined();
        // An async `await using` that found only a SYNCHRONOUS `@@dispose` (no
        // `@@asyncDispose`). Per GetDisposeMethod such a disposer is called but
        // its return value is NOT awaited; a synchronous throw still rejects the
        // async disposal state machine. The method is wrapped in an internal
        // native (`SYNC_DISPOSE_FALLBACK`) so `dispose_scope` can distinguish
        // it from a genuine `@@asyncDispose` and apply the no-await semantics.
        let mut sync_fallback = false;
        if matches!(kind, js_runtime::value::DisposeKind::Async) {
            // `await using` reads @@asyncDispose first, then falls back to
            // @@dispose when it is absent or null.
            method = self.get_property_value(modules, resource, &async_dispose, resource)?;
        }
        if method.is_nullish() {
            method = self.get_property_value(modules, resource, &dispose, resource)?;
            if !method.is_nullish() && matches!(kind, js_runtime::value::DisposeKind::Async) {
                sync_fallback = true;
            }
        }
        // CreateDisposableResource: a non-null resource whose dispose method
        // resolves to `undefined` throws TypeError (`throws-if-initializer-
        // missing-Symbol.dispose`). The ONLY record allowed a missing method is
        // the async null/undefined case (`await using x = null` still performs
        // `Await(undefined)` at scope exit).
        let method = if method.is_nullish() {
            if is_async_null {
                None
            } else {
                return Err(InterpError::Throw(type_error(
                    "object lacks a disposable capability (Symbol.dispose / Symbol.asyncDispose)",
                )));
            }
        } else {
            if method.as_function().is_none() {
                return Err(InterpError::Throw(type_error(
                    "dispose method is not callable",
                )));
            }
            if sync_fallback {
                // Wrap the sync disposer so disposal calls it without awaiting
                // its return value (see SYNC_DISPOSE_FALLBACK). The disposer is
                // carried as the wrapper's single bound argument.
                let mut wrapper =
                    js_runtime::value::JsFunction::new("<sync-dispose-fallback>", 0, 0);
                wrapper.native = Some(crate::builtins::id::SYNC_DISPOSE_FALLBACK);
                wrapper.bound_args = vec![method];
                Some(Value::function(wrapper))
            } else {
                Some(method)
            }
        };
        Ok(Some(js_runtime::value::DisposableResourceRecord {
            resource: if is_async_null {
                Value::undefined()
            } else {
                resource.clone()
            },
            method,
            kind,
        }))
    }

    /// ECMA-262 9.1.4.2 DisposeResources (scope exit). Pops and releases the
    /// innermost disposable scope in LIFO order. A `kind: Async` resource
    /// performs `Await(result)` before the next disposer (suspending the frame
    /// if the result is pending — handled via the shared async continuation
    /// machinery). Any pending completion (`return`/`throw`/`break`/`continue`)
    /// recorded in [`CallFrame::pending_control`] is applied after the
    /// disposers run; a disposer error while one is pending aggregates into
    /// `%SuppressedError%` (7B-5).
    pub(crate) fn dispose_scope(&mut self, modules: &BytecodeGraph<'_>) -> Result<Step, InterpError> {
        // 7B.1 frozen entry contract: a normal fall-through (no pending abrupt
        // completion) is a `fallthrough` disposal; `return`/`throw`/`break`/
        // `continue` arrive with `pending_control` set by the compiler. The
        // pending completion is captured ONCE here so a suspended async
        // disposer can carry it across the continuation.
        let mut pending_fallthrough = self.top().pending_control.take().is_none();
        // A resumed disposal carries its in-flight state (remaining records,
        // aggregation chain, pending completion) on the frame — consume it
        // instead of starting fresh, so no resource is lost across an async
        // disposer suspension.
        let mut accumulated: Option<Value>;
        let mut resources: Vec<js_runtime::value::DisposableResourceRecord>;
        if let Some(cont) = self.top().dispose_continuation.take() {
            accumulated = cont.accumulated;
            resources = cont.remaining;
            // The continuation captured the true pending completion and
            // fallthrough at suspension time. Restore them so a SECOND async
            // disposer suspension re-captures the same pending state (the
            // replayed entry above saw `pending_control == None` because the
            // first suspension consumed it).
            pending_fallthrough = cont.fallthrough;
            if let Some(pending) = cont.pending {
                self.top().pending_control = Some(pending);
            }
            // A rejected async disposer left its reason in `completion` (set by
            // `resume_async_continuation`). Seed the aggregation chain with it
            // if no prior error is accumulated yet, so the sequence "throws"
            // exactly once even when earlier disposers all succeeded. A pending
            // `return` completion is left in place for `FinallyEnd` to complete
            // once the disposers finish (Round 7B.1.1: explicit `return` must
            // survive a disposable scope, including across an async-disposer
            // suspension).
            match self.top().completion.take() {
                Some(js_runtime::value::Completion::Throw(v)) => {
                    accumulated = match accumulated {
                        Some(prev) => Some(crate::builtins::make_suppressed_error(v, prev)),
                        None => Some(v),
                    };
                }
                Some(other) => {
                    self.top().completion = Some(other);
                }
                None => {}
            }
        } else {
            let scope = self
                .top()
                .disposable_scopes
                .pop()
                .expect("DisposeResources outside a DisposableScope");
            if scope.resources.is_empty() {
                // No resources to dispose. A pending `throw` (e.g. a rejected
                // async disposer that left its reason in `completion`) surfaces
                // immediately; a pending `return` MUST be preserved on the
                // frame so the trailing `FinallyEnd` completes it — taking the
                // completion and only matching `Throw` would silently swallow
                // `using x = null; return v;` (Round 7B.1.2). Neither pending
                // control nor disposer error is set, so `resume_after_disposal`
                // just continues.
                match self.top().completion.take() {
                    Some(js_runtime::value::Completion::Throw(v)) => {
                        return Err(InterpError::Throw(v));
                    }
                    Some(other) => {
                        self.top().completion = Some(other);
                    }
                    None => {}
                }
                return self.resume_after_disposal(modules, None);
            }
            resources = scope.resources;
            // A pending `throw` crossing this scope (from the finally mechanism)
            // seeds the aggregation chain — the newest disposer error wraps it.
            // A pending `return` is preserved on the frame so `FinallyEnd`
            // completes it after the disposers run; consuming it here would
            // silently swallow an explicit `return` inside a `using` scope.
            accumulated = match self.top().completion.take() {
                Some(js_runtime::value::Completion::Throw(prev)) => Some(prev),
                Some(other) => {
                    self.top().completion = Some(other);
                    None
                }
                None => None,
            };
        }
        while let Some(record) = resources.pop() {
            // An async resource must `Await` its disposer result BEFORE the
            // next resource disposes. A `kind: Async` resource with no method
            // (async `using x = null`) still awaits `undefined`.
            if matches!(record.kind, js_runtime::value::DisposeKind::Async) {
                // A disposer that throws SYNCHRONOUSLY must not abort the
                // remaining resources (ECMA-262 DisposeResources): the error is
                // aggregated into the chain and the next resource still
                // disposes. Mirror the sync branch — catch the throw, seed
                // `accumulated`, and CONTINUE the loop (the `?` would have
                // dropped the not-yet-released remainder).
                let value = match &record.method {
                    Some(method) => {
                        let result = self.call_value(
                            modules,
                            method.clone(),
                            Vec::new(),
                            record.resource.clone(),
                        );
                        match result {
                            Ok(value) => value,
                            Err(InterpError::Throw(v)) => {
                                accumulated = Some(match accumulated.take() {
                                    Some(prev) => crate::builtins::make_suppressed_error(v, prev),
                                    None => v,
                                });
                                continue;
                            }
                            Err(other) => return Err(other),
                        }
                    }
                    None => Value::undefined(),
                };
                // Await the disposer's result before the next resource. The
                // not-yet-released remainder is carried in the continuation
                // (`DisposeContinuation::remaining`); the resumed `dispose_scope`
                // consumes it directly.
                let awaited = crate::builtins::promise_resolved(self, modules, value)?;
                if self.frames.len() == 1 && self.top().func_index == 0 {
                    // Top-level await (module body): suspend the whole module.
                    // Carry the in-flight disposal state on the frame and rewind
                    // the pc so the resumed `DisposeResources` continues the
                    // sequence (aggregating rejections into `%SuppressedError%`)
                    // rather than skipping the remaining resources. The frame
                    // survives module suspension intact, so `dispose_continuation`
                    // is preserved until the replayed entry consumes it.
                    self.top().pc = self.top().pc.saturating_sub(1);
                    self.top().dispose_continuation = Some(DisposeContinuation {
                        remaining: std::mem::take(&mut resources),
                        accumulated,
                        pending: self.top().pending_control.take(),
                        fallthrough: pending_fallthrough,
                        awaiting: true,
                    });
                    return Ok(Step::Suspend(AwaitSuspend {
                        awaited,
                        push_result: false,
                        site: AsyncAwaitSite::Plain,
                    }));
                }
                // Await inside an async function: register a reaction and let
                // the shared continuation resume the frame when the promise
                // settles. The caller must observe the async function's promise
                // (exactly like `Opcode::Await`), so it can `.then` it.
                let result_promise = self
                    .top()
                    .async_generator_promise
                    .clone()
                    .or_else(|| self.top().async_promise.clone())
                    .ok_or_else(|| {
                        InterpError::Internal("await using outside an async function".into())
                    })?;
                let await_id = self.next_async_continuation;
                self.next_async_continuation += 1;
                // Replay the `DisposeResources` instruction on resume (the step
                // loop already advanced the pc past it), so the pushed-back
                // remainder scope is disposed.
                self.top().pc = self.top().pc.saturating_sub(1);
                // 交付落点 = 被弹 async 帧自身 ret_dst（同 suspend_async_await：
                // MAX → scratch 层）。fallback native_ret_dst 栈顶会盲写 caller
                // 的 r0（`await using` 的 async fn 调用结果丢失的根因）。
                let dispose_frame_ret_dst = self.top().ret_dst;
                let mut frame = self.pop_frame().expect("async disposer frame");
                let pending = frame.pending_control.take();
                self.suspended_async.insert(
                    await_id,
                    AsyncContinuation {
                        frame,
                        push_result: false,
                        dispose: Some(DisposeContinuation {
                            remaining: std::mem::take(&mut resources),
                            accumulated,
                            pending,
                            fallthrough: pending_fallthrough,
                            awaiting: true,
                        }),
                        site: AsyncAwaitSite::Plain,
                    },
                );
                crate::builtins::register_await_reaction(self, &awaited, await_id)?;
                self.deliver_caller_value(dispose_frame_ret_dst, Value::object(result_promise));
                return Ok(Step::More);
            }
            let Some(method) = record.method else {
                continue;
            };
            // A disposer throwing does NOT stop the loop (ECMA-262
            // DisposeResources): the remaining resources are still disposed and
            // each new error is aggregated over the current one as
            // `%SuppressedError% { error: new, suppressed: current }`.
            let result = self.call_value(modules, method, Vec::new(), record.resource.clone());
            let Err(e) = result else {
                continue;
            };
            let v = match e {
                InterpError::Throw(v) => v,
                other => return Err(other),
            };
            // This disposer threw: wrap the accumulated error (the pending throw
            // or an earlier disposer error) as `suppressed`.
            accumulated = Some(match accumulated.take() {
                Some(prev) => crate::builtins::make_suppressed_error(v, prev),
                None => v,
            });
        }
        self.resume_after_disposal(modules, accumulated)
    }

    /// Apply any pending control-flow after a scope's disposers ran (or after
    /// an async disposer error), then continue dispatch. A disposer error
    /// becomes the thrown value (or, when a pending completion already exists,
    /// the base of a `%SuppressedError%` — aggregated in 7B-5).
    pub(crate) fn resume_after_disposal(
        &mut self,
        _modules: &BytecodeGraph<'_>,
        disposer_error: Option<Value>,
    ) -> Result<Step, InterpError> {
        let pending = self.top().pending_control.take();
        // An abrupt completion crossing MORE than one scope must keep disposing
        // the outer scopes before finally completing/escaping.
        if pending.is_some() && !self.top().disposable_scopes.is_empty() {
            self.top().pending_control = pending;
            return self.dispose_scope(_modules);
        }
        match (pending, disposer_error) {
            // Normal flow, no error: keep running.
            (None, None) => Ok(Step::More),
            (None, Some(v)) => {
                // A disposer threw with no `pending_control`, but a throw
                // crossing the scope may be pending in the finally mechanism
                // (`frame.completion`). Aggregate it into `%SuppressedError%`
                // so the original throw is preserved as `suppressed`.
                if let Some(js_runtime::value::Completion::Throw(prev)) =
                    self.top().completion.take()
                {
                    let suppressed = crate::builtins::make_suppressed_error(v, prev);
                    Err(InterpError::Throw(suppressed))
                } else {
                    Err(InterpError::Throw(v))
                }
            }
            (Some(pending), None) => match pending {
                js_runtime::value::PendingControl::Return(v) => self.complete_return(_modules, v),
                js_runtime::value::PendingControl::Throw(v) => Err(InterpError::Throw(v)),
                js_runtime::value::PendingControl::Jump { target_pc } => {
                    self.top().pc = target_pc;
                    Ok(Step::More)
                }
            },
            (Some(pending), Some(v)) => {
                // A disposer threw while a completion was pending: aggregate
                // into `%SuppressedError%` (ECMA-262 DisposeResources step 1.b.i).
                // The new disposer error is `error`; the pending completion is
                // `suppressed` (itself possibly a SuppressedError, chaining).
                match pending {
                    js_runtime::value::PendingControl::Throw(prev) => {
                        let suppressed = crate::builtins::make_suppressed_error(v, prev);
                        Err(InterpError::Throw(suppressed))
                    }
                    // A pending return/break is superseded by the disposer error.
                    _ => Err(InterpError::Throw(v)),
                }
            }
        }
    }

    /// Clear the active request (draining its promise from `active_request`)
    /// and, if another request is queued, start it. Returns the drained
    /// promise (the one that is being settled by the caller).
    pub(crate) fn take_active_request(
        &mut self,
        generator: &Gc<GeneratorState>,
    ) -> Option<js_runtime::object::JsObject> {
        let mut state = generator.borrow_mut();
        let async_state = state.async_state.as_mut().expect("async generator state");
        async_state.active_request.take().map(|r| r.promise)
    }

    pub(crate) fn complete_generator_request(&mut self, value: Value) -> Result<Step, InterpError> {
        let (generator, promise, frame_ret_dst) = {
            let frame = self.frames.last().expect("generator frame");
            (
                frame.generator.clone().expect("generator frame owner"),
                frame.async_generator_promise.clone(),
                frame.ret_dst,
            )
        };
        {
            let mut state = generator.borrow_mut();
            state.done = true;
            state.executing = false;
            state.delegate = None;
        }
        self.pop_frame();
        // 交付落点 = 被弹帧自身 ret_dst（见 suspend_generator 的 gen_ret_dst
        // 说明；MAX → scratch 栈顶层）。
        if let Some(promise) = promise {
            crate::builtins::fulfill_promise(self, promise.clone(), iter_result(value, true));
            self.take_active_request(&generator);
            self.finish_async_generator_request(generator);
            let result = Value::object(promise);
            if self.frames.is_empty() {
                Ok(Step::Done(result))
            } else {
                self.deliver_caller_value(frame_ret_dst, result);
                Ok(Step::More)
            }
        } else if self.frames.is_empty() {
            Ok(Step::Done(Value::undefined()))
        } else {
            self.deliver_caller_value(frame_ret_dst, iter_result(value, true));
            Ok(Step::More)
        }
    }

    /// Checkin a frame that just finished a generator's parameter prologue
    /// back into a suspended-start state: copy the initialized locals / `this`
    /// / upvalues into `gen`, set `pc` to `prologue_end` (the body entry), and
    /// pop the frame. Unlike [`Self::suspend_generator`] this does NOT await
    /// (there is no yield value) and leaves `started` false so the first
    /// `.next()` runs the body from `prologue_end`.
    pub(crate) fn checkin_generator_start(&mut self, gen: Gc<GeneratorState>, prologue_end: usize) {
        let mut frame = self.pop_frame().expect("generator prologue frame");
        let mut state = gen.borrow_mut();
        state.pc = prologue_end;
        state.locals = frame.locals;
        state.registers = frame.registers;
        state.upvalues = frame.upvalues;
        state.dynamic_environment = frame.dynamic_environment;
        state.outer_dynamic_environments = frame.outer_dynamic_environments;
        state.with_environments = frame.with_environments;
        state.binding_references = std::mem::take(&mut frame.binding_references);
        state.member_keys = std::mem::take(&mut frame.member_keys);
        state.statement_completion = frame.statement_completion;
        state.private_brands = frame.private_brands;
        state.private_environment_stack = frame.private_environment_stack;
        state.this = frame.this;
        state.captured_this = frame.captured_this;
        state.home_object = frame.home_object;
        state.reject_eval_arguments = frame.reject_eval_arguments;
        state.try_stack = Vec::new();
        state.pending_completion = None;
        state.done = false;
        state.executing = false;
        state.started = false;
    }

    pub(crate) fn suspend_generator(
        &mut self,
        modules: &BytecodeGraph<'_>,
        yielded: Value,
        repeat_current_instruction: bool,
        suspend: SuspendYield,
    ) -> Result<Step, InterpError> {
        let (
            generator,
            promise,
            frame_ret_dst,
            pc,
            locals,
            registers,
            upvalues,
            dynamic_environment,
            outer_dynamic_environments,
            with_environments,
            binding_references,
            member_keys,
            statement_completion,
            private_brands,
            private_environment_stack,
            this,
            captured_this,
            try_stack,
            pending_completion,
            disposable_scopes,
            pending_control,
        ) = {
            let frame = self.frames.last_mut().expect("generator frame");
            let generator = frame.generator.clone().expect("generator frame owner");
            if repeat_current_instruction {
                frame.pc = frame.pc.saturating_sub(1);
            }
            (
                generator,
                frame.async_generator_promise.clone(),
                frame.ret_dst,
                frame.pc,
                std::mem::take(&mut frame.locals),
                std::mem::take(&mut frame.registers),
                std::mem::take(&mut frame.upvalues),
                frame.dynamic_environment.clone(),
                std::mem::take(&mut frame.outer_dynamic_environments),
                std::mem::take(&mut frame.with_environments),
                std::mem::take(&mut frame.binding_references),
                std::mem::take(&mut frame.member_keys),
                frame.statement_completion.take(),
                std::mem::take(&mut frame.private_brands),
                std::mem::take(&mut frame.private_environment_stack),
                frame.this.clone(),
                frame.captured_this.take(),
                std::mem::take(&mut frame.try_stack),
                frame.completion.take(),
                std::mem::take(&mut frame.disposable_scopes),
                frame.pending_control.take(),
            )
        };
        // 挂起交付落点 = 被弹（生成器）帧自身的 ret_dst：bytecode 直驱语境
        // 是 caller Call 指令的 a 槽；call_value/invoke_native(MAX) 驱动语境
        // 是 MAX → deliver 写 scratch 栈顶层（该次调用的返回值）。旧实现读
        // native_ret_dst 栈顶、空则 fallback 0——延迟 pop 之外的场景会把
        // promise/iter_result 盲写进 caller 的 r0（for-await-of 外层 record
        // 槽被覆写的根因）。
        let gen_ret_dst = frame_ret_dst;
        {
            let mut state = generator.borrow_mut();
            state.pc = pc;
            state.locals = locals;
            state.registers = registers;
            state.upvalues = upvalues;
            state.dynamic_environment = dynamic_environment;
            state.outer_dynamic_environments = outer_dynamic_environments;
            state.with_environments = with_environments;
            state.binding_references = binding_references;
            state.member_keys = member_keys;
            state.statement_completion = statement_completion;
            state.private_brands = private_brands;
            state.private_environment_stack = private_environment_stack;
            state.this = this;
            state.captured_this = captured_this;
            state.try_stack = try_stack
                .into_iter()
                .map(|handler| GeneratorTryState {
                    catch_pc: handler.catch_pc,
                    finally_pc: handler.finally_pc,
                    catch_reg: handler.catch_reg,
                })
                .collect();
            state.pending_completion = pending_completion;
            state.disposable_scopes = disposable_scopes;
            state.pending_control = pending_control;
            state.done = false;
            state.executing = false;
        }
        self.pop_frame();
        match suspend {
            SuspendYield::Sync => {
                if self.frames.is_empty() {
                    return Ok(Step::Done(Value::undefined()));
                }
                self.deliver_caller_value(gen_ret_dst, iter_result(yielded, false));
                Ok(Step::More)
            }
            SuspendYield::SyncDelegate => {
                if self.frames.is_empty() {
                    return Ok(Step::Done(Value::undefined()));
                }
                self.deliver_caller_value(gen_ret_dst, yielded);
                Ok(Step::More)
            }
            SuspendYield::AsyncForward => {
                // Async `yield*` value forward: resolve the active request with
                // `{value, done:false}` VERBATIM (never awaited). The request
                // promise is owned by `active_request`; drain it, settle, and
                // finish.
                let promise = promise.expect("async generator forward without request promise");
                crate::builtins::fulfill_promise(
                    self,
                    promise.clone(),
                    iter_result(yielded, false),
                );
                self.take_active_request(&generator);
                self.finish_async_generator_request(generator);
                if self.frames.is_empty() {
                    return Ok(Step::Done(Value::object(promise)));
                }
                self.deliver_caller_value(gen_ret_dst, Value::object(promise));
                Ok(Step::More)
            }
            SuspendYield::AsyncAwait(site) => {
                let promise = promise.expect("async generator await without request promise");
                // Wrap the awaited value in a Promise (AsyncGeneratorYield step
                // 8 Await) and register a reaction. `promise_resolved` settles a
                // non-promise value synchronously, in which case the reaction is
                // enqueued and will fire through the microtask queue — ALL
                // awaits go through a Promise job, never a synchronous fallback.
                // IfAbruptRejectPromise: a throwing `value.constructor` getter
                // rejects the awaited promise — the reaction injects the throw
                // at the await site (an enclosing try/catch observes it).
                let awaited = match crate::builtins::promise_resolved(
                    self,
                    modules,
                    yielded,
                ) {
                    Ok(awaited) => awaited,
                    Err(InterpError::Throw(reason)) => {
                        crate::builtins::promise_rejected(self, reason)
                    }
                    Err(error) => return Err(error),
                };
                let await_id = self.next_async_continuation;
                self.next_async_continuation += 1;
                {
                    let mut state = generator.borrow_mut();
                    let async_state = state
                        .async_state
                        .as_mut()
                        .expect("async generator suspend without state");
                    debug_assert!(
                        async_state.active_request.is_some(),
                        "async generator suspends with no active request"
                    );
                    debug_assert!(
                        async_state.await_site.is_none(),
                        "async generator suspended twice without resuming"
                    );
                    async_state.await_site = Some(site);
                }
                self.suspended_async_generators.insert(
                    await_id,
                    AsyncGeneratorAwaitContinuation {
                        generator: generator.clone(),
                    },
                );
                crate::builtins::register_await_reaction(self, &awaited, await_id)?;
                // Leave the active request promise pending — the reaction
                // completes it. Push the request promise to the caller
                // (gen_ret_dst = 被弹帧自身 ret_dst，MAX → scratch 层)。
                self.deliver_caller_value(gen_ret_dst, Value::object(promise));
                Ok(Step::More)
            }
        }
    }

    /// Enter (or re-enter) the `yield*` state machine. For an async generator,
    /// delegate `next()` results and async-from-sync `.value`s are AWAITED:
    /// when the promise is pending the generator suspends at the await-site and
    /// the reaction resumes it (no re-calling the delegate method).
    pub(crate) fn step_yield_star(&mut self, modules: &BytecodeGraph<'_>) -> Result<Step, InterpError> {
        let generator = self
            .frames
            .last()
            .and_then(|frame| frame.generator.clone())
            .expect("`yield*` outside a generator frame");
        let is_async = generator.borrow().is_async;

        if generator.borrow().delegate.is_none() {
            // YieldStar b 槽 = iterable（dispatch 已推进 pc → delta=-1）。
            let iterable = {
                let frame = self.frames.last().expect("generator frame");
                let src = Self::frame_slot_b(modules, frame, -1);
                frame.registers[src as usize].clone()
            };
            let delegate = self.get_iterator_record(modules, iterable, is_async)?;
            generator.borrow_mut().delegate = Some(delegate);
        }

        // Re-entry after a suspended async await: `await_site` records where we
        // stopped, and the settled value/reason was injected by the reaction
        // (for a `DelegateResult`/`DelegateValue` it is in `yield_star_value`).
        if let Some(site) = self.take_yield_star_site(&generator) {
            return self.resume_yield_star_site(modules, generator, site);
        }

        let (kind, received) = self
            .top()
            .generator_resume
            .take()
            .unwrap_or((GeneratorResumeKind::Next, Value::undefined()));
        // NOTE: do not `await received` here. For an async generator the
        // `.return(v)` / `.throw(v)` argument is already awaited by
        // GeneratorStart before this resume reaches the body; awaiting it again
        // yields a pending Promise with no host continuation (test262 marks
        // those INCOMPLETE).

        let delegate = generator
            .borrow()
            .delegate
            .clone()
            .expect("yield* iterator record");
        let result = match kind {
            GeneratorResumeKind::Next => self.call_iterator_method(
                modules,
                &delegate.iterator,
                delegate.next_method.clone(),
                received,
            )?,
            GeneratorResumeKind::Throw => {
                let method =
                    self.get_optional_method(modules, &delegate.iterator, Value::string("throw"))?;
                let Some(method) = method else {
                    if let Some(return_method) = self.get_optional_method(
                        modules,
                        &delegate.iterator,
                        Value::string("return"),
                    )? {
                        let close_result = self.call_value(
                            modules,
                            return_method,
                            Vec::new(),
                            delegate.iterator.clone(),
                        )?;
                        // ECMA-262 yield* step 13: await the close result
                        // (it may be a Promise for an async iterator). ALL
                        // awaits go through a Promise job — even an
                        // already-settled result is resumed by a reaction, never
                        // read synchronously in the current call stack. The
                        // CloseResult site makes the resume validate the result
                        // and continue the no-throw-method error path.
                        if is_async {
                            return self.suspend_yield_star_await(
                                modules,
                                close_result,
                                js_runtime::value::AsyncGeneratorAwaitSite::CloseResult {
                                    resume_kind: kind,
                                },
                            );
                        }
                        if !close_result.is_object() {
                            return Err(InterpError::Throw(type_error(
                                "iterator return result is not an object",
                            )));
                        }
                    }
                    return Err(InterpError::Throw(type_error(
                        "iterator does not provide a throw method",
                    )));
                };
                self.call_iterator_method(modules, &delegate.iterator, method, received)?
            }
            GeneratorResumeKind::Return => {
                let method =
                    self.get_optional_method(modules, &delegate.iterator, Value::string("return"))?;
                let Some(method) = method else {
                    // ECMA-262 yield* step 7.c.iii: with no `return` method, an
                    // async generator first AWAITS the received value, then
                    // completes with it (yield-star-return-missing-value-is-awaited).
                    // The await goes through a Promise job unconditionally; the
                    // ReturnValue site makes the resume complete the generator.
                    if is_async {
                        return self.suspend_yield_star_await(
                            modules,
                            received,
                            js_runtime::value::AsyncGeneratorAwaitSite::ReturnValue,
                        );
                    }
                    generator.borrow_mut().delegate = None;
                    return self.route_generator_return(received);
                };
                self.call_iterator_method(modules, &delegate.iterator, method, received)?
            }
        };

        // Await the delegate's `next()`/`throw()`/`return()` result for an
        // async (non-async-from-sync) delegate (ECMA-262 yield* step 6.a.ii).
        // The await ALWAYS goes through a Promise job — even an already-settled
        // result is resumed by a reaction, so the `done`/`value` getters fire
        // in a microtask, never synchronously in the current call stack. The
        // `DelegateResult` site makes the resume re-read the result WITHOUT
        // re-calling the delegate method.
        if is_async && !delegate.async_from_sync {
            return self.suspend_yield_star_await(
                modules,
                result,
                js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { resume_kind: kind },
            );
        }
        if !result.is_object() {
            return Err(InterpError::Throw(type_error(
                "iterator result is not an object",
            )));
        }
        let done = self.get_property_value(modules, &result, &Value::string("done"), &result)?;
        let done = is_truthy(&done);
        if !done && !is_async {
            return self.suspend_generator(modules, result, true, SuspendYield::SyncDelegate);
        }
        let value = self.get_property_value(modules, &result, &Value::string("value"), &result)?;
        if is_async && delegate.async_from_sync {
            // ECMA-262 yield* step 6.a.iv.2.b (done) / the received-completion
            // path (not done): the async-from-sync VALUE is awaited — ALWAYS
            // through a Promise job, even when it is a plain value or an
            // already-settled promise. The `DelegateValue` site carries `done`
            // so the resume knows whether to complete (done) or forward.
            return self.suspend_yield_star_await(
                modules,
                value,
                js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue {
                    done,
                    resume_kind: kind,
                },
            );
        }

        if done {
            generator.borrow_mut().delegate = None;
            if kind == GeneratorResumeKind::Return {
                self.route_generator_return(value)
            } else {
                // `yield*` 表达式的最终值落 YieldStar 的 dst（pc-1）。
                let dst = {
                    let frame = self.frames.last().expect("generator frame");
                    Self::frame_slot_a(modules, frame, -1)
                };
                self.top().registers[dst as usize] = value;
                Ok(Step::More)
            }
        } else {
            // `yield*` forwards the inner result's value VERBATIM (no await):
            // sync generators push it to the caller; async generators resolve
            // the active request with it.
            if is_async {
                return self.suspend_generator(modules, value, true, SuspendYield::AsyncForward);
            }
            self.suspend_generator(modules, value, true, SuspendYield::Sync)
        }
    }

    /// Apply a Return completion delivered to a suspended generator. Catch-only
    /// records do not intercept return; the first enclosing finally does. Its
    /// `FinallyEnd` will continue the same completion through any outer finally
    /// before the generator is completed.
    pub(crate) fn route_generator_return(&mut self, value: Value) -> Result<Step, InterpError> {
        while let Some(handler) = self.top().try_stack.pop() {
            if let Some(finally_pc) = handler.finally_pc {
                let frame = self.top();
                frame.completion = Some(Completion::Return(value));
                frame.pc = finally_pc as usize;
                return Ok(Step::More);
            }
        }
        self.complete_generator_request(value)
    }

    /// Take the suspended yield* await-site off the generator, along with the
    /// settled value the reaction injected.
    /// Take the suspended yield* await-site off the generator, if it is a
    /// delegate/close site (a plain `yield` await-site, `YieldValue`, never
    /// reaches `step_yield_star` — the consumer resumes past the `Yield`
    /// opcode). Non-delegate sites are restored untouched.
    pub(crate) fn take_yield_star_site(
        &mut self,
        generator: &Gc<GeneratorState>,
    ) -> Option<js_runtime::value::AsyncGeneratorAwaitSite> {
        let mut state = generator.borrow_mut();
        let async_state = state.async_state.as_mut()?;
        let site = async_state.await_site.take()?;
        match &site {
            js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { .. }
            | js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue { .. }
            | js_runtime::value::AsyncGeneratorAwaitSite::CloseResult { .. } => Some(site),
            _ => {
                async_state.await_site = Some(site);
                None
            }
        }
    }

    /// Suspend an async generator `yield*` at an await-site. `value` is the
    /// await target (NOT yet a promise — `suspend_generator`'s `AsyncAwait`
    /// wraps it via `PromiseResolve`, which is exactly ECMA-262 Await on a
    /// value: a plain value resolves to an already-fulfilled promise whose
    /// reaction is enqueued). `site` records where the body stopped.
    /// `repeat = true` rewinds pc to the `YieldStar` instruction so the
    /// reaction resume re-enters `step_yield_star`, which consumes the site
    /// (the delegate method is NOT re-called). The active request promise stays
    /// pending — the reaction completes it.
    pub(crate) fn suspend_yield_star_await(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
        site: js_runtime::value::AsyncGeneratorAwaitSite,
    ) -> Result<Step, InterpError> {
        self.suspend_generator(modules, value, true, SuspendYield::AsyncAwait(site))
    }

    /// Resume a `yield*` after a delegate-await reaction. The await-site tells
    /// us where the body stopped; the settled value was pushed onto the frame
    /// stack by the reaction resume. No re-await happens here — the value is
    /// ALREADY settled (that is why the reaction fired). The delegate method is
    /// never re-called.
    pub(crate) fn resume_yield_star_site(
        &mut self,
        modules: &BytecodeGraph<'_>,
        generator: Gc<GeneratorState>,
        site: js_runtime::value::AsyncGeneratorAwaitSite,
    ) -> Result<Step, InterpError> {
        let kind = match &site {
            js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { resume_kind }
            | js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue { resume_kind, .. }
            | js_runtime::value::AsyncGeneratorAwaitSite::CloseResult { resume_kind } => {
                *resume_kind
            }
            _ => {
                return Err(InterpError::Internal(
                    "unexpected yield* resume site".into(),
                ))
            }
        };
        // 挂起时 repeat 回退使 pc 指向 YieldStar 自身；注入值在 a 槽
        //（continuation 注入端写同槽）。
        let value = {
            let frame = self.frames.last().expect("generator frame");
            let dst = Self::frame_slot_a(modules, frame, -1);
            frame.registers[dst as usize].clone()
        };
        let is_async = generator.borrow().is_async;
        match site {
            js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { .. } => {
                // The awaited delegate `next()` result. Read `done`/`value`
                // now (this IS the microtask — the getters fire here, not in
                // the caller's call stack).
                if !value.is_object() {
                    return Err(InterpError::Throw(type_error(
                        "iterator result is not an object",
                    )));
                }
                let done =
                    self.get_property_value(modules, &value, &Value::string("done"), &value)?;
                let done = is_truthy(&done);
                let val =
                    self.get_property_value(modules, &value, &Value::string("value"), &value)?;
                if done {
                    generator.borrow_mut().delegate = None;
                    if kind == GeneratorResumeKind::Return {
                        return self.complete_generator_request(val);
                    }
                    let dst = {
                        let frame = self.frames.last().expect("generator frame");
                        Self::frame_slot_a(modules, frame, -1)
                    };
                    self.top().registers[dst as usize] = val;
                    Ok(Step::More)
                } else {
                    // Forward the value verbatim (no await).
                    if is_async {
                        return self.suspend_generator(
                            modules,
                            val,
                            true,
                            SuspendYield::AsyncForward,
                        );
                    }
                    self.suspend_generator(modules, val, true, SuspendYield::Sync)
                }
            }
            js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue { done, .. } => {
                // The awaited async-from-sync value is already settled. `done`
                // (carried from the sync result) tells us whether the delegate
                // is exhausted — it is the AUTHORITATIVE completion signal,
                // independent of the resume kind:
                //   - `done`: the `yield*` expression produces this value and
                //     the BODY resumes after it. For a `Return` resume the
                //     generator completes with the value; for a normal `Next`
                //     the value is pushed onto the frame stack so the body
                //     continues.
                //   - not done: the value is yielded verbatim (even for a
                //     `.return(v)` whose return-result reports done:false — the
                //     yield* loop keeps running) and the loop continues on the
                //     next request; the delegate is KEPT so the next request's
                //     `step_yield_star` calls `next` again.
                if done {
                    generator.borrow_mut().delegate = None;
                    if kind == GeneratorResumeKind::Return {
                        return self.complete_generator_request(value);
                    }
                    let dst = {
                        let frame = self.frames.last().expect("generator frame");
                        Self::frame_slot_a(modules, frame, -1)
                    };
                    self.top().registers[dst as usize] = value;
                    return Ok(Step::More);
                }
                if is_async {
                    return self.suspend_generator(
                        modules,
                        value,
                        true,
                        SuspendYield::AsyncForward,
                    );
                }
                self.suspend_generator(modules, value, true, SuspendYield::Sync)
            }
            js_runtime::value::AsyncGeneratorAwaitSite::CloseResult { .. } => {
                // Awaited the close (return()) result during a `.throw()` with
                // no throw method. Validate it is an object, then continue the
                // original "iterator does not provide a throw method" error.
                if !value.is_object() {
                    return Err(InterpError::Throw(type_error(
                        "iterator return result is not an object",
                    )));
                }
                Err(InterpError::Throw(type_error(
                    "iterator does not provide a throw method",
                )))
            }
            _ => unreachable!(),
        }
    }

    /// Settle the current request (its promise has been fulfilled/rejected)
    /// and, if another request is queued, start it via the microtask queue
    /// (AsyncGeneratorResumeNext). `active_request` must be `None` here — the
    /// settled request's promise is owned by whoever settled it and was already
    /// drained from `active_request`. AsyncGeneratorResumeNext advances the
    /// queue before returning to unrelated Promise reactions, so the internal
    /// continuation is inserted at the front of the VM job queue.
    pub(crate) fn finish_async_generator_request(&mut self, generator: Gc<GeneratorState>) {
        let next = {
            let mut state = generator.borrow_mut();
            let async_state = state.async_state.as_mut().expect("async generator state");
            debug_assert!(
                async_state.active_request.is_none(),
                "finish_async_generator_request with an active request"
            );
            async_state.queue.pop_front()
        };
        if let Some(request) = next {
            self.jobs
                .push_front(PromiseJob::AsyncGeneratorRequest { generator, request });
        }
    }

    /// Resume an async generator whose await reaction fired. The await-site
    /// (recorded in `async_state.await_site`) determines the behavior:
    ///
    /// - `YieldValue` FULFILLED: ONLY the active request's IteratorResult is
    ///   completed (`{value, done:false}`); the body stays suspended at the
    ///   `yield`. The next consumer request resumes the body.
    /// - `YieldValue` REJECTED: the rejection is injected as a Throw completion
    ///   at the `yield` expression (so a `try/catch` can catch it); if it
    ///   escapes the body, the active request promise rejects.
    /// - `ReturnExpression` FULFILLED: resume at the bytecode `Return` with the
    ///   settled value, preserving the body's `finally` completion routing.
    /// - `DelegateResult` / `DelegateValue` / `CloseResult` / `ReturnValue`
    ///   FULFILLED: the settled value is pushed onto the frame stack and the
    ///   body is resumed at the `yield*` instruction (which consumes the site).
    ///   A REJECTION at a yield* await is injected as a Throw at the `yield*`.
    ///
    /// The active request promise is never resolved here for the fulfilled
    /// cases that resume the body — it stays owned by `active_request`.
    pub(crate) fn resume_async_generator_await(
        &mut self,
        modules: &BytecodeGraph<'_>,
        generator: Gc<GeneratorState>,
        argument: Value,
        rejected: bool,
    ) -> Result<(), InterpError> {
        let site = {
            let state = generator.borrow();
            state
                .async_state
                .as_ref()
                .expect("resumed async generator has no state")
                .await_site
                .clone()
        };
        let Some(site) = site else {
            return Err(InterpError::Internal(
                "async generator await reaction without an await-site".into(),
            ));
        };
        let request_promise = {
            let state = generator.borrow();
            state
                .async_state
                .as_ref()
                .and_then(|s| s.active_request.as_ref())
                .map(|r| r.promise.clone())
        };

        // ---- Fulfilled plain `yield v`: complete the active request ONLY ----
        if !rejected && matches!(site, js_runtime::value::AsyncGeneratorAwaitSite::YieldValue) {
            {
                let mut state = generator.borrow_mut();
                state.async_state.as_mut().unwrap().await_site = None;
            }
            if let Some(promise) = request_promise {
                crate::builtins::fulfill_promise(self, promise, iter_result(argument, false));
            }
            self.take_active_request(&generator);
            self.finish_async_generator_request(generator);
            return Ok(());
        }

        // ---- `yield* .return(v)` with no delegate return(): complete ----
        if !rejected
            && matches!(
                site,
                js_runtime::value::AsyncGeneratorAwaitSite::ReturnValue
            )
        {
            {
                let mut state = generator.borrow_mut();
                state.async_state.as_mut().unwrap().await_site = None;
            }
            let mut frame = self.checkout_generator_frame(generator.clone())?;
            frame.async_generator_promise = request_promise;
            self.push_frame(frame);
            let _ = self.complete_generator_request(argument)?;
            return Ok(());
        }

        // ---- Rejected await: inject a Throw at the yield/yield* expression ----
        if rejected {
            {
                let mut state = generator.borrow_mut();
                state.async_state.as_mut().unwrap().await_site = None;
            }
            // A rejected await at a yield* site first CLOSES the delegate
            // (ES2025 yield*: IteratorClose(innerIterator) runs before the
            // throw is injected, so the inner generator's `finally` executes
            // even though the outer body never observes the inner iterator).
            if matches!(
                site,
                js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { .. }
                    | js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue { .. }
                    | js_runtime::value::AsyncGeneratorAwaitSite::CloseResult { .. }
            ) {
                let delegate = generator.borrow().delegate.clone();
                if let Some(mut delegate) = delegate {
                    if !delegate.done {
                        delegate.done = true;
                        generator.borrow_mut().delegate = Some(delegate.clone());
                        if let Ok(method) = self.get_optional_method(
                            modules,
                            &delegate.iterator,
                            Value::string("return"),
                        ) {
                            if let Some(method) = method {
                                let _ = self.call_value(
                                    modules,
                                    method,
                                    Vec::new(),
                                    delegate.iterator.clone(),
                                );
                            }
                        }
                    }
                }
            }
            let target_depth = self.frames.len();
            let mut frame = self.checkout_generator_frame(generator.clone())?;
            frame.async_generator_promise = request_promise;
            self.push_frame(frame);
            // The body's try/catch (if any) catches it. If it escapes, the
            // generator frame's `async_generator_promise` makes
            // `handle_exception` reject the active request and finish.
            match self.handle_exception(modules, InterpError::Throw(argument.clone()), target_depth)
            {
                Ok(()) => {}
                Err(InterpError::Throw(_)) => {
                    self.reject_generator_promise(generator, InterpError::Throw(argument))?;
                    return Ok(());
                }
                Err(other) => return Err(other),
            }
            while self.frames.len() > target_depth {
                match self.step(modules) {
                    Ok(Step::More) => {}
                    Ok(Step::Done(_)) => break,
                    Ok(Step::Suspend(_)) => {
                        return Err(InterpError::Internal(
                            "async generator rejection continuation entered module suspension"
                                .into(),
                        ))
                    }
                    Err(error) => {
                        self.handle_exception(modules, error, target_depth)?;
                    }
                }
            }
            return Ok(());
        }

        // AsyncGeneratorUnwrapYieldResumption awaits a consumer's return
        // value before delivering the Return completion to the suspended
        // body. Re-enter through the normal generator checkout so `finally`
        // and `yield*` observe a real Return resumption carrying the settled
        // value.
        if matches!(
            site,
            js_runtime::value::AsyncGeneratorAwaitSite::ResumeReturn
        ) {
            generator
                .borrow_mut()
                .async_state
                .as_mut()
                .unwrap()
                .await_site = None;
            let target_depth = self.frames.len();
            self.checkout_generator(generator.clone(), GeneratorResumeKind::Return, argument)?;
            self.top().async_generator_promise = request_promise;
            while self.frames.len() > target_depth {
                match self.step(modules) {
                    Ok(Step::More) => {}
                    Ok(Step::Done(_)) => break,
                    Ok(Step::Suspend(_)) => {
                        return Err(InterpError::Internal(
                            "async generator return continuation entered module suspension".into(),
                        ));
                    }
                    Err(error) => self.handle_exception(modules, error, target_depth)?,
                }
            }
            return Ok(());
        }

        // Unlike the yield* sites below, a ReturnExpression resumes after its
        // dedicated await opcode. Clear the site before running the following
        // Return; there is no replaying instruction that would consume it.
        if matches!(
            site,
            js_runtime::value::AsyncGeneratorAwaitSite::ReturnExpression
        ) {
            generator
                .borrow_mut()
                .async_state
                .as_mut()
                .unwrap()
                .await_site = None;
        }

        // ---- Fulfilled body await: resume the body. `step_yield_star`
        // consumes a delegation await-site; ReturnExpression was cleared
        // above and resumes at the following Return. The active request
        // promise stays pending until the body completes.
        let target_depth = self.frames.len();
        let mut frame = self.checkout_generator_frame(generator.clone())?;
        frame.async_generator_promise = request_promise;
        // Await 的恢复值落 r[code[pc-1].a]（挂起时 pc 已前进一条）。例外：
        // yield* 的 delegate 挂起是 repeat 形态——pc 已回退指向 YieldStar
        // 自身，注入落 YieldStar 的 a 槽（resume_yield_star_site 以 delta 0
        // 读取同一槽）。
        let inject_delta = match &site {
            js_runtime::value::AsyncGeneratorAwaitSite::DelegateResult { .. }
            | js_runtime::value::AsyncGeneratorAwaitSite::DelegateValue { .. }
            | js_runtime::value::AsyncGeneratorAwaitSite::CloseResult { .. } => 0,
            _ => -1,
        };
        {
            let dst = Self::frame_slot_a(modules, &frame, inject_delta);
            let idx = dst as usize;
            if idx < frame.registers.len() {
                frame.registers[idx] = argument.clone();
            }
        }
        self.push_frame(frame);
        while self.frames.len() > target_depth {
            match self.step(modules) {
                Ok(Step::More) => {}
                Ok(Step::Done(_)) => break,
                Ok(Step::Suspend(_)) => {
                    return Err(InterpError::Internal(
                        "async generator continuation entered module suspension".into(),
                    ))
                }
                Err(error) => self.handle_exception(modules, error, target_depth)?,
            }
        }
        Ok(())
    }

    /// Await a consumer `.return(value)` before injecting the Return
    /// completion into a suspended async generator. No bytecode instruction
    /// has run in the checked-out frame, so checking it in here preserves the
    /// exact suspension point. The reaction checks it out again with the
    /// settled value as a Return resumption.
    pub(crate) fn suspend_async_generator_return_request(
        &mut self,
        modules: &BytecodeGraph<'_>,
        value: Value,
    ) -> Result<(), InterpError> {
        match self.suspend_generator(
            modules,
            value,
            false,
            SuspendYield::AsyncAwait(js_runtime::value::AsyncGeneratorAwaitSite::ResumeReturn),
        )? {
            Step::More => Ok(()),
            Step::Done(_) | Step::Suspend(_) => Err(InterpError::Internal(
                "async generator return await produced an invalid dispatch outcome".into(),
            )),
        }
    }

    /// Check out a suspended generator's frame WITHOUT applying a resume
    /// completion (the await continuation drives the resume itself). The frame
    /// resumes at the saved PC; the `yield*` instruction consumes the
    /// await-site on re-entry, and a plain `yield` re-await-checks the value.
    pub(crate) fn checkout_generator_frame(
        &mut self,
        gen: Gc<GeneratorState>,
    ) -> Result<CallFrame, InterpError> {
        let (
            realm_id,
            module_instance,
            code,
            func_index,
            pc,
            locals,
            registers,
            upvalues,
            dynamic_environment,
            outer_dynamic_environments,
            with_environments,
            binding_references,
            member_keys,
            statement_completion,
            private_brands,
            private_environment_stack,
            this,
            captured_this,
            home_object,
            reject_eval_arguments,
            try_stack,
            pending_completion,
        ) = {
            let mut s = gen.borrow_mut();
            (
                s.realm_id,
                s.module_instance,
                s.code,
                s.func_index,
                s.pc,
                std::mem::take(&mut s.locals),
                std::mem::take(&mut s.registers),
                std::mem::take(&mut s.upvalues),
                s.dynamic_environment.clone(),
                std::mem::take(&mut s.outer_dynamic_environments),
                std::mem::take(&mut s.with_environments),
                std::mem::take(&mut s.binding_references),
                std::mem::take(&mut s.member_keys),
                s.statement_completion.take(),
                std::mem::take(&mut s.private_brands),
                std::mem::take(&mut s.private_environment_stack),
                s.this.clone(),
                s.captured_this.take(),
                s.home_object.take(),
                s.reject_eval_arguments,
                std::mem::take(&mut s.try_stack),
                s.pending_completion.take(),
            )
        };
        // Resolve the generator's Module Record identity to the active graph's
        // slot, propagating `None`. A generator suspended across a `run_module`
        // boundary (its mapping gone) resumes by `CodeId` (Stored) on captured
        // cells; `graph_slot` stays `None`, and a host-graph op — which such a
        // resume never makes — would error rather than alias slot 0.
        let graph_slot = module_instance.and_then(|id| self.slot_for(id));
        let mut frame =
            CallFrame::for_module(graph_slot, func_index as usize, js_syntax::Span::DUMMY);
        frame.realm_id = Some(realm_id);
        frame.module_instance = module_instance;
        if !code.is_null() {
            frame.set_stored_code(code, self.resolve_frame_code(code)?);
        }
        // native 驱动（GenNext 等）的落点继承——complete_return/suspend 交付用。
        frame.ret_dst = self.native_ret_dst.last().copied().unwrap_or(0);
        frame.pc = pc;
        frame.locals = locals;
        frame.upvalues = upvalues;
        frame.dynamic_environment = dynamic_environment;
        frame.outer_dynamic_environments = outer_dynamic_environments;
        frame.with_environments = with_environments;
        frame.binding_references = binding_references;
        frame.member_keys = member_keys;
        frame.statement_completion = statement_completion;
        frame.private_brands = private_brands;
        frame.private_environment_stack = private_environment_stack;
        frame.this = this.clone();
        frame.this_binding = js_runtime::value::Cell::inline_mutable(this);
        frame.captured_this = captured_this;
        frame.home_object = home_object;
        frame.reject_eval_arguments = reject_eval_arguments;
        frame.generator = Some(gen);
        frame.try_stack = try_stack
            .into_iter()
            .map(|state| crate::frame::ActiveTry {
                catch_pc: state.catch_pc,
                finally_pc: state.finally_pc,
                catch_reg: state.catch_reg,
            })
            .collect();
        frame.completion = pending_completion;
        frame.registers = registers;
        Ok(frame)
    }

    /// Reject an async generator's ACTIVE request promise when its body throws
    /// with no catch (used when a resumed continuation throws). The active
    /// request is completed (never popped from the queue — the active request
    /// is the one running, so it is exactly the one to reject); a queued
    /// request is NOT touched.
    pub(crate) fn reject_generator_promise(
        &mut self,
        generator: Gc<GeneratorState>,
        error: InterpError,
    ) -> Result<(), InterpError> {
        let InterpError::Throw(reason) = error else {
            return Err(error);
        };
        let promise = {
            let mut state = generator.borrow_mut();
            state.done = true;
            state.executing = false;
            state.delegate = None;
            let async_state = state.async_state.as_mut().expect("async generator state");
            async_state.await_site = None;
            async_state.active_request.take().map(|r| r.promise)
        };
        if let Some(promise) = promise {
            crate::builtins::reject_promise(self, promise.clone(), reason);
            self.finish_async_generator_request(generator);
        }
        Ok(())
    }

    /// Create the ordinary object identity for a generator invocation.
    /// GetPrototypeFromConstructor uses the function's public `.prototype`
    /// when it is an object and otherwise the defining realm's intrinsic.
    ///
    /// 参数是 `object`/`default_proto` 而非整个 `&JsFunction`:调用方
    /// (generator prologue 路径)须在跑帧前释放对函数 GC box 的借用,
    /// 这里只消费可提前快照的两个句柄。
    pub(crate) fn generator_instance_object(
        &self,
        function_object: &js_runtime::object::JsObject,
        default_proto: Option<&js_runtime::object::JsObject>,
        is_async: bool,
    ) -> js_runtime::object::JsObject {
        let public_prototype = function_object
            .borrow()
            .properties
            .get("prototype")
            .and_then(|descriptor| match descriptor {
                PropertyDescriptor::Data { value, .. } => obj_as_object(value).cloned(),
                PropertyDescriptor::Accessor { .. } => None,
            });
        let prototype = public_prototype.or_else(|| default_proto.cloned());
        let object = js_runtime::object::ObjectData::new_handle();
        {
            let mut data = object.borrow_mut();
            data.class = if is_async {
                "AsyncGenerator"
            } else {
                "Generator"
            };
            data.proto = prototype.map(Value::object);
        }
        object
    }

    /// Build the suspended state for a freshly-called generator function.
    pub(crate) fn make_generator_state(
        &self,
        module: &BytecodeModule,
        _graph_slot: Option<usize>,
        id: usize,
        f: &JsFunction,
        callee: Value,
        args: Vec<Value>,
        this: Value,
    ) -> Result<GeneratorState, InterpError> {
        let func = func_ref(module, id);
        let slot_count = func.locals.slot_count();
        // Same BindingKind-aware instantiation as `invoke`: let/const begin in
        // the TDZ so a generator body reading them before the declarator runs
        // raises ReferenceError, and parameter slots receive their argument.
        let mut locals = build_locals(func, &args);
        crate::interp::promote_eval_site_locals(func, &mut locals);
        initialize_function_name_binding(func, &callee, &locals)?;
        let _ = slot_count;
        // Non-arrow generators get an Arguments exotic object too (arrow
        // generators resolve `arguments` lexically and never reach here).
        if !func.is_arrow {
            self.install_arguments_object(func, &callee, &args, &mut locals);
        }
        Ok(GeneratorState {
            realm_id: self.realm_id,
            // object 身份随后由 `Value::generator_with_object` 写入;
            // 这里先占位(never observed before that call)。
            object: js_runtime::object::ObjectData::new_handle(),
            // Copy the JsFunction's Module Record identity into the suspended
            // generator state so the generator resumes in its declaring module
            // even after the active graph is rebuilt. Script/eval functions
            // carry `None`.
            module_instance: f.module_instance,
            code: f.code,
            func_index: id as u32,
            pc: 0,
            locals,
            registers: vec![Value::undefined(); func.register_count as usize],
            arguments: args.clone(),
            upvalues: f.upvalues.clone(),
            dynamic_environment: None,
            outer_dynamic_environments: f.dynamic_environments.clone(),
            with_environments: f.with_environments.clone(),
            binding_references: HashMap::new(),
            member_keys: Vec::new(),
            statement_completion: None,
            private_brands: f.private_brands.clone(),
            private_environment_stack: Vec::new(),
            this: if f.this_cell.is_some() {
                Value::undefined()
            } else {
                this
            },
            captured_this: f.this_cell.clone(),
            home_object: f.home_object.as_deref().cloned(),
            reject_eval_arguments: f.reject_eval_arguments,
            is_async: func.is_async,
            delegate: None,
            try_stack: Vec::new(),
            pending_completion: None,
            disposable_scopes: Vec::new(),
            pending_control: None,
            async_state: None,
            done: false,
            executing: false,
            started: false,
        })
    }

    /// Resume a paused generator: check its frame state out into a live
    /// `CallFrame`, push the `.next(arg)` argument (for non-first resumes), and
    /// push the frame so the dispatch loop continues it.
    pub(crate) fn checkout_generator(
        &mut self,
        gen: Gc<GeneratorState>,
        kind: GeneratorResumeKind,
        arg: Value,
    ) -> Result<(), InterpError> {
        let (
            done,
            started,
            realm_id,
            module_instance,
            code,
            func_index,
            pc,
            locals,
            registers,
            upvalues,
            dynamic_environment,
            outer_dynamic_environments,
            with_environments,
            binding_references,
            member_keys,
            statement_completion,
            private_brands,
            private_environment_stack,
            this,
            captured_this,
            home_object,
            reject_eval_arguments,
            try_stack,
            pending_completion,
            disposable_scopes,
            pending_control,
        ) = {
            let mut s = gen.borrow_mut();
            if s.done {
                // Already finished: return {undefined, true}.
                drop(s);
                let dst = self.native_ret_dst.last().copied().unwrap_or(0);
                self.deliver_caller_value(dst, iter_result(Value::undefined(), true));
                return Ok(());
            }
            if s.executing {
                return Err(InterpError::Throw(type_error(
                    "Generator is already executing",
                )));
            }
            let started = s.started;
            s.started = true;
            s.executing = true;
            (
                false,
                started,
                s.realm_id,
                s.module_instance,
                s.code,
                s.func_index,
                s.pc,
                std::mem::take(&mut s.locals),
                std::mem::take(&mut s.registers),
                std::mem::take(&mut s.upvalues),
                s.dynamic_environment.clone(),
                std::mem::take(&mut s.outer_dynamic_environments),
                std::mem::take(&mut s.with_environments),
                std::mem::take(&mut s.binding_references),
                std::mem::take(&mut s.member_keys),
                s.statement_completion.take(),
                std::mem::take(&mut s.private_brands),
                std::mem::take(&mut s.private_environment_stack),
                std::mem::replace(&mut s.this, Value::undefined()),
                s.captured_this.take(),
                s.home_object.take(),
                s.reject_eval_arguments,
                std::mem::take(&mut s.try_stack),
                s.pending_completion.take(),
                std::mem::take(&mut s.disposable_scopes),
                s.pending_control.take(),
            )
        };
        let _ = done;
        // Resolve the generator's Module Record identity to the active graph's
        // slot, propagating `None`. A generator suspended across a `run_module`
        // boundary resumes by `CodeId` (Stored); `graph_slot` stays `None` and a
        // host-graph op would error rather than alias slot 0.
        let graph_slot = module_instance.and_then(|id| self.slot_for(id));
        let mut frame =
            CallFrame::for_module(graph_slot, func_index as usize, js_syntax::Span::DUMMY);
        frame.realm_id = Some(realm_id);
        frame.module_instance = module_instance;
        if !code.is_null() {
            frame.set_stored_code(code, self.resolve_frame_code(code)?);
        }
        // native 驱动（GenNext 等）的落点继承——complete_return/suspend 交付用。
        frame.ret_dst = self.native_ret_dst.last().copied().unwrap_or(0);
        frame.pc = pc;
        frame.locals = locals;
        frame.upvalues = upvalues;
        frame.dynamic_environment = dynamic_environment;
        frame.outer_dynamic_environments = outer_dynamic_environments;
        frame.with_environments = with_environments;
        frame.binding_references = binding_references;
        frame.member_keys = member_keys;
        frame.statement_completion = statement_completion;
        frame.private_brands = private_brands;
        frame.private_environment_stack = private_environment_stack;
        frame.this = this.clone();
        frame.this_binding = js_runtime::value::Cell::inline_mutable(this);
        frame.captured_this = captured_this;
        frame.home_object = home_object;
        frame.reject_eval_arguments = reject_eval_arguments;
        frame.generator = Some(gen);
        frame.try_stack = try_stack
            .into_iter()
            .map(|state| crate::frame::ActiveTry {
                catch_pc: state.catch_pc,
                finally_pc: state.finally_pc,
                catch_reg: state.catch_reg,
            })
            .collect();
        frame.completion = pending_completion;
        frame.disposable_scopes = disposable_scopes;
        frame.pending_control = pending_control;
        frame.registers = registers;
        if started {
            frame.generator_resume = Some((kind, arg));
        }
        self.push_frame(frame);
        Ok(())
    }
}

pub(crate) struct GenNext;

pub(crate) struct GenReturn;

pub(crate) struct GenThrow;

pub(crate) fn generator_receiver(
    this: &Value,
    function: &JsFunction,
) -> Result<Gc<GeneratorState>, InterpError> {
    function
        .bound_generator
        .clone()
        .or_else(|| this.as_generator().cloned())
        .ok_or_else(|| {
            InterpError::Throw(type_error(
                "Generator.prototype method called on incompatible receiver",
            ))
        })
}

/// Begin a consumer request on an async generator. Returns `true` when the
/// caller must start the generator immediately (it was idle), `false` when the
/// request was queued behind the active one (the queue drains when the active
/// request settles — AsyncGeneratorResumeNext).
/// §27.5.3.6 AsyncGeneratorAwaitReturn: complete a `return` request whose
/// generator is at suspendedStart/completed (no frame to resume) by AWAITING
/// the return value first — a thenable's settlement drives the request
/// promise (`{value, done:true}` / rejection), and `undefined` skips the await.
pub(crate) fn async_generator_await_return(
    interp: &mut Interpreter,
    modules: &BytecodeGraph<'_>,
    request_promise: js_runtime::object::JsObject,
    value: Value,
) -> Result<(), InterpError> {
    if value.is_undefined() {
        crate::builtins::fulfill_promise(
            interp,
            request_promise,
            iter_result(Value::undefined(), true),
        );
        return Ok(());
    }
    let promise_ctor = interp
        .promise_constructor()
        .expect("%Promise% wired before user code");
    // PromiseResolve's species check runs Get(x, "constructor") — a broken
    // promise whose getter throws makes the whole operation REJECT the
    // request promise (IfAbruptRejectPromise), never a synchronous throw.
    let wrapper = match crate::builtins::promise_resolve_observable(
        interp,
        modules,
        &promise_ctor,
        value,
    ) {
        Ok(wrapper) => wrapper,
        Err(InterpError::Throw(reason)) => {
            crate::builtins::reject_promise(interp, request_promise, reason);
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let target = crate::builtins::promise_object(&wrapper)
        .expect("PromiseResolve returns a native promise");
    let mut handler = js_runtime::value::JsFunction::new_with_length(
        "",
        0,
        1,
        1,
    );
    handler.native = Some(crate::builtins::id::ASYNC_GEN_AWAIT_RETURN_HANDLER);
    handler.bound_object = Some(request_promise.clone());
    handler.object.borrow_mut().proto = interp.function_prototype();
    handler
        .object
        .borrow_mut()
        .remove_string_property("prototype");
    let reaction = js_runtime::object::PromiseReaction {
        on_fulfilled: Some(js_runtime::value::Value::function(handler)),
        on_rejected: None,
        result: crate::builtins::promise_pending(interp),
        await_id: None,
        capability: None,
        promise_all: None,
        promise_all_settled: None,
        promise_any: None,
    };
    let state = {
        let mut object = target.borrow_mut();
        let data = object.promise_slot_mut().unwrap();
        match &data.state {
            js_runtime::object::PromiseState::Pending => {
                data.reactions.push(reaction.clone());
                None
            }
            state => Some(state.clone()),
        }
    };
    if let Some(state) = state {
        let (argument, rejected) = match state {
            js_runtime::object::PromiseState::Fulfilled(value) => (value, false),
            js_runtime::object::PromiseState::Rejected(value) => (value, true),
            js_runtime::object::PromiseState::Pending => unreachable!(),
        };
        interp.enqueue_promise_job(crate::interp::PromiseJob::Reaction {
            reaction,
            argument,
            rejected,
        });
    }
    Ok(())
}

pub(crate) fn begin_async_generator_request(
    generator: &Gc<GeneratorState>,
    kind: GeneratorResumeKind,
    value: Value,
    promise: js_runtime::object::JsObject,
) -> bool {
    let mut state = generator.borrow_mut();
    if let Some(async_state) = &mut state.async_state {
        if async_state.active_request.is_some() {
            async_state
                .queue
                .push_back(js_runtime::value::AsyncGeneratorRequest {
                    kind,
                    value,
                    promise,
                });
            return false;
        }
        async_state.active_request = Some(js_runtime::value::AsyncGeneratorRequest {
            kind,
            value,
            promise,
        });
        true
    } else {
        state.async_state = Some(js_runtime::value::AsyncGeneratorState {
            active_request: Some(js_runtime::value::AsyncGeneratorRequest {
                kind,
                value,
                promise,
            }),
            queue: VecDeque::new(),
            await_site: None,
        });
        true
    }
}

/// §27.5.2.2/.3/.4 AsyncGeneratorBrandCheck: unlike the sync generator
/// methods (a synchronous TypeError), a failed brand check REJECTS the
/// returned promise.
fn async_gen_brand_ok(this: &Value, function: &JsFunction) -> bool {
    matches!(generator_receiver(this, function), Ok(gen)
        if gen.borrow().is_async)
}

pub(crate) struct AsyncGenNext;

impl NativeFn for AsyncGenNext {
    fn call(
        &self,
        interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        is_construct: bool,
        new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        if !async_gen_brand_ok(&this, f) {
            return Ok(NativeResult::Value(
                crate::builtins::promise_rejected(
                    interp,
                    crate::builtins::type_error_value(
                        "AsyncGenerator.prototype method called on incompatible receiver",
                    ),
                ),
            ));
        }
        GenNext.call(interp, modules, this, f, args, is_construct, new_target)
    }
}

pub(crate) struct AsyncGenReturn;

impl NativeFn for AsyncGenReturn {
    fn call(
        &self,
        interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        is_construct: bool,
        new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        if !async_gen_brand_ok(&this, f) {
            return Ok(NativeResult::Value(
                crate::builtins::promise_rejected(
                    interp,
                    crate::builtins::type_error_value(
                        "AsyncGenerator.prototype method called on incompatible receiver",
                    ),
                ),
            ));
        }
        GenReturn.call(interp, modules, this, f, args, is_construct, new_target)
    }
}

pub(crate) struct AsyncGenThrow;

impl NativeFn for AsyncGenThrow {
    fn call(
        &self,
        interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        is_construct: bool,
        new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        if !async_gen_brand_ok(&this, f) {
            return Ok(NativeResult::Value(
                crate::builtins::promise_rejected(
                    interp,
                    crate::builtins::type_error_value(
                        "AsyncGenerator.prototype method called on incompatible receiver",
                    ),
                ),
            ));
        }
        GenThrow.call(interp, modules, this, f, args, is_construct, new_target)
    }
}

impl NativeFn for GenNext {
    fn call(
        &self,
        interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        _is_construct: bool,
        _new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        let gen = generator_receiver(&this, f)?;
        let arg = args.into_iter().next().unwrap_or_else(Value::undefined);
        if gen.borrow().is_async {
            if gen.borrow().done {
                let promise = crate::builtins::promise_resolved(
                    interp,
                    modules,
                    iter_result(Value::undefined(), true),
                )?;
                return Ok(NativeResult::Value(promise));
            }
            let promise = crate::builtins::promise_pending(interp);
            if !begin_async_generator_request(
                &gen,
                GeneratorResumeKind::Next,
                arg.clone(),
                promise.clone(),
            ) {
                return Ok(NativeResult::Value(Value::object(promise)));
            }
            Ok(NativeResult::ResumeAsyncGenerator(
                gen,
                GeneratorResumeKind::Next,
                arg,
                promise,
            ))
        } else {
            Ok(NativeResult::ResumeGenerator(
                gen,
                GeneratorResumeKind::Next,
                arg,
            ))
        }
    }
}

impl NativeFn for GenReturn {
    fn call(
        &self,
        interp: &mut Interpreter,
        modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        _is_construct: bool,
        _new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        let gen = generator_receiver(&this, f)?;
        let value = args.into_iter().next().unwrap_or_else(Value::undefined);
        let (is_async, done, started) = {
            let state = gen.borrow();
            (state.is_async, state.done, state.started)
        };
        if done || !started {
            if is_async {
                // suspendedStart/completed + return: AsyncGeneratorAwaitReturn
                // — the value is AWAITED before the request settles (a
                // thenable's settlement drives the returned promise).
                gen.borrow_mut().done = true;
                let promise = crate::builtins::promise_pending(interp);
                async_generator_await_return(
                    interp,
                    modules,
                    promise.clone(),
                    value,
                )?;
                return Ok(NativeResult::Value(Value::object(promise)));
            }
            // suspendedStart/completed sync return: the generator is closed
            // for good (a later `.next()` yields {undefined, done:true}).
            gen.borrow_mut().done = true;
            let result = iter_result(value, true);
            return Ok(NativeResult::Value(result));
        }
        if is_async {
            let promise = crate::builtins::promise_pending(interp);
            if !begin_async_generator_request(
                &gen,
                GeneratorResumeKind::Return,
                value.clone(),
                promise.clone(),
            ) {
                return Ok(NativeResult::Value(Value::object(promise)));
            }
            Ok(NativeResult::ResumeAsyncGenerator(
                gen,
                GeneratorResumeKind::Return,
                value,
                promise,
            ))
        } else {
            Ok(NativeResult::ResumeGenerator(
                gen,
                GeneratorResumeKind::Return,
                value,
            ))
        }
    }
}

impl NativeFn for GenThrow {
    fn call(
        &self,
        interp: &mut Interpreter,
        _modules: &BytecodeGraph<'_>,
        this: Value,
        f: &JsFunction,
        args: Vec<Value>,
        _is_construct: bool,
        _new_target: Option<Value>,
    ) -> Result<NativeResult, InterpError> {
        let gen = generator_receiver(&this, f)?;
        let value = args.into_iter().next().unwrap_or_else(Value::undefined);
        let (is_async, done, started) = {
            let state = gen.borrow();
            (state.is_async, state.done, state.started)
        };
        if done || !started {
            gen.borrow_mut().done = true;
            if is_async {
                return Ok(NativeResult::Value(crate::builtins::promise_rejected(
                    interp, value,
                )));
            }
            return Err(InterpError::Throw(value));
        }
        if is_async {
            let promise = crate::builtins::promise_pending(interp);
            if !begin_async_generator_request(
                &gen,
                GeneratorResumeKind::Throw,
                value.clone(),
                promise.clone(),
            ) {
                return Ok(NativeResult::Value(Value::object(promise)));
            }
            Ok(NativeResult::ResumeAsyncGenerator(
                gen,
                GeneratorResumeKind::Throw,
                value,
                promise,
            ))
        } else {
            Ok(NativeResult::ResumeGenerator(
                gen,
                GeneratorResumeKind::Throw,
                value,
            ))
        }
    }
}
