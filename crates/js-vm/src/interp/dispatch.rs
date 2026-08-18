//! 调度域：dispatch 主循环 / step 巨型 opcode 分派 / handle_exception / 完成路由（complete_return、continue_abrupt_jump）/ FinalizationRegistry 清理（阶段 3 从原 interp.rs 机械搬出）



use super::*;



/// 属性 inline-cache 的接线开关（阶段 9b 实证结论：默认关闭）。
///
/// 三配置 bench（v8-timed.js，2026-08-18，基线 = 9a shape 核心 116.9）：
/// - Load+Store 全开：113.9（Richards 82→77，Encrypt 505→479）
/// - 只 Store（own+transition）：115.0
/// - 全关：116.6（≈基线）
///
/// 逐指令 IC 在本架构上净负的根因：阶段 9a 已把小对象属性读写做成
/// "单 borrow + 小表线性扫"（`get_property_value` String fast path），
/// IC 命中只能省 2-5 次 memcmp，却要付 probe 的全部前置检查
/// （Cell 读 + key 指针比较 + plain 四项 + shape 比较）与 miss 后的
/// fill 税。V8 的 IC 收益建立在"基线是完整哈希查找"之上，此架构不
/// 满足该前提。基础设施（shape 树 / IC 槽位 / probe / fill / 双态条目）
/// 全部保留且编译期门控为死代码，待未来出现"热路径远厚于线性扫"的
/// 属性形态（如 megamorphic proto 链、大属性对象）时可翻转复验。
pub(crate) const IC_ENABLED: bool = false;

/// 快解释器接受的 opcode 集合：纯栈/数据/属性操作,不改 frames 结构。
/// 与 dispatch 快循环内的 match 臂保持同步(成员检查在 pc 前进之前,
/// 冷 opcode 原样让位给 step())。
#[inline]
fn fast_opcode(op: Opcode) -> bool {
    matches!(
        op,
        Opcode::LdaLocal
            | Opcode::StaLocal
            | Opcode::LdaConst
            | Opcode::LdaUndefined
            | Opcode::LdaNull
            | Opcode::LdaTrue
            | Opcode::LdaFalse
            | Opcode::LdaThis
            | Opcode::Jump
            | Opcode::JumpIfTrue
            | Opcode::JumpIfFalse
            | Opcode::Pop
            | Opcode::Dup
            | Opcode::Add
            | Opcode::Sub
            | Opcode::Mul
            | Opcode::Inc
            | Opcode::Dec
            | Opcode::ToNumeric
            | Opcode::Eq
            | Opcode::StrictEq
            | Opcode::Lt
            | Opcode::Le
            | Opcode::Gt
            | Opcode::Ge
            | Opcode::GetProp
            | Opcode::SetProp
            | Opcode::SetPropStrict
            | Opcode::GetMemberRef
    )
}

impl Interpreter {

    /// Main dispatch loop: runs instructions until the top-level frame returns.
    /// Exceptions surface as `Err` from [`Self::step`]; [`Self::handle_exception`]
    /// either installs a catch/finally (continue) or propagates (pop frame).
    ///
    /// 阶段 8b：热 opcode 在本循环内的**快解释器**里执行 —— 不经 `step()`
    /// 的 call/ret 与 3KB 栈帧建立。冷 opcode / 任何需要慢路径前导的情形
    /// （生成器帧、realm 切换、GC 轮询到点、步数预算）退出快循环，单步走
    /// `step()` 后重新进入。快 opcode 集合刻意只含**不改 frames 结构**的
    /// 纯栈/数据操作 —— 帧热缓存在快循环内恒有效。
    pub(crate) fn dispatch(&mut self, modules: &BytecodeGraph<'_>) -> Result<Step, InterpError> {
        // 嵌套 dispatch(native 回调里的 call_value → 新 dispatch)深度 +1:
        // 自动 GC 只允许在最外层(depth == 1)的 opcode 边界触发 —— 彼时任何
        // native 持值链已返回,frames/persistent/realm 是完备精确根。
        self.dispatch_depth += 1;
        let result = loop {
            // ---- 快解释器：热 opcode 批量执行,零 per-instruction 调用 ----
            // `Some(r)` = 快路径已产出终局(Done/Suspend/Err),`None` = 让位
            // 给慢路径(未知 opcode 或需要慢前导)。
            let fast: Option<Result<Step, InterpError>> = 'fast: {
                // 与 step() 相同的帧热缓存序言 —— 以及三项**循环不变量**:
                // 快 opcode 集不含任何改 frames 结构 / activate_realm /
                // 生成器路由的操作,故 (len,基址) 键、frame.realm_id 的
                // Option 解包、frame.generator 在整个快循环内恒定,一次
                // 校验即可。epoch 与 realm 的比对**保留在循环内**(重入
                // arm 的 push/pop/realloc/activate_realm 见下)。
                let frame_realm_hoisted: js_runtime::code::RealmId;
                let frame_key = (self.frames.len(), self.frames.as_ptr() as usize);
                if frame_key != self.step_frame_key || self.step_epoch != self.step_cached_epoch
                {
                    if let Err(e) = self.refresh_step_cache(modules) {
                        break 'fast Some(Err(e));
                    }
                }
                {
                    // SAFETY: 键匹配保证这是当前栈顶帧(论证见 step())。
                    let frame: &mut CallFrame = unsafe { &mut *self.step_frame };
                    if frame.generator.is_some() {
                        break 'fast None;
                    }
                    let Some(frame_realm) = frame.realm_id else {
                        break 'fast None;
                    };
                    if self.realm_id != frame_realm {
                        break 'fast None;
                    }
                    frame_realm_hoisted = frame_realm;
                }
                loop {
                    // 重入防护(必须每条检查,不能随其它不变量一起提升):
                    // 属性/数值 arm 可能跑用户代码(getter/valueOf →
                    // call_value),其间 push/pop 会 bump epoch(frames Vec
                    // realloc 亦使 step_frame 悬垂)、嵌套 dispatch 可能
                    // activate_realm。epoch 与 realm 两次比较兜住全部
                    // 重入路径,让位后由慢路径重建缓存。
                    if self.step_epoch != self.step_cached_epoch
                        || self.realm_id != frame_realm_hoisted
                    {
                        break 'fast None;
                    }
                    // SAFETY: 不变量成立期间裸帧指针恒指当前栈顶帧。
                    let frame: &mut CallFrame = unsafe { &mut *self.step_frame };
                    // 步数预算:与 step() 逐位一致(每条计数,每 1024 条抽查)。
                    self.steps = self.steps.saturating_add(1);
                    if self.steps & 0x3FF == 0 && self.steps > self.max_steps {
                        break 'fast Some(Err(InterpError::Internal(
                            "step budget exceeded (possible infinite loop)".into(),
                        )));
                    }
                    // GC 轮询计数:仅最外层 dispatch 维护(与下方慢路径一致)。
                    // 快循环自己递减;到 1 让位(慢路径的 `-1` 恰好触 0 收集,
                    // 避免 u32 下溢)。
                    if self.dispatch_depth == 1 {
                        self.poll_countdown -= 1;
                        if self.poll_countdown <= 1 {
                            break 'fast None;
                        }
                    }
                    let pc = frame.pc;
                    if pc >= self.step_code_len {
                        break 'fast Some(Ok(Step::Done(Value::undefined())));
                    }
                    let ins = unsafe { *self.step_code.add(pc) };
                    // 冷 opcode 让位必须发生在 pc 前进之前 —— 否则 step()
                    // 会执行下一条,本条被静默跳过(实锤:`print(f())` 的
                    // GetGlobal 被吞,Call 拿到错位栈)。
                    if !fast_opcode(ins.op) {
                        break 'fast None;
                    }
                    frame.pc = pc + 1;
                    // SAFETY: 帧级常量,缓存建立时已验证。
                    let module: &BytecodeModule = unsafe { &*self.step_module };
                    match ins.op {
                        // ---- 纯帧数据操作:经缓存的裸帧直访 ----
                        Opcode::LdaLocal => {
                            let cell = &frame.locals[ins.operand as usize];
                            if let Some(v) = cell.get_inline() {
                                frame.stack.push(v);
                            } else {
                                // TDZ / Shared / Indirect:完整语义。注意不能用
                                // `?` —— 那会直接从 dispatch 返回,绕过异常
                                // 处理器(实锤:async 参数默认值 TDZ 逃逸)。
                                let v = match cell.get() {
                                    Ok(v) => v,
                                    Err(e) => break 'fast Some(Err(binding_error_value(e))),
                                };
                                frame.stack.push(v);
                            }
                        }
                        Opcode::StaLocal => {
                            let v = frame.stack.pop();
                            let cell = &frame.locals[ins.operand as usize];
                            if !cell.set_inline_mutable(v.clone()) {
                                if let Err(e) =
                                    cell.set_mutable_with_strict(v, self.step_strict)
                                {
                                    break 'fast Some(Err(binding_error_value(e)));
                                }
                            }
                        }
                        Opcode::LdaConst => {
                            let v = module.constants.get(ins.operand).clone();
                            frame.stack.push(v);
                        }
                        Opcode::LdaUndefined => frame.stack.push(Value::undefined()),
                        Opcode::LdaNull => frame.stack.push(Value::null()),
                        Opcode::LdaTrue => frame.stack.push(Value::boolean(true)),
                        Opcode::LdaFalse => frame.stack.push(Value::boolean(false)),
                        Opcode::LdaThis => {
                            // 镜像 current_this:箭头捕获 this 优先,普通
                            // 帧走 this_binding。无用户代码,错误只能来自
                            // TDZ this(显式传播,不走 `?`)。
                            let v = if let Some(c) = &frame.captured_this {
                                match c.get() {
                                    Ok(v) => v,
                                    Err(e) => {
                                        break 'fast Some(Err(binding_error_value(e)))
                                    }
                                }
                            } else {
                                match frame.this_binding.get() {
                                    Ok(v) => v,
                                    Err(e) => {
                                        break 'fast Some(Err(binding_error_value(e)))
                                    }
                                }
                            };
                            frame.stack.push(v);
                        }
                        Opcode::Jump => frame.pc = ins.operand as usize,
                        Opcode::JumpIfTrue => {
                            let v = frame.stack.pop();
                            if is_truthy(&v) {
                                frame.pc = ins.operand as usize;
                            }
                        }
                        Opcode::JumpIfFalse => {
                            let v = frame.stack.pop();
                            if is_falsy(&v) {
                                frame.pc = ins.operand as usize;
                            }
                        }
                        Opcode::Pop => {
                            frame.stack.pop();
                        }
                        Opcode::Dup => {
                            let v = frame.stack.peek().clone();
                            frame.stack.push(v);
                        }
                        // ---- 数值/比较/属性:helper 可能重入用户代码
                        // (valueOf/getter/Proxy),其间的 frames 结构变化由
                        // epoch 兜底;arm 体逐字对应 step() 的同名 arm
                        // (经 self.top() 重取帧)。 ----
                        Opcode::Add => match self.op_add(modules) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Sub => match self.op_numeric_binary(modules, NumericBinOp::Sub) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Mul => match self.op_numeric_binary(modules, NumericBinOp::Mul) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Inc => match self.op_update(modules, true) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Dec => match self.op_update(modules, false) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::ToNumeric => match self.op_to_numeric(modules) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Eq => match self.op_eq_loose(modules) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::StrictEq => self.cmp(eq_strict),
                        Opcode::Lt => match self.op_compare(modules, OrdDir::Lt) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Le => match self.op_compare(modules, OrdDir::Le) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Gt => match self.op_compare(modules, OrdDir::Gt) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Ge => match self.op_compare(modules, OrdDir::Ge) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::GetProp => {
                            let key = self.top().stack.pop();
                            let obj = self.top().stack.pop();
                            if obj.is_nullish() {
                                break 'fast Some(Err(InterpError::Throw(type_error(
                                    "Cannot read properties of null or undefined (reading property)",
                                ))));
                            }
                            let key = match self.to_property_key_value(modules, key) {
                                Ok(k) => k,
                                Err(e) => break 'fast Some(Err(e)),
                            };
                            // 属性 IC（阶段 9b）：plain + shape + key 指针
                            // 匹配 → 槽位直读；miss 走原路径后 fill。
                            if IC_ENABLED {
                                // 属性 IC（阶段 9b，默认证伪关闭）：plain +
                                // shape + key 指针匹配 → 槽位直读；miss 走原
                                // 路径后 fill。
                                if let Some(value) = ic_load_probe(
                                    module,
                                    frame.func_index,
                                    ins.operand,
                                    &obj,
                                    &key,
                                ) {
                                    self.top().stack.push(value);
                                } else {
                                    let value = match self
                                        .get_property_value(modules, &obj, &key, &obj)
                                    {
                                        Ok(v) => v,
                                        Err(e) => break 'fast Some(Err(e)),
                                    };
                                    ic_fill(
                                        module,
                                        frame.func_index,
                                        ins.operand,
                                        &obj,
                                        &key,
                                        None,
                                    );
                                    self.top().stack.push(value);
                                }
                            } else {
                                let value = match self.get_property_value(modules, &obj, &key, &obj)
                                {
                                    Ok(v) => v,
                                    Err(e) => break 'fast Some(Err(e)),
                                };
                                self.top().stack.push(value);
                            }
                        }
                        Opcode::SetProp | Opcode::SetPropStrict => {
                            let key = self.top().stack.pop();
                            let obj = self.top().stack.pop();
                            let value = self.top().stack.pop();
                            if obj.is_nullish() {
                                break 'fast Some(Err(InterpError::Throw(type_error(
                                    "Cannot set properties of null or undefined (setting property)",
                                ))));
                            }
                            let key = match self.to_property_key_value(modules, key) {
                                Ok(k) => k,
                                Err(e) => break 'fast Some(Err(e)),
                            };
                            // StoreIC：own 可写槽位命中 → 原地写（strict
                            // 语义恒满足：shape 形态恒 TTT Data）。
                            if IC_ENABLED {
                                // StoreIC：态一 own 覆写槽位直写；态二
                                // transition（属性新增）沿既有转移边 push +
                                // 换 shape（构造路径主收益形态）。
                                let before_shape = obj_shape_addr(&obj);
                                if !ic_store_probe(
                                    module,
                                    frame.func_index,
                                    ins.operand,
                                    &obj,
                                    &key,
                                    &value,
                                ) {
                                    let strict = ins.op == Opcode::SetPropStrict || self.step_strict;
                                    let target = match self.to_object(&obj) {
                                        Ok(t) => t,
                                        Err(e) => break 'fast Some(Err(e)),
                                    };
                                    let stored = match self.set_property_value(
                                        modules,
                                        &target,
                                        &key,
                                        value,
                                        &obj,
                                    ) {
                                        Ok(v) => v,
                                        Err(e) => break 'fast Some(Err(e)),
                                    };
                                    if !stored && strict {
                                        break 'fast Some(Err(InterpError::Throw(type_error(
                                            "property assignment failed",
                                        ))));
                                    }
                                    ic_fill(
                                        module,
                                        frame.func_index,
                                        ins.operand,
                                        &obj,
                                        &key,
                                        before_shape,
                                    );
                                }
                            } else {
                                let strict = ins.op == Opcode::SetPropStrict || self.step_strict;
                                let target = match self.to_object(&obj) {
                                    Ok(t) => t,
                                    Err(e) => break 'fast Some(Err(e)),
                                };
                                let stored = match self.set_property_value(
                                    modules,
                                    &target,
                                    &key,
                                    value,
                                    &obj,
                                ) {
                                    Ok(v) => v,
                                    Err(e) => break 'fast Some(Err(e)),
                                };
                                if !stored && strict {
                                    break 'fast Some(Err(InterpError::Throw(type_error(
                                        "property assignment failed",
                                    ))));
                                }
                            }
                        }
                        Opcode::GetMemberRef => {
                            let key = self.top().stack.pop();
                            let obj = self.top().stack.pop();
                            if obj.is_nullish() {
                                break 'fast Some(Err(InterpError::Throw(type_error(
                                    "Cannot read properties of null or undefined (reading property)",
                                ))));
                            }
                            let converted = match self.to_property_key_value(modules, key) {
                                Ok(k) => k,
                                Err(e) => break 'fast Some(Err(e)),
                            };
                            let value = match self.get_property_value(modules, &obj, &converted, &obj)
                            {
                                Ok(v) => v,
                                Err(e) => break 'fast Some(Err(e)),
                            };
                            let slot = ins.operand as usize;
                            if let Err(e) = self.top().locals[slot].set_mutable(converted) {
                                // 已有副作用(用户 toString/getter 都跑过):
                                // 不得让位重执行,必须传播错误。
                                break 'fast Some(Err(binding_error_value(e)));
                            }
                            self.top().stack.push(value);
                        }
                        _ => break 'fast None,
                    }
                    // 执行了一条热指令:帧缓存仍有效(frames 未动),继续。
                }
            };
            let step_result = match fast {
                Some(r) => r,
                None => self.step(modules),
            };
            match step_result {
                Ok(Step::More) => {
                    if self.dispatch_depth == 1 {
                        // Poll GC / deferred requests / finalization every
                        // POLL_INTERVAL instructions instead of every one.
                        // These are TLS reads + counter checks; at 1 poll per
                        // instruction they rival the fastest opcodes. Nursery
                        // accounting still bounds allocation drift between
                        // polls (allocation itself is bounded by the poll
                        // span), and a manual `$262.gc()` request merely
                        // executes up to POLL_INTERVAL instructions later —
                        // unobservable from JS.
                        self.poll_countdown -= 1;
                        if self.poll_countdown == 0 {
                            self.poll_countdown = POLL_INTERVAL;
                            js_runtime::gc::heap::maybe_collect();
                            // 手动 gc(`$262.gc()`/宿主 API)在非安全点
                            // (native 回调链内)发起的延迟请求:此刻 native
                            // 链已返回,代为执行。
                            if js_runtime::gc::heap::take_minor_request() {
                                js_runtime::gc::heap::gc_minor();
                            }
                            if js_runtime::gc::heap::take_gc_request() {
                                js_runtime::gc::heap::gc();
                            }
                            // GC 弱处理可能产生 FinalizationRegistry cleanup 项:
                            // 同样在最外层 opcode 边界触发(native 链都已返回,
                            // 调用 cleanup 回调安全)。空队列检查是纯 TLS 读。
                            self.run_finalization_cleanups(modules);
                        }
                    }
                }
                Ok(done @ (Step::Done(_) | Step::Suspend(_))) => break Ok(done),
                Err(e) => match self.handle_exception(modules, e, 0) {
                    Ok(()) => {}
                    Err(e) => break Err(e),
                },
            }
        };
        self.dispatch_depth -= 1;
        result
    }

    /// 帧热缓存是否命中（`(len, 基址)` 键 + epoch 双校验）。
    #[inline]
    fn step_cache_valid(&self) -> bool {
        let frame_key = (self.frames.len(), self.frames.as_ptr() as usize);
        frame_key == self.step_frame_key && self.step_epoch == self.step_cached_epoch
    }

    /// 帧热缓存的重建（原 step() 序言的缓存段，抽出供 step 与快解释器共用）：
    /// 解析栈顶帧的模块指针 / code 基址 / 长度 / 帧级严格性。键在写回**之前**
    /// 全部就位，中途失败不会留下半新半旧的缓存。
    fn refresh_step_cache(&mut self, modules: &BytecodeGraph<'_>) -> Result<(), InterpError> {
        // 先在借用内取帧级常量;graph 解析需要 `&self`,释放借用后进行。
        let (stored, graph_slot, func_index) = {
            let Some(frame) = self.frames.last_mut() else {
                return Err(InterpError::Internal("step with no active frame".into()));
            };
            (
                frame.stored_module().map(|m| m as *const BytecodeModule),
                frame.graph_slot,
                frame.func_index,
            )
        };
        // Script/eval frames carry their bytecode in `retained_module`
        // (stable across executions); module-graph frames resolve via
        // `graph_slot` against the active graph. 模块指针是帧级常量,
        // 在缓存建立时解析一次。
        let module_ptr: *const BytecodeModule = match stored {
            // SAFETY: the Stored `Rc` lives in `frame.code_source`, which
            // lives in `self.frames`; it outlives this borrow while the
            // frame stays on the stack (frames only grow/shrink at call
            // boundaries, which change the key).
            Some(module) => module,
            None => {
                let Some(slot) = graph_slot else {
                    return Err(InterpError::Internal(
                        "module-graph frame has no active graph slot".into(),
                    ));
                };
                match self.module_ptr(modules, slot) {
                    Some(p) => p,
                    None => {
                        return Err(InterpError::Internal(format!(
                            "frame refers to missing bytecode module {slot}"
                        )))
                    }
                }
            }
        };
        // SAFETY: 同上;`func_index` 帧内恒定,code 基址/长度随之缓存。
        let func = func_ref(unsafe { &*module_ptr }, func_index);
        // 二次借用取帧指针:期间无代码改动 frames,key 未变,非空已证。
        self.step_frame = self.frames.last_mut().unwrap() as *mut CallFrame;
        self.step_module = module_ptr;
        self.step_code = func.code.as_ptr();
        self.step_code_len = func.code.len();
        self.step_strict = func.is_strict || unsafe { &*module_ptr }.is_module;
        self.step_frame_key = (self.frames.len(), self.frames.as_ptr() as usize);
        self.step_cached_epoch = self.step_epoch;
        Ok(())
    }

    /// 触发 GC 弱处理阶段积压的 FinalizationRegistry cleanup 回调
    /// (`CleanupFinalizationRegistry` job 的同步近似:在 opcode 边界执行,
    /// 而非排入微任务队列 —— 时点差异不可被 JS 观察,cleanup 本身时点
    /// 就是不确定的)。同一回调函数收敛为一次调用,收到整批 held values
    /// 数组(spec:一次 job 处理一个 registry 的全部待收集 cell)。
    /// 回调抛出的异常按 spec 是未捕获错误,这里静默丢弃保持宿主简单。
    pub(crate) fn run_finalization_cleanups(&mut self, modules: &BytecodeGraph<'_>) {
        let pending = js_runtime::gc::heap::take_pending_finalizations();
        if pending.is_empty() {
            return;
        }
        // 以回调函数对象地址分组(同一 registry 的 cleanup_callback 同一)。
        let mut groups: Vec<(usize, Value, Vec<Value>)> = Vec::new();
        for (callback, held) in pending {
            let key = callback.as_function().map(|f| f.object.addr()).unwrap_or(0);
            match groups.iter_mut().find(|(k, _, _)| *k == key) {
                Some((_, _, helds)) => helds.push(held),
                None => groups.push((key, callback, vec![held])),
            }
        }
        for (_, callback, helds) in groups {
            let args = vec![make_array(helds, self.array_prototype())];
            let _ = self.call_value(modules, callback, args, Value::undefined());
        }
    }

    /// Try to handle an exception: pop frames (down to `stop_depth`) until one
    /// has an active catch/finally to install; if none, propagate the exception
    /// (return `Err`). `dispatch` uses stop_depth 0; `call_value` uses its
    /// caller-depth target so it never touches the suspended caller frame.
    pub(crate) fn handle_exception(
        &mut self,
        modules: &BytecodeGraph<'_>,
        e: InterpError,
        stop_depth: usize,
    ) -> Result<(), InterpError> {
        let thrown = match e {
            InterpError::Throw(v) => v,
            other => {
                // Internal errors are never catchable. Capture the intact stack
                // once before returning it to the host.
                if self.error_trace.is_empty() {
                    self.error_trace = self
                        .frames
                        .iter()
                        .rev()
                        .filter_map(|frame| {
                            Self::frame_module_ref(modules, frame)
                                .map(|module| runtime_frame(module, frame))
                        })
                        .collect();
                }
                return Err(other);
            }
        };
        while self.frames.len() > stop_depth {
            let handler = self.frames.last_mut().unwrap().try_stack.pop();
            match handler {
                Some(h) => {
                    let frame = self.frames.last_mut().unwrap();
                    if let Some(catch_pc) = h.catch_pc {
                        // A catch handles this propagation. Any frames
                        // accumulated while crossing a native callback no
                        // longer describe an escaping exception.
                        self.error_trace.clear();
                        frame.pc = catch_pc as usize;
                        frame.stack.push(thrown);
                        frame.completion = None;
                        // The catch arm consumed the combined handler, but its
                        // body is still protected by the same finally. Re-arm
                        // a finally-only handler; the compiler emits a matching
                        // TryEnd for normal catch fallthrough.
                        if h.finally_pc.is_some() {
                            frame.try_stack.push(crate::frame::ActiveTry {
                                catch_pc: None,
                                finally_pc: h.finally_pc,
                            });
                        }
                    } else if let Some(finally_pc) = h.finally_pc {
                        frame.pc = finally_pc as usize;
                        frame.completion = Some(Completion::Throw(thrown)); // re-raise after finally
                    }
                    return Ok(());
                }
                None => {
                    let frame = self.frames.last().unwrap();
                    let module = Self::frame_module_ref(modules, frame).ok_or_else(|| {
                        InterpError::Internal(format!(
                            "frame refers to missing bytecode module (graph_slot = {:?})",
                            frame.graph_slot
                        ))
                    })?;
                    if let Some(generator) = frame.generator.clone() {
                        {
                            let mut state = generator.borrow_mut();
                            state.done = true;
                            state.executing = false;
                            state.delegate = None;
                        }
                        let active_promise = frame.async_generator_promise.clone();
                        if let Some(promise) = active_promise {
                            crate::builtins::reject_promise(self, promise.clone(), thrown);
                            self.pop_frame();
                            self.take_active_request(&generator);
                            self.finish_async_generator_request(generator);
                            if let Some(caller) = self.frames.last_mut() {
                                caller.stack.push(Value::object(promise));
                                return Ok(());
                            }
                            return Ok(());
                        }
                    } else if let Some(promise) = frame.async_promise.clone() {
                        crate::builtins::reject_promise(self, promise.clone(), thrown);
                        self.pop_frame();
                        if let Some(caller) = self.frames.last_mut() {
                            caller.stack.push(Value::object(promise));
                            return Ok(());
                        }
                        return Ok(());
                    }
                    self.error_trace.push(runtime_frame(module, frame));
                    self.pop_frame(); // no handler here → unwind to caller
                }
            }
        }
        Err(InterpError::Throw(thrown))
    }

    /// One-instruction outcome of [`Self::step`]: keep going, or the running
    /// frame returned `Value` (the top-level script, in [`Self::dispatch`]).
    pub(crate) fn step(&mut self, modules: &BytecodeGraph<'_>) -> Result<Step, InterpError> {
        // 阶段7(step 热缓存):帧结构键 `(len, 基址)` 自验证 —— 任何
        // push/pop/take 都改变二者之一,不匹配即重新解析(见字段注释的
        // 安全性论证)。命中时序言全部经缓存的帧裸指针直访。
        // 阶段8b:缓存段抽出为 `refresh_step_cache`,与 dispatch 内的快
        // 解释器共用,杜绝两份序言漂移。
        if !self.step_cache_valid() {
            self.refresh_step_cache(modules)?;
        }
        // SAFETY: 键匹配保证 `(len, 基址)` 未变,`buffer[len-1]` 就是当前
        // 帧;缓存写回发生在设置键**之前**,中途失败不会留下半新半旧的
        // 缓存(键不匹配 → 下次全量重建)。裸指针解引用不受 borrow
        // checker 约束,序言内的 `&self`/`&mut self` 调用与本引用无冲突。
        let frame: &mut CallFrame = unsafe { &mut *self.step_frame };
        let frame_realm = frame
            .realm_id
            .ok_or_else(|| InterpError::Internal("active frame has no realm identity".into()))?;
        // 同 realm 的常见情形是一次比较;把判断提到调用外,让
        // activate_realm 的 realm 切换主体(ResolveRealm + 原型重装)
        // 落进 cold 路径,热路径不再为它付调用帧。
        if self.realm_id != frame_realm {
            self.activate_realm(frame_realm)?;
        }
        // Step budget: bound runaway loops so a stuck program surfaces as an
        // `Internal` error instead of hanging the runner. The comparison is
        // sampled every 1024 steps (the counter still counts every step) —
        // the budget is a runaway guard, not a precise meter.
        self.steps = self.steps.saturating_add(1);
        if self.steps & 0x3FF == 0 && self.steps > self.max_steps {
            return Err(InterpError::Internal(
                "step budget exceeded (possible infinite loop)".into(),
            ));
        }
        // A plain `yield` resumes at the following instruction. Apply its
        // completion before fetching that instruction; delegated yields replay
        // `YieldStar`, which consumes the completion itself. The common case
        // (a plain frame with no pending resume) exits on one Option check.
        let plain_resume = if frame.generator.is_some() {
            let delegated = frame
                .generator
                .as_ref()
                .is_some_and(|generator| generator.borrow().delegate.is_some());
            (!delegated)
                .then(|| frame.generator_resume.take())
                .flatten()
        } else {
            None
        };
        if let Some((kind, value)) = plain_resume {
            match kind {
                GeneratorResumeKind::Next => frame.stack.push(value),
                GeneratorResumeKind::Throw => return Err(InterpError::Throw(value)),
                GeneratorResumeKind::Return => return self.route_generator_return(value),
            }
        }
        // Fetch + advance the PC without holding a long-lived borrow. The
        // per-instruction `frame.span` write is DELIBERATELY GONE: error and
        // diagnostics paths recover the span lazily from `pc - 1`
        // (`runtime_frame`), saving a source-map lookup per instruction.
        let pc = frame.pc;
        if pc >= self.step_code_len {
            // Fell off the end of a function without an explicit
            // Return — treat as `return undefined`.
            return Ok(Step::Done(Value::undefined()));
        }
        let ins = unsafe { *self.step_code.add(pc) };
        frame.pc = pc + 1;
        // SAFETY: 帧级常量,缓存建立时已验证。
        let module: &BytecodeModule = unsafe { &*self.step_module };
        let module_index = frame.graph_slot;

        match ins.op {
            Opcode::Nop => {}
            Opcode::EnterDisposableScope => {
                self.top()
                    .disposable_scopes
                    .push(js_runtime::value::DisposableScope::default());
            }
            Opcode::AddDisposableResource => {
                let kind = if ins.operand == 0 {
                    js_runtime::value::DisposeKind::Sync
                } else {
                    js_runtime::value::DisposeKind::Async
                };
                let resource = self.top().stack.peek().clone();
                if let Some(record) = self.add_disposable_resource(modules, &resource, kind)? {
                    self.top()
                        .disposable_scopes
                        .last_mut()
                        .expect("AddDisposableResource outside a DisposableScope")
                        .resources
                        .push(record);
                }
            }
            Opcode::DisposeResources => {
                // Disposal may suspend (async resources) or resume a pending
                // control-flow (`return`/`throw`/`break`/`continue`) after the
                // disposers run.
                return self.dispose_scope(modules);
            }
            Opcode::ArrayPush => {
                let v = self.top().stack.pop();
                let arr = self.top().stack.peek().clone();
                array_append(&arr, v);
            }
            Opcode::ArrayExtend => {
                let src = self.top().stack.pop();
                let arr = self.top().stack.peek().clone();
                let values: Vec<Value> = match src.data() {
                    ValueData::Object(o) => {
                        let b = o.borrow();
                        // Dense arrays spread straight from the element
                        // vector (holes skip); dictionary arrays walk
                        // `properties` as before.
                        if let Some(elements) = b.elements.as_deref() {
                            elements
                                .iter()
                                .filter(|v| !v.is_array_hole())
                                .cloned()
                                .collect()
                        } else {
                            let len = b
                                .properties
                                .get("length")
                                .and_then(|d| match d {
                                    js_runtime::object::PropertyDescriptor::Data {
                                        value,
                                        ..
                                    } => Some(value.clone()),
                                    _ => None,
                                })
                                .and_then(|v| match v.data() {
                                    ValueData::Integer(i) => Some(*i as usize),
                                    ValueData::Number(n) => Some(*n as usize),
                                    _ => None,
                                })
                                .unwrap_or(0);
                            (0..len)
                                .filter_map(|i| {
                                    b.properties.get(&i.to_string()).and_then(|d| match d {
                                        js_runtime::object::PropertyDescriptor::Data {
                                            value,
                                            ..
                                        } => Some(value.clone()),
                                        _ => None,
                                    })
                                })
                                .collect()
                        }
                    }
                    ValueData::String(s) => s
                        .as_str()
                        .chars()
                        .map(|c| Value::string(c.to_string()))
                        .collect(),
                    _ => Vec::new(),
                };
                for v in values {
                    array_append(&arr, v);
                }
            }
            Opcode::GetIterator => {
                let v = self.top().stack.pop();
                let record = self.get_iterator_record(modules, v, false)?;
                self.top().stack.push(iterator_record_value(record));
            }
            Opcode::IterNext => {
                // Legacy single-shot step: pushes the raw `{value, done}` result
                // object. Routed through the shared `iterator_call_next` /
                // `iterator_complete` helpers so `[[Done]]` stays authoritative
                // (the record is marked done the moment a result reports it,
                // and `next` is never re-issued afterwards).
                let record_value = self.top().stack.pop();
                let result = self.iterator_call_next(modules, &record_value)?;
                let done_val = self.iterator_complete(modules, &result)?;
                if is_truthy(&done_val) {
                    self.mark_iter_done(&record_value);
                }
                self.top().stack.push(result);
            }
            // --- destructuring iterator opcodes (Phase 0 frozen contracts) ---
            // ECMA-262 §7.4: IteratorStep / IteratorValue / IteratorToList /
            // IteratorClose, operating on the opaque iterRecord Value pushed by
            // `GetIterator`. `done` is authoritative: once true, no further
            // `next` is issued and `IterClose` becomes a no-op.
            Opcode::IterStep => {
                // `[iterRecord] -> [result | false]`
                let record = self.top().stack.pop();
                match self.iterator_step(modules, &record)? {
                    Some(result) => self.top().stack.push(result),
                    None => self.top().stack.push(Value::boolean(false)),
                }
            }
            Opcode::IterValue => {
                // Frozen contract: `[iterRecord, result] -> [value]`.
                // ECMA-262 IteratorValue: read `result.value` via an observable
                // Get. The iterator record is carried on the stack *only* so
                // that an abrupt completion from the `value` getter can mark
                // `[[Done]]` true before propagating — this prevents a later
                // `IterClose`/`IterCollect` from invoking `return()` in
                // violation of the completion-record rules (an abrupt get is
                // not an iterator-produced completion that should drive close).
                let result = self.top().stack.pop();
                let record = self.top().stack.pop();
                let value = match self.iterator_value(modules, &result) {
                    Ok(v) => v,
                    Err(error) => {
                        // value getter abrupt → set [[Done]] so subsequent close
                        // is a no-op (matching the close-skip completion rule).
                        self.mark_iter_done(&record);
                        return Err(error);
                    }
                };
                self.top().stack.push(value);
            }
            Opcode::IterCollect => {
                // `[iterRecord] -> [array]` — IteratorToList. The opcode owns
                // the record for its duration: because it pops the record on
                // entry, no caller-side handler can close it on an abrupt
                // exit. Abrupt completions from `next` or `value` follow the
                // engine's unified "close-skip" posture (matching IterValue and
                // `iterator_call_next`): `[[Done]]` is set true before the error
                // propagates, so `iterator_close_on_abrupt` becomes a no-op and
                // `return()` is NOT invoked — the original throw wins unchanged.
                let record = self.top().stack.pop();
                let mut collected = Vec::new();
                let collect_result: Result<(), InterpError> = (|| {
                    loop {
                        match self.iterator_step(modules, &record)? {
                            Some(result) => {
                                let value = match self.iterator_value(modules, &result) {
                                    Ok(v) => v,
                                    Err(error) => {
                                        // value getter abrupt → mark done so the
                                        // close below is a no-op (close-skip).
                                        self.mark_iter_done(&record);
                                        return Err(error);
                                    }
                                };
                                collected.push(value);
                            }
                            None => break,
                        }
                    }
                    Ok(())
                })();
                match collect_result {
                    Ok(()) => {
                        self.mark_iter_done(&record);
                        let proto = self.array_prototype();
                        self.top().stack.push(make_array(collected, proto));
                    }
                    Err(error) => {
                        // IfAbruptCloseIterator with the original throw
                        // preserved. `iterator_close_on_abrupt` suppresses any
                        // error raised by `return()` so the original completion
                        // propagates unchanged; with done=true it is a no-op.
                        self.iterator_close_on_abrupt(modules, &record);
                        return Err(error);
                    }
                }
            }
            Opcode::IterClose => {
                // `[iterRecord] -> []` — IteratorClose, completion-aware.
                let record = self.top().stack.pop();
                self.iterator_close(modules, &record, false, Value::undefined())?;
            }
            Opcode::GetAsyncIterator => {
                // `[iterable] -> [iterRecord]` — GetIterator(async): prefer
                // `Symbol.asyncIterator`; else `Symbol.iterator` + an
                // Async-from-Sync wrapper so the body sees a uniform async
                // iterator (`.next()` returns the continuation Promise).
                let v = self.top().stack.pop();
                let record = self.get_iterator_record(modules, v, true)?;
                let record = if record.async_from_sync {
                    self.wrap_async_from_sync(modules, record)?
                } else {
                    record
                };
                self.top().stack.push(iterator_record_value(record));
            }
            Opcode::AsyncIterNext => {
                // `[iterRecord] -> [nextRaw]` — call next, push the raw result
                // (a Promise for a native async iterator / the inline
                // async-from-sync wrapper, or a plain result object). A separate
                // `Await` follows so the suspension goes through the Promise job.
                let record = self.top().stack.pop();
                let raw = self.iterator_call_next_raw(modules, &record)?;
                self.top().stack.push(raw);
            }
            Opcode::AsyncIterComplete => {
                // `[iterRecord, result] -> [result | false]` — validate the
                // (awaited) result is an object, then observe `done`. Output
                // mirrors sync `IterStep` so the compiler branches identically.
                let result = self.top().stack.pop();
                let record = self.top().stack.pop();
                if !result.is_object() {
                    self.mark_iter_done(&record);
                    return Err(InterpError::Throw(type_error(
                        "iterator result is not an object",
                    )));
                }
                let done_val = self.iterator_complete(modules, &result)?;
                if is_truthy(&done_val) {
                    self.mark_iter_done(&record);
                    self.top().stack.push(Value::boolean(false));
                } else {
                    self.top().stack.push(result);
                }
            }
            Opcode::AsyncIterValue => {
                // `[iterRecord, result] -> [value]`. Read `value` via an
                // observable Get; an abrupt getter marks `[[Done]]` so a later
                // close is a no-op. The value is already unwrapped for an
                // async-from-sync iterator (the wrapper's continuation awaited
                // it), so no extra await is needed here.
                let result = self.top().stack.pop();
                let record = self.top().stack.pop();
                let value = match self.iterator_value(modules, &result) {
                    Ok(v) => v,
                    Err(error) => {
                        self.mark_iter_done(&record);
                        return Err(error);
                    }
                };
                self.top().stack.push(value);
            }
            Opcode::AsyncIterClose => {
                // `[iterRecord] -> []` — AsyncIteratorClose, completion-aware;
                // the return() result is AWAITED (replay-on-resume pattern).
                if std::env::var_os("JST_DEBUG_GEN").is_some() {
                    eprintln!("[AsyncIterClose] opcode");
                }
                return self.async_iter_close(modules);
            }
            Opcode::RequireObjectCoercible => {
                // `[value] -> [value]`; throw TypeError on null/undefined.
                let v = self.top().stack.peek().clone();
                if v.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "cannot destructure null or undefined",
                    )));
                }
            }
            Opcode::ObjectKeys => {
                let v = self.top().stack.pop();
                self.ensure_deferred_namespace(modules, &v)?;
                let keys: Vec<String> = match v.data() {
                    ValueData::String(s) => (0..s.len()).map(|i| i.to_string()).collect(),
                    _ if obj_as_object(&v).is_some() => {
                        self.enumerate_object_properties(modules, v)?
                    }
                    _ => Vec::new(),
                };
                let o = js_runtime::object::ObjectData::new_handle();
                {
                    let mut obj = o.borrow_mut();
                    obj.class = "Array";
                    obj.set_is_exotic_array(true);
                    for (i, k) in keys.iter().enumerate() {
                        obj.properties.insert(
                            i.to_string(),
                            js_runtime::object::PropertyDescriptor::data(Value::string(k.clone())),
                        );
                    }
                    obj.insert_string_property(
                        "length".to_string(),
                        js_runtime::object::PropertyDescriptor::data(Value::integer(
                            keys.len() as i32
                        )),
                    );
                }
                self.top().stack.push(Value::object(o));
            }

            // ---- stack / constants ----
            Opcode::LdaUndefined => self.top().stack.push(Value::undefined()),
            Opcode::LdaNull => self.top().stack.push(Value::null()),
            Opcode::LdaTrue => self.top().stack.push(Value::boolean(true)),
            Opcode::LdaFalse => self.top().stack.push(Value::boolean(false)),
            Opcode::LdaConst => {
                let v = module.constants.get(ins.operand).clone();
                self.top().stack.push(v);
            }
            Opcode::LdaFunction => {
                let f = self.function_value(module, module_index, ins.operand as u32)?;
                self.top().stack.push(Value::function(f));
            }
            Opcode::SetFunctionName => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(name) => name.as_str().to_string(),
                    _ => {
                        return Err(InterpError::Internal(
                            "SetFunctionName operand is not a string".into(),
                        ))
                    }
                };
                let mut value = self.top().stack.pop();
                if let Some(mut function) = value.as_function_mut() {
                    function.name = name.clone();
                    function.object.borrow_mut().insert_string_property(
                        "name".into(),
                        PropertyDescriptor::Data {
                            value: Value::string(name),
                            attr: js_runtime::object::Attribute {
                                writable: false,
                                enumerable: false,
                                configurable: true,
                            },
                        },
                    );
                }
                self.top().stack.push(value);
            }
            Opcode::LdaThis => {
                let v = self.current_this()?;
                self.top().stack.push(v);
            }
            Opcode::LdaNewTarget => {
                let value = self
                    .frames
                    .last()
                    .and_then(|frame| frame.new_target.clone())
                    .unwrap_or_else(Value::undefined);
                self.top().stack.push(value);
            }
            Opcode::LdaSuperBase => {
                let base = self.super_base_value()?;
                self.top().stack.push(base);
            }
            Opcode::LdaUpvalue => {
                let v = self.top().upvalues[ins.operand as usize]
                    .get()
                    .map_err(binding_error_value)?;
                self.top().stack.push(v);
            }
            Opcode::StaUpvalue => {
                let v = self.top().stack.pop();
                let strict = self.step_strict;
                self.top().upvalues[ins.operand as usize]
                    .set_mutable_with_strict(v, strict)
                    .map_err(binding_error_value)?;
            }
            Opcode::InitUpvalue => {
                let v = self.top().stack.pop();
                self.top().upvalues[ins.operand as usize]
                    .initialize(v)
                    .map_err(binding_error_value)?;
            }
            Opcode::LdaLocal => {
                let cell = &self.top().locals[ins.operand as usize];
                if let Some(v) = cell.get_inline() {
                    self.top().stack.push(v);
                } else {
                    let v = cell.get().map_err(binding_error_value)?;
                    self.top().stack.push(v);
                }
            }
            Opcode::LdaRestArgs => {
                let values = self
                    .top()
                    .arguments
                    .get(ins.operand as usize..)
                    .unwrap_or_default()
                    .to_vec();
                let array = make_array(values, self.array_prototype());
                self.top().stack.push(array);
            }
            Opcode::StaLocal => {
                let v = self.top().stack.pop();
                let strict = self.step_strict;
                let cell = &self.top().locals[ins.operand as usize];
                if !cell.set_inline_mutable(v.clone()) {
                    cell.set_mutable_with_strict(v, strict)
                        .map_err(binding_error_value)?;
                }
            }
            Opcode::InitLocal => {
                let v = self.top().stack.pop();
                self.top().locals[ins.operand as usize]
                    .initialize(v)
                    .map_err(binding_error_value)?;
            }
            Opcode::RenewLocal => {
                // Mint a fresh binding cell for this slot, replacing the one
                // currently occupying it. The slot index is stable across loop
                // iterations and sibling blocks; only the cell is swapped, so
                // any closure that already captured the previous cell keeps
                // holding it (a Cell is a shared Rc) — exactly the per-iteration
                // fresh-binding semantics for `let` in `for`/`for-in`/`for-of`,
                // and the per-block re-declaration semantics for `let`/`const`.
                let (slot, kind) = js_bytecode::decode_renew_local(ins.operand);
                let frame = self.top();
                let idx = slot as usize;
                if idx >= frame.locals.len() {
                    return Err(InterpError::Throw(type_error(
                        &format!("RenewLocal slot {slot} out of range").as_str(),
                    )));
                }
                let fresh = match kind {
                    js_bytecode::local::BindingKind::Let => {
                        js_runtime::value::Cell::inline_uninitialized(true)
                    }
                    js_bytecode::local::BindingKind::Const => {
                        js_runtime::value::Cell::inline_uninitialized(false)
                    }
                    js_bytecode::local::BindingKind::FunctionName => {
                        js_runtime::value::Cell::inline_uninitialized_immutable(false)
                    }
                    // Var/Parameter: an already-initialized mutable cell. The
                    // compiler does not currently emit RenewLocal for these,
                    // but the opcode honors the kind if it ever does. 阶段
                    // 2b：新 cell 以 Inline 物化（尚未被任何闭包捕获）；
                    // 之后的捕获点负责提升。
                    js_bytecode::local::BindingKind::Var
                    | js_bytecode::local::BindingKind::Parameter => {
                        js_runtime::value::Cell::inline_mutable(Value::undefined())
                    }
                };
                frame.locals[idx] = fresh;
            }
            Opcode::Pop => {
                self.top().stack.pop();
            }
            Opcode::SetCompletionValue => {
                let value = self.top().stack.pop();
                self.top().statement_completion = Some(value);
            }
            Opcode::SetCompletionUndefined => {
                self.top().statement_completion = Some(Value::undefined());
            }
            Opcode::LoadCompletionValue => {
                let value = self
                    .top()
                    .statement_completion
                    .clone()
                    .unwrap_or_else(Value::undefined);
                self.top().stack.push(value);
            }
            Opcode::Dup => {
                let v = self.top().stack.peek().clone();
                self.top().stack.push(v);
            }
            Opcode::Swap => {
                let b = self.top().stack.pop();
                let a = self.top().stack.pop();
                self.top().stack.push(b);
                self.top().stack.push(a);
            }
            Opcode::SetClassHeritage => {
                let mut class = self.top().stack.pop();
                let superclass = self.top().stack.pop();
                if !superclass.is_null()
                    && !superclass
                        .as_function()
                        .is_some_and(|function| function.is_constructor)
                {
                    return Err(InterpError::Throw(type_error(
                        "class extends value is not a constructor or null",
                    )));
                }
                let super_prototype = if superclass.is_null() {
                    Value::null()
                } else {
                    let value = self.get_property_value(
                        modules,
                        &superclass,
                        &Value::string("prototype"),
                        &superclass,
                    )?;
                    if !value.is_null() && !value.is_object() {
                        return Err(InterpError::Throw(type_error(
                            "superclass prototype is not an object or null",
                        )));
                    }
                    value
                };
                if let Some(class_object) = obj_as_object(&class) {
                    // A null heritage changes only the instance prototype
                    // chain. The constructor itself still inherits from
                    // %FunctionPrototype%; an object heritage becomes the
                    // constructor's [[Prototype]].
                    if obj_as_object(&superclass).is_some() {
                        class_object.borrow_mut().proto = Some(superclass.clone());
                    }
                    let class_prototype = class_object
                        .borrow()
                        .properties
                        .get("prototype")
                        .and_then(|descriptor| match descriptor {
                            PropertyDescriptor::Data { value, .. } => Some(value),
                            PropertyDescriptor::Accessor { .. } => None,
                        })
                        .cloned();
                    if let Some(class_prototype) = class_prototype {
                        if let Some(class_prototype) = obj_as_object(&class_prototype) {
                            class_prototype.borrow_mut().proto = Some(super_prototype.clone());
                        }
                    }
                }
                {
                    let mut function = class.as_function_mut().unwrap();
                    function.superclass = Some(Box::new(superclass.clone()));
                    if let Some(initializer) = function.instance_initializer.as_deref_mut() {
                        if let Some(mut initializer) = initializer.as_function_mut() {
                            initializer.superclass = Some(Box::new(superclass));
                        }
                    }
                }
                refresh_function_prototype_constructor(&class);
                self.top().stack.push(class);
            }
            Opcode::SetClassInstanceInitializer => {
                let mut initializer = self.top().stack.pop();
                let mut class = self.top().stack.pop();
                let class_brands = class
                    .as_function()
                    .map(|function| function.private_brands.clone())
                    .ok_or_else(|| {
                        InterpError::Internal(
                            "class instance initializer target is not a function".into(),
                        )
                    })?;
                {
                    let mut initializer_function = initializer.as_function_mut().ok_or_else(|| {
                        InterpError::Internal("class instance initializer is not a function".into())
                    })?;
                    initializer_function.private_brands.extend(class_brands);
                    initializer_function.class_field_keys =
                        class.as_function().unwrap().class_field_keys.clone();
                    initializer_function.home_object =
                        Some(Box::new(get_property(&class, &Value::string("prototype"))));
                }
                class.as_function_mut().unwrap().instance_initializer = Some(Box::new(initializer));
                refresh_function_prototype_constructor(&class);
                self.top().stack.push(class);
            }
            Opcode::DefineClassFieldKey => {
                let key = self.top().stack.pop();
                let class = self.top().stack.pop();
                let key = self.to_property_key_value(modules, key)?;
                {
                    let function = class.as_function().ok_or_else(|| {
                        InterpError::Internal("computed class key target is not a function".into())
                    })?;
                    function.class_field_keys.borrow_mut().push(key);
                }
                self.top().stack.push(class);
            }
            Opcode::LoadClassFieldKey => {
                let key = self
                    .frames
                    .last()
                    .unwrap()
                    .class_field_keys
                    .as_ref()
                    .and_then(|keys| keys.borrow().get(ins.operand as usize).cloned())
                    .ok_or_else(|| {
                        InterpError::Internal(format!(
                            "computed class key {} was not initialized",
                            ins.operand
                        ))
                    })?;
                self.top().stack.push(key);
            }
            Opcode::ActivateClassPrivateEnvironment => {
                let brands = self
                    .top()
                    .stack
                    .peek()
                    .as_function()
                    .ok_or_else(|| {
                        InterpError::Internal(
                            "class private environment target is not a function".into(),
                        )
                    })?
                    .private_brands
                    .clone();
                let frame = self.top();
                frame
                    .private_environment_stack
                    .push(frame.private_brands.clone());
                frame.private_brands.extend(brands);
            }
            Opcode::DeactivateClassPrivateEnvironment => {
                let previous = self.top().private_environment_stack.pop().ok_or_else(|| {
                    InterpError::Internal("class private environment stack is unbalanced".into())
                })?;
                self.top().private_brands = previous;
            }

            // ---- arithmetic / binary (all route through shared ToPrimitive) ----
            Opcode::Add => self.op_add(modules)?,
            Opcode::Sub => self.op_numeric_binary(modules, NumericBinOp::Sub)?,
            Opcode::ToNumeric => self.op_to_numeric(modules)?,
            Opcode::ToString => self.op_to_string(modules)?,
            Opcode::Inc => self.op_update(modules, true)?,
            Opcode::Dec => self.op_update(modules, false)?,
            Opcode::Mul => self.op_numeric_binary(modules, NumericBinOp::Mul)?,
            Opcode::Div => self.op_numeric_binary(modules, NumericBinOp::Div)?,
            Opcode::Mod => self.op_numeric_binary(modules, NumericBinOp::Mod)?,
            Opcode::Exp => self.op_numeric_binary(modules, NumericBinOp::Exp)?,
            Opcode::BitAnd => self.op_numeric_binary(modules, NumericBinOp::BitAnd)?,
            Opcode::BitOr => self.op_numeric_binary(modules, NumericBinOp::BitOr)?,
            Opcode::BitXor => self.op_numeric_binary(modules, NumericBinOp::BitXor)?,
            Opcode::Shl => self.op_numeric_binary(modules, NumericBinOp::Shl)?,
            Opcode::Shr => self.op_numeric_binary(modules, NumericBinOp::Shr)?,
            Opcode::Ushr => self.op_numeric_binary(modules, NumericBinOp::Ushr)?,

            // ---- comparison ----
            Opcode::Eq => self.op_eq_loose(modules)?,
            Opcode::StrictEq => self.cmp(eq_strict),
            Opcode::Lt => self.op_compare(modules, OrdDir::Lt)?,
            Opcode::Le => self.op_compare(modules, OrdDir::Le)?,
            Opcode::Gt => self.op_compare(modules, OrdDir::Gt)?,
            Opcode::Ge => self.op_compare(modules, OrdDir::Ge)?,
            Opcode::Instanceof => {
                let b = self.top().stack.pop();
                let a = self.top().stack.pop();
                let result = self.instanceof_operator(modules, &a, &b)?;
                self.top().stack.push(Value::boolean(result));
            }
            Opcode::In => {
                let object = self.top().stack.pop();
                let key = self.top().stack.pop();
                if !is_object_value(&object) {
                    return Err(InterpError::Throw(type_error(
                        "right-hand side of 'in' is not an object",
                    )));
                }
                // ToPropertyKey runs as part of HasProperty, i.e. AFTER the
                // right-hand side is type-checked (§13.10.2).
                let key = self.to_property_key_value(modules, key)?;
                let result = self.has_property_observable(modules, &object, &key)?;
                self.top().stack.push(Value::boolean(result));
            }

            // ---- unary ----
            Opcode::Neg => self.op_numeric_unary(modules, UnaryOp::Neg)?,
            Opcode::Pos => self.op_numeric_unary(modules, UnaryOp::Pos)?,
            Opcode::Not => {
                let b = is_falsy(&self.top().stack.pop());
                self.top().stack.push(Value::boolean(b));
            }
            Opcode::BitNot => self.op_numeric_unary(modules, UnaryOp::BitNot)?,
            Opcode::Typeof => self.unary(typeof_),
            Opcode::Void => {
                self.top().stack.pop();
                self.top().stack.push(Value::undefined());
            }

            // ---- globals ----
            Opcode::GetGlobal => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                // GlobalEnvironmentRecord.HasBinding: the Declarative sub-record
                // (`global_lexical`, top-level let/const/class) shadows the
                // Object sub-record (global object properties) and the intrinsics
                // cache. A TDZ cell here surfaces ReferenceError via `Cell::get`.
                if let Some(cell) = self.dynamic_binding_cell(name) {
                    let value = cell.get().map_err(binding_error_value)?;
                    self.top().stack.push(value);
                    return Ok(Step::More);
                }
                let lexical_cell = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => self.global_lexical_cell_cached(s),
                    _ => None,
                };
                let (binding, global_object) = {
                    let realm = self.ctx.realm.borrow();
                    let binding = realm.globals.get(name).cloned();
                    let global_object = realm.global_object.clone();
                    (binding, global_object)
                };
                let v = if let Some(cell) = lexical_cell {
                    cell.get().map_err(binding_error_value)?
                } else {
                    // A user assignment (`globalThis.eval = 5`, or a sloppy
                    // implicit global) writes an OWN property on the global
                    // object; that MUST shadow the intrinsics cache, otherwise
                    // `eval = 5` is silently ignored (GetGlobal returns the
                    // native function from `realm.globals`). So consult the
                    // global object FIRST, falling back to intrinsics only when
                    // no own/inherited property exists.
                    //
                    // The global object is an ordinary object (never a Proxy/
                    // TypedArray/arguments receiver), so an OWN Data hit is
                    // answerable with a single borrow — skipping
                    // `get_property_string_checked`'s builtin-method table
                    // scan and exotic exclusions. Accessor/proto/intrinsic
                    // lookups keep the full path below.
                    let own_data = {
                        let global = global_object.borrow();
                        match global.properties.get(name) {
                            Some(PropertyDescriptor::Data { value, .. }) => Some(value.clone()),
                            _ => None,
                        }
                    };
                    if let Some(value) = own_data {
                        value
                    } else {
                        let global = Value::object(global_object);
                        if let Some(value) =
                            get_property_string_checked(&global, name)
                                .map_err(binding_error_value)?
                        {
                            value
                        } else {
                            binding.ok_or_else(|| {
                                InterpError::Throw(crate::builtins::error_ctor(
                                    &Value::undefined(),
                                    &[Value::string(format!("{name} is not defined"))],
                                    "ReferenceError",
                                ))
                            })?
                        }
                    }
                };
                self.top().stack.push(v);
            }
            Opcode::GetGlobalObject => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let global_handle = self.ctx.realm.borrow().global_object.clone();
                let own_data = {
                    let global = global_handle.borrow();
                    match global.properties.get(name) {
                        Some(PropertyDescriptor::Data { value, .. }) => Some(value.clone()),
                        _ => None,
                    }
                };
                let value = if let Some(value) = own_data {
                    value
                } else {
                    // A deletable eval binding may have disappeared, or user
                    // code may have replaced the descriptor with an accessor.
                    // Preserve the full observable [[Get]] behavior in either
                    // case; only the stable own-data case is specialized.
                    let global = Value::object(global_handle);
                    let key = Value::string(name);
                    if !self.has_property_observable(modules, &global, &key)? {
                        return Err(InterpError::Throw(crate::builtins::error_ctor(
                            &Value::undefined(),
                            &[Value::string(format!("{name} is not defined"))],
                            "ReferenceError",
                        )));
                    }
                    self.get_property_value(modules, &global, &key, &global)?
                };
                self.top().stack.push(value);
            }
            Opcode::TypeofGlobal => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                // GlobalEnvironmentRecord.HasBinding: the Declarative sub-record
                // (`global_lexical`, a cross-Script top-level `let`/`const`/
                // `class`) shadows the intrinsics cache and the global object.
                // `typeof` of a TDZ lexical binding STILL throws ReferenceError
                // (GetValue on a resolved-but-uninitialized reference throws —
                // `typeof` suppresses ReferenceError only for an UNRESOLVABLE
                // reference, not a TDZ one). Only a name absent from BOTH
                // sub-records yields "undefined".
                if let Some(cell) = self.dynamic_binding_cell(name) {
                    let value = cell.get().map_err(binding_error_value)?;
                    self.top().stack.push(typeof_(value));
                    return Ok(Step::More);
                }
                let lexical_cell = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => self.global_lexical_cell_cached(s),
                    _ => None,
                };
                let (intrinsic, global_object) = {
                    let realm = self.ctx.realm.borrow();
                    let intrinsic = realm.globals.get(name).cloned();
                    let global_object = realm.global_object.clone();
                    (intrinsic, global_object)
                };
                let value = if let Some(cell) = lexical_cell {
                    Some(cell.get().map_err(binding_error_value)?)
                } else {
                    let global = Value::object(global_object);
                    let key = Value::string(name);
                    if has_property(&global, &key) {
                        Some(self.get_property_value(modules, &global, &key, &global)?)
                    } else {
                        intrinsic
                    }
                };
                self.top().stack.push(match value {
                    Some(value) => typeof_(value),
                    None => Value::string("undefined"),
                });
            }
            Opcode::SetGlobal => {
                let v = self.top().stack.pop();
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let strict = {
                    let frame = self.top();
                    func_ref(module, frame.func_index).is_strict
                } || module.is_module;
                // A top-level lexical binding (`global_lexical`) takes the
                // assignment through its cell: `let` accepts, `const` rejects
                // (TypeError), TDZ rejects (ReferenceError). This covers a
                // global-lexical reference that resolved to `Global` at compile
                // time — e.g. inside an eval body or a nested function referring
                // to a Script-top-level `let`/`const`. Only when the name is NOT
                // a global lexical does the assignment target the global object
                // property (a `var`, or a sloppy implicit global).
                if let Some(cell) = self.dynamic_binding_cell(name) {
                    cell.set_mutable_with_strict(v, strict)
                        .map_err(binding_error_value)?;
                    return Ok(Step::More);
                }
                let lexical_cell = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => self.global_lexical_cell_cached(s),
                    _ => None,
                };
                if let Some(cell) = lexical_cell {
                    cell.set_mutable_with_strict(v, strict)
                        .map_err(binding_error_value)?;
                } else {
                    // PutValue on a global object property: [[Set]] respects the
                    // property's attributes. A non-writable data property (the
                    // restricted globals NaN/Infinity/undefined, or any frozen/
                    // non-writable property) rejects the write —
                    // `set_property_checked` returns false. ECMA-262 6.2.6.2
                    // PutValue: in strict mode the rejection throws TypeError;
                    // in sloppy mode it silently no-ops (so `NaN = 1` leaves NaN
                    // as NaN). A previously-absent name creates a new sloppy
                    // implicit global property (returns true). NOTE: a strict
                    // unresolvable name still slips through here as an implicit
                    // global — that is the separate identifier-Reference timing
                    // fix (step 2), not the restricted-global descriptor.
                    //
                    // An OWN writable Data property (the steady state of every
                    // declared `var`/function global) is updated in place with
                    // one borrow; accessors, read-only, deleted and new names
                    // keep the full path below.
                    let global_handle = self.ctx.realm.borrow().global_object.clone();
                    let directly_written = {
                        let mut global = global_handle.borrow_mut();
                        match global.properties.get_mut(name) {
                            Some(PropertyDescriptor::Data { value: slot, attr })
                                if attr.writable =>
                            {
                                *slot = v.clone();
                                true
                            }
                            _ => false,
                        }
                    };
                    if !directly_written {
                        let global = Value::object(global_handle);
                        let wrote = set_property_string_checked(&global, name, v);
                        if !wrote && strict {
                            let message = format!("Cannot assign to read only property '{name}'");
                            return Err(InterpError::Throw(type_error(&message)));
                        }
                    }
                }
            }
            Opcode::SetGlobalObject => {
                let value = self.top().stack.pop();
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let global_handle = self.ctx.realm.borrow().global_object.clone();
                let directly_written = {
                    let mut global = global_handle.borrow_mut();
                    match global.properties.get_mut(name) {
                        Some(PropertyDescriptor::Data { value: slot, attr }) if attr.writable => {
                            *slot = value.clone();
                            true
                        }
                        _ => false,
                    }
                };
                if !directly_written {
                    // Accessors, non-writable descriptors and a deleted eval
                    // binding retain ordinary [[Set]] semantics. A Script var
                    // cannot be deleted, so its steady state stays above.
                    let global = Value::object(global_handle);
                    let strict = {
                        let frame = self.top();
                        func_ref(module, frame.func_index).is_strict
                    } || module.is_module;
                    let written = self.set_property_value(
                        modules,
                        &global,
                        &Value::string(name),
                        value,
                        &global,
                    )?;
                    if !written && strict {
                        return Err(InterpError::Throw(type_error(&format!(
                            "Cannot assign to read only property '{name}'"
                        ))));
                    }
                }
            }
            Opcode::GetGlobalLexical => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let cell = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => self.global_lexical_cell_cached(s),
                    _ => None,
                };
                let cell = cell.ok_or_else(|| {
                    InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    ))
                })?;
                let v = cell.get().map_err(binding_error_value)?;
                self.top().stack.push(v);
            }
            Opcode::SetGlobalLexical => {
                let value = self.top().stack.pop();
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let cell = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => self.global_lexical_cell_cached(s),
                    _ => None,
                };
                let cell = cell.ok_or_else(|| {
                    InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    ))
                })?;
                // SetMutableBinding: `let` accepts, `const`/TDZ reject through
                // the cell's own rules.
                let strict = {
                    let frame = self.top();
                    func_ref(module, frame.func_index).is_strict
                } || module.is_module;
                cell.set_mutable_with_strict(value, strict)
                    .map_err(binding_error_value)?;
            }
            Opcode::InitGlobalLexical => {
                let value = self.top().stack.pop();
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let cell = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => self.global_lexical_cell_cached(s),
                    _ => None,
                };
                let cell = cell.ok_or_else(|| {
                    InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(format!("{name} is not defined"))],
                        "ReferenceError",
                    ))
                })?;
                // InitializeBinding: the one-shot write that finalizes a
                // `let`/`const`/`class` initializer. `const` accepts exactly one.
                cell.initialize(value).map_err(binding_error_value)?;
            }
            Opcode::EnterWith => {
                let value = self.top().stack.pop();
                let object = self.to_object(&value)?;
                self.top().with_environments.push(object);
            }
            Opcode::LeaveWith => {
                self.top().with_environments.pop().ok_or_else(|| {
                    InterpError::Internal("unbalanced object Environment Record".into())
                })?;
            }
            Opcode::GetName | Opcode::TypeofName => {
                let name = constant_string(module, ins.operand);
                let value = if let Some(object) = self.with_binding_object(modules, &name)? {
                    let strict = {
                        let frame = self.frames.last().expect("active frame");
                        func_ref(module, frame.func_index).is_strict || module.is_module
                    };
                    self.get_binding_reference_value(
                        modules,
                        &BindingReference::Object {
                            base: object,
                            name: name.clone(),
                            strict,
                        },
                    )?
                } else {
                    match self.static_name_value(module, &name) {
                        Ok(value) => value,
                        Err(error) if ins.op == Opcode::TypeofName => {
                            let _ = error;
                            Value::undefined()
                        }
                        Err(error) => return Err(error),
                    }
                };
                self.top().stack.push(if ins.op == Opcode::TypeofName {
                    typeof_(value)
                } else {
                    value
                });
            }
            Opcode::GetNameForCall => {
                let name = constant_string(module, ins.operand);
                let (this_value, function) = self.resolve_name_for_call(modules, module, name)?;
                self.top().stack.push(this_value);
                self.top().stack.push(function);
            }
            Opcode::SetName | Opcode::SetNameStrict => {
                let value = self.top().stack.pop();
                let name = constant_string(module, ins.operand);
                let force_strict = ins.op == Opcode::SetNameStrict;
                if let Some(object) = self.with_binding_object(modules, &name)? {
                    let strict = {
                        let frame = self.frames.last().expect("active frame");
                        force_strict
                            || func_ref(module, frame.func_index).is_strict
                            || module.is_module
                    };
                    self.put_binding_reference_value(
                        modules,
                        BindingReference::Object {
                            base: object,
                            name,
                            strict,
                        },
                        value,
                    )?;
                } else {
                    self.set_static_name(module, &name, value, force_strict)?;
                }
            }
            Opcode::PrepareNameRef | Opcode::PrepareNameRefStrict => {
                let name = match self.top().stack.pop().data() {
                    ValueData::String(name) => name.as_str().to_string(),
                    _ => {
                        return Err(InterpError::Internal(
                            "PrepareNameRef expected a string constant".into(),
                        ))
                    }
                };
                let reference = self.resolve_binding_reference(
                    modules,
                    module,
                    &name,
                    ins.op == Opcode::PrepareNameRefStrict,
                )?;
                self.top().binding_references.insert(ins.operand, reference);
            }
            Opcode::GetNameRef => {
                let reference = self
                    .top()
                    .binding_references
                    .get(&ins.operand)
                    .cloned()
                    .ok_or_else(|| {
                        InterpError::Internal("prepared identifier Reference is missing".into())
                    })?;
                let value = self.get_binding_reference_value(modules, &reference)?;
                self.top().stack.push(value);
            }
            Opcode::PutNameRef => {
                let value = self.top().stack.pop();
                let reference = self
                    .top()
                    .binding_references
                    .remove(&ins.operand)
                    .ok_or_else(|| {
                        InterpError::Internal("prepared identifier Reference is missing".into())
                    })?;
                self.put_binding_reference_value(modules, reference, value)?;
            }
            Opcode::DeleteName => {
                let name = constant_string(module, ins.operand);
                let deleted = if let Some(object) = self.with_binding_object(modules, &name)? {
                    delete_property(&object, &Value::string(name.as_str()))
                } else {
                    self.delete_static_name(module, &name)
                };
                self.top().stack.push(Value::boolean(deleted));
            }
            Opcode::DeleteGlobal => {
                let name = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.as_str().to_string(),
                    _ => String::new(),
                };
                if let Some(deleted) = self.delete_dynamic_binding(&name) {
                    self.top().stack.push(Value::boolean(deleted));
                    return Ok(Step::More);
                }
                let deleted = self.delete_global_object_binding(&name);
                self.top().stack.push(Value::boolean(deleted));
            }

            // ---- control flow ----
            Opcode::Jump => {
                self.top().pc = ins.operand as usize;
            }
            Opcode::AbruptJump => {
                let spec =
                    func_ref(module, self.top().func_index).abrupt_jumps[ins.operand as usize];
                // An abrupt completion originating inside a finally replaces
                // the completion that entered that finally.
                self.top().completion = None;
                self.continue_abrupt_jump(spec.target_pc as usize, spec.handler_count)?;
            }
            Opcode::JumpIfTrue => {
                let v = self.top().stack.pop();
                if is_truthy(&v) {
                    self.top().pc = ins.operand as usize;
                }
            }
            Opcode::JumpIfFalse => {
                let v = self.top().stack.pop();
                if is_falsy(&v) {
                    self.top().pc = ins.operand as usize;
                }
            }
            Opcode::JumpIfNullish => {
                let value = self.top().stack.pop();
                if value.is_nullish() {
                    self.top().pc = ins.operand as usize;
                }
            }
            Opcode::Return => {
                let ret = self.frames.last_mut().unwrap().stack.pop();
                // If this return crosses an active `finally`, defer completion:
                // pop the handler (its obligation is now satisfied), install a
                // Return completion and jump to the finally block. The finally's
                // `FinallyEnd` re-runs this logic for any remaining (outer)
                // finally. A `return` inside a `catch` clause is already past
                // the matching `TryEnd`, so only finally handlers still on the
                // stack intercept it (ECMA-262 §14.1.1). Popping the handler
                // here is what lets nested finallies unwind one per block
                // instead of looping on the same one.
                let finally_pc = self
                    .frames
                    .last()
                    .and_then(|f| f.try_stack.last())
                    .and_then(|h| h.finally_pc);
                if let Some(finally_pc) = finally_pc {
                    let frame = self.frames.last_mut().unwrap();
                    frame.try_stack.pop();
                    frame.completion = Some(Completion::Return(ret));
                    frame.pc = finally_pc as usize;
                } else {
                    return self.complete_return(modules, ret);
                }
            }
            Opcode::Throw => {
                let v = self.top().stack.pop();
                return Err(InterpError::Throw(v));
            }
            Opcode::ThrowCallTarget => {
                return Err(InterpError::Throw(
                    crate::builtins::reference_error_value(
                        "Invalid left-hand side in assignment",
                    ),
                ));
            }
            Opcode::TryBegin => {
                let idx = self.top().func_index;
                let spec = func_ref(module, idx).handlers[ins.operand as usize];
                self.top().try_stack.push(crate::frame::ActiveTry {
                    catch_pc: spec.catch_pc,
                    finally_pc: spec.finally_pc,
                });
            }
            Opcode::TryEnd => {
                self.top().try_stack.pop();
            }
            Opcode::FinallyEnd => {
                // Consume the pending completion. An abrupt `throw` (or uncaught
                // exception that crossed the finally) re-raises; an abrupt
                // `return` completes the return, visiting any remaining outer
                // finally first (popping its handler as we enter, exactly as
                // `Opcode::Return` does). With no pending completion the block
                // fell through normally.
                match self.top().completion.take() {
                    Some(Completion::Throw(v)) => return Err(InterpError::Throw(v)),
                    Some(Completion::Return(v)) => {
                        let finally_pc = self
                            .frames
                            .last()
                            .and_then(|f| f.try_stack.last())
                            .and_then(|h| h.finally_pc);
                        if let Some(finally_pc) = finally_pc {
                            let frame = self.frames.last_mut().unwrap();
                            frame.try_stack.pop();
                            frame.completion = Some(Completion::Return(v));
                            frame.pc = finally_pc as usize;
                        } else {
                            return self.complete_return(modules, v);
                        }
                    }
                    Some(Completion::Jump {
                        target_pc,
                        remaining_handlers,
                    }) => {
                        self.continue_abrupt_jump(target_pc, remaining_handlers)?;
                    }
                    None => {}
                }
            }
            Opcode::Yield => {
                let yielded = self.frames.last_mut().unwrap().stack.pop();
                let is_async = self
                    .frames
                    .last()
                    .and_then(|f| f.generator.clone())
                    .is_some_and(|g| g.borrow().is_async);
                if is_async {
                    // AsyncGeneratorYield: await the value. The reaction
                    // completes the active request on fulfillment; the body
                    // stays suspended at the yield until the next request.
                    return self.suspend_generator(
                        modules,
                        yielded,
                        false,
                        SuspendYield::AsyncAwait(
                            js_runtime::value::AsyncGeneratorAwaitSite::YieldValue,
                        ),
                    );
                }
                return self.suspend_generator(modules, yielded, false, SuspendYield::Sync);
            }
            Opcode::YieldStar => return self.step_yield_star(modules),
            Opcode::Await => {
                let awaited = self.top().stack.pop();
                return self.suspend_async_await(modules, awaited, true, AsyncAwaitSite::Plain);
            }
            Opcode::AsyncGeneratorAwaitReturn => {
                let awaited = self.top().stack.pop();
                return self.suspend_generator(
                    modules,
                    awaited,
                    false,
                    SuspendYield::AsyncAwait(
                        js_runtime::value::AsyncGeneratorAwaitSite::ReturnExpression,
                    ),
                );
            }

            // ---- calls ----
            Opcode::Call => {
                let (callee, args) = pop_args(self, ins.operand);
                self.invoke(modules, callee, args, Value::undefined(), false, None)?;
            }
            Opcode::CallWithArgumentList | Opcode::CallDirectEvalWithArgumentList => {
                let arguments = self.top().stack.pop();
                let args = argument_list_values(&arguments)?;
                let callee = self.top().stack.pop();
                let intrinsic_eval = ins.op == Opcode::CallDirectEvalWithArgumentList
                    && self.is_current_realm_eval(&callee);
                if intrinsic_eval {
                    let input = args.into_iter().next().unwrap_or_else(Value::undefined);
                    let site_pc = self.top().pc.saturating_sub(1) as u32;
                    let value = self.eval_value(modules, input, true, Some(site_pc))?;
                    self.top().stack.push(value);
                } else {
                    self.invoke(modules, callee, args, Value::undefined(), false, None)?;
                }
            }
            Opcode::CallDirectEval => {
                let (callee, args) = pop_args(self, ins.operand);
                let intrinsic_eval = self.is_current_realm_eval(&callee);
                if intrinsic_eval {
                    let input = args.into_iter().next().unwrap_or_else(Value::undefined);
                    let site_pc = self.top().pc.saturating_sub(1) as u32;
                    let value = self.eval_value(modules, input, true, Some(site_pc))?;
                    self.top().stack.push(value);
                } else {
                    self.invoke(modules, callee, args, Value::undefined(), false, None)?;
                }
            }
            Opcode::CallMethod => {
                // Stack: [obj, fn, args...]
                let (args, this, callee) = {
                    let n = ins.operand as usize;
                    let frame = self.frames.last_mut().unwrap();
                    let mut a: Vec<Value> = (0..n).map(|_| frame.stack.pop()).collect();
                    a.reverse();
                    let mut callee = frame.stack.pop();
                    let this = frame.stack.pop();
                    // 先在 Ref 存活期间把 receiver 的类上下文 clone 出来再
                    // RefMut callee:`X.call.call(...)` 中 this 与 callee 可以
                    // 是同一个函数,同时持有 Ref + RefMut 会 panic。
                    let receiver_ctx = this.as_function().map(|receiver| {
                        (
                            receiver.private_brands.clone(),
                            receiver.class_field_keys.clone(),
                            receiver.superclass.clone(),
                        )
                    });
                    if let (Some((brands, keys, superclass)), Some(mut target)) =
                        (receiver_ctx, callee.as_function_mut())
                    {
                        for (&class_id, &brand) in &brands {
                            target.private_brands.insert(class_id, brand);
                        }
                        target.class_field_keys = keys;
                        target.superclass = superclass;
                        if matches!(
                            target.name.as_str(),
                            "<class-static-initializer>" | "<class-static-block>"
                        ) {
                            target.home_object = Some(Box::new(this.clone()));
                        }
                    }
                    (a, this, callee)
                };
                self.invoke(modules, callee, args, this, false, None)?;
            }
            Opcode::CallMethodWithArgumentList => {
                let arguments = self.top().stack.pop();
                let args = argument_list_values(&arguments)?;
                let mut callee = self.top().stack.pop();
                let this = self.top().stack.pop();
                inherit_method_context(&this, &mut callee);
                self.invoke(modules, callee, args, this, false, None)?;
            }
            Opcode::PrepareSuperCall => {
                let frame = self.frames.last().expect("active constructor frame");
                let new_target = frame.new_target.clone().ok_or_else(|| {
                    InterpError::Throw(crate::builtins::error_ctor(
                        &Value::undefined(),
                        &[Value::string(
                            "super() called outside a constructor invocation",
                        )],
                        "ReferenceError",
                    ))
                })?;
                let superclass = frame
                    .constructor
                    .as_ref()
                    .and_then(obj_as_object)
                    .and_then(|constructor| constructor.borrow().proto.clone())
                    .unwrap_or_else(Value::null);
                self.top().stack.push(new_target);
                self.top().stack.push(superclass);
            }
            Opcode::CallSuper | Opcode::CallSuperWithArgumentList => {
                let args = if ins.op == Opcode::CallSuperWithArgumentList {
                    let arguments = self.top().stack.pop();
                    argument_list_values(&arguments)?
                } else if ins.operand == u16::MAX {
                    self.frames.last().unwrap().arguments.clone()
                } else {
                    let count = ins.operand as usize;
                    let mut args: Vec<_> = (0..count).map(|_| self.top().stack.pop()).collect();
                    args.reverse();
                    args
                };
                let superclass = self.top().stack.pop();
                let new_target = self.top().stack.pop();
                let derived_constructor = self
                    .frames
                    .last()
                    .and_then(|frame| frame.constructor.clone());
                let super_base = get_property(&superclass, &Value::string("prototype"));
                let result = self.construct_value(modules, superclass, args, new_target)?;
                let effective_this = result.clone();
                // Evaluate `super()` in spec order: Construct may run even on
                // a repeated call, but BindThisValue is one-shot and MUST
                // precede InitializeInstanceElements. Consequently a second
                // `super()` throws before fields run again, while field
                // initializers and arrows invoked from them already observe
                // the initialized derived-constructor `this` binding.
                // BindThisValue 必须写穿帧上的原 cell。不能 clone：阶段 3a
                // 起 this_binding 可能是 Inline 形态，clone 是分离副本，
                // 写副本会让帧上的绑定永远留在 TDZ（`new` 派生构造器必炸）。
                // Shared 形态下 clone 恰好共享同一 Gc 单元，掩盖了这个写穿
                // 依赖 —— Inline 化后必须就地借用初始化。
                {
                    let frame = self.frames.last().unwrap();
                    let this_binding = frame
                        .captured_this
                        .as_ref()
                        .unwrap_or(&frame.this_binding);
                    this_binding
                        .initialize(effective_this.clone())
                        .map_err(|_| {
                            InterpError::Throw(crate::builtins::error_ctor(
                                &Value::undefined(),
                                &[Value::string("this binding is already initialized")],
                                "ReferenceError",
                            ))
                        })?;
                }
                {
                    let frame = self.frames.last_mut().unwrap();
                    frame.super_base = Some(super_base);
                    frame.this = effective_this.clone();
                }
                if let Some(constructor) = derived_constructor {
                    self.initialize_instance_elements(modules, &constructor, &effective_this)?;
                }
                let frame = self.frames.last_mut().unwrap();
                frame.stack.push(result);
            }
            Opcode::SetSuperProp => {
                let key = self.top().stack.pop();
                let receiver = self.top().stack.pop();
                let base = self.top().stack.pop();
                let value = self.top().stack.pop();
                // GetValue/PutValue perform ToObject(base) before converting a
                // raw [[ReferencedName]]. A null super base therefore throws
                // before any observable key conversion.
                if base.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "cannot set a property through a null super base",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                let wrote = self.set_property_value(modules, &base, &key, value, &receiver)?;
                let strict = {
                    let frame = self.top();
                    func_ref(module, frame.func_index).is_strict
                } || module.is_module;
                if !wrote && strict {
                    return Err(InterpError::Throw(type_error(
                        "super property assignment failed",
                    )));
                }
            }
            Opcode::GetSuperProp => {
                let key = self.top().stack.pop();
                let receiver = self.top().stack.pop();
                let base = self.top().stack.pop();
                if base.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "cannot read a property through a null super base",
                    )));
                }
                let converted = self.to_property_key_value(modules, key)?;
                let value = self.get_property_value(modules, &base, &converted, &receiver)?;
                self.top().locals[ins.operand as usize]
                    .set_mutable(converted)
                    .map_err(binding_error_value)?;
                self.top().stack.push(value);
            }
            Opcode::NewObject => {
                let o = js_runtime::object::ObjectData::new_handle();
                o.borrow_mut().proto = self.object_prototype();
                self.top().stack.push(Value::object(o));
            }
            Opcode::NewRegex => {
                // Constant holds exact UTF-16
                // "<pattern-code-unit-length>:<pattern><flags>".
                let combined = match module.constants.get(ins.operand).data() {
                    ValueData::String(s) => s.clone(),
                    _ => js_runtime::value::JsString::default(),
                };
                let colon = combined
                    .code_units()
                    .iter()
                    .position(|unit| *unit == ':' as u16)
                    .ok_or_else(|| {
                        InterpError::Internal("malformed RegExp bytecode constant".into())
                    })?;
                let length = String::from_utf16(&combined.code_units()[..colon]).map_err(|_| {
                    InterpError::Internal("malformed RegExp bytecode length".into())
                })?;
                let pattern_len = length.parse::<usize>().map_err(|_| {
                    InterpError::Internal("malformed RegExp bytecode length".into())
                })?;
                let payload = &combined.code_units()[colon + 1..];
                if pattern_len > payload.len() {
                    return Err(InterpError::Internal(
                        "RegExp bytecode length is out of bounds".into(),
                    ));
                }
                let (pattern, flags) = payload.split_at(pattern_len);
                let value = crate::builtins::regexp_object(
                    js_runtime::value::JsString::from_code_units(pattern.to_vec()),
                    String::from_utf16_lossy(flags),
                    self.regexp_prototype(),
                )?;
                self.top().stack.push(value);
            }
            Opcode::NewArray => {
                let n = ins.operand as usize;
                let mut args: Vec<Value> = (0..n).map(|_| self.top().stack.pop()).collect();
                args.reverse();
                let o = js_runtime::object::ObjectData::new_handle();
                {
                    let mut obj = o.borrow_mut();
                    obj.class = "Array";
                    obj.set_is_exotic_array(true);
                    obj.proto = self.array_prototype();
                    for (i, v) in args.iter().enumerate() {
                        obj.properties.insert(
                            i.to_string(),
                            js_runtime::object::PropertyDescriptor::data(v.clone()),
                        );
                    }
                    obj.insert_string_property(
                        "length".to_string(),
                        js_runtime::object::PropertyDescriptor::data_with(
                            Value::integer(n as i32),
                            // Array `length` is non-enumerable, non-configurable.
                            js_runtime::object::Attribute {
                                writable: true,
                                enumerable: false,
                                configurable: false,
                            },
                        ),
                    );
                }
                self.top().stack.push(Value::object(o));
            }
            Opcode::GetTemplateObject => {
                // The template cache lives in the engine-wide
                // `PersistentVmState`, keyed by
                // `(RealmId, CodeId, function_id, site)`: the same ParseNode
                // executed repeatedly in the SAME realm (a Script run twice, a
                // function called twice) MUST return the same frozen template
                // object (ECMA-262 13.2.8.5 — a per-realm, per-site cache). Two
                // `eval` compilations get distinct `CodeId`s; two modules in a
                // graph get distinct `CodeId`s (each module's bytecode is
                // registered separately at graph load) — so templates never
                // collide across compilations or modules. Two realms sharing
                // the SAME `CodeId` are split by `RealmId`, so a template
                // object never leaks across realms. `function_id` is widened to
                // `u32`: a `u16` slot would truncate past 65 535 functions and
                // collide function N with function N mod 65536.
                let (code_id, func_index) = {
                    let frame = self.top();
                    (frame.code_id(), frame.func_index)
                };
                let key = (self.realm_id, code_id, func_index as u32, ins.operand);
                // Bind the cache lookup to a local so the persistent `Ref` is
                // dropped at the end of this statement — otherwise NLL keeps it
                // alive across the `else`/`None` branch and the subsequent
                // `borrow_mut` trips "RefCell already borrowed".
                let cached = self.persistent.borrow().get_template(key);
                let value = match cached {
                    Some(value) => value,
                    None => {
                        let site =
                            &func_ref(module, func_index).template_sites[ins.operand as usize];
                        let value = create_template_object(site);
                        self.persistent
                            .borrow_mut()
                            .insert_template(key, value.clone());
                        value
                    }
                };
                self.top().stack.push(value);
            }
            Opcode::GetImportMeta => {
                let value = self.get_import_meta_value()?;
                self.top().stack.push(value);
            }
            Opcode::GetProp => {
                let key = self.top().stack.pop();
                let obj = self.top().stack.pop();
                // A null/undefined base raises TypeError BEFORE ToPropertyKey
                // (the member-access ToObject check precedes property-key
                // conversion), so `null[{ toString(){ throw 'x' } }]` throws
                // TypeError, not the conversion throw.
                if obj.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot read properties of null or undefined (reading property)",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                let value = self.get_property_value(modules, &obj, &key, &obj)?;
                self.top().stack.push(value);
            }
            Opcode::SetProp | Opcode::SetPropStrict => {
                // Stack: [..., value, obj, key] (key on top). Pops key, obj,
                // value; the compiler keeps the assignment result via a
                // preceding `Dup` of the value.
                let key = self.top().stack.pop();
                let obj = self.top().stack.pop();
                let value = self.top().stack.pop();
                // A null/undefined base throws TypeError BEFORE ToPropertyKey
                // (the reference's null-base check precedes key conversion), so
                // `null[k] = v` throws regardless of strictness and never
                // observes the key's conversion.
                if obj.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot set properties of null or undefined (setting property)",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                // A failed property write throws TypeError ONLY in strict mode;
                // sloppy assignment silently no-ops (ECMA-262 6.2.4.5 PutValue:
                // strict → [[Set]] false throws, sloppy → returns false).
                let strict = ins.op == Opcode::SetPropStrict || self.step_strict;
                // PutValue on a primitive-base Reference performs [[Set]] on
                // ToObject(base), but preserves the original primitive as the
                // receiver. This lets inherited setters / Proxy traps observe
                // the write while preventing creation of a property on the
                // ephemeral wrapper itself.
                let target = self.to_object(&obj)?;
                if !self.set_property_value(modules, &target, &key, value, &obj)? && strict {
                    return Err(InterpError::Throw(type_error("property assignment failed")));
                }
            }
            Opcode::GetMemberRef => {
                // Compound member read: null-check the base, ToPropertyKey the
                // key ONCE (stashing the converted key back into the operand
                // local), then read. The matching write is a later `SetProp`
                // that reloads this key; ToPropertyKey is idempotent on an
                // already-converted key, so the user conversion runs once.
                let key = self.top().stack.pop();
                let obj = self.top().stack.pop();
                if obj.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot read properties of null or undefined (reading property)",
                    )));
                }
                let converted = self.to_property_key_value(modules, key)?;
                let value = self.get_property_value(modules, &obj, &converted, &obj)?;
                self.top().locals[ins.operand as usize]
                    .set_mutable(converted)
                    .map_err(binding_error_value)?;
                self.top().stack.push(value);
            }
            Opcode::PrepareMemberRef => {
                // Resolve a member Reference's key ahead of a later Get/Set:
                // pop the key, null-check the base (left on the stack below it),
                // ToPropertyKey the key ONCE into the operand local. The base
                // stays on the stack; a later `SetProp` reuses the stashed key
                // (ToPropertyKey is idempotent on an already-converted key, so
                // the user conversion runs exactly once, here).
                let key = self.top().stack.pop();
                let base = self.top().stack.peek().clone();
                if base.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot read properties of null or undefined (preparing property key)",
                    )));
                }
                let converted = self.to_property_key_value(modules, key)?;
                self.top().locals[ins.operand as usize]
                    .set_mutable(converted)
                    .map_err(binding_error_value)?;
            }
            Opcode::DefineDataProperty
            | Opcode::DefineObjectPropertyNamed
            | Opcode::DefineMethod
            | Opcode::DefineObjectMethod => {
                let key = self.top().stack.pop();
                let key = self.to_property_key_value(modules, key)?;
                let object = self.top().stack.pop();
                let mut value = self.top().stack.pop();
                self.ensure_deferred_namespace_for_key(modules, &object, &key)?;
                let handle = obj_as_object(&object).cloned().ok_or_else(|| {
                    InterpError::Throw(type_error("class element base is not an object"))
                })?;
                if matches!(ins.op, Opcode::DefineMethod | Opcode::DefineObjectMethod) {
                    if let Some(mut function) = value.as_function_mut() {
                        function.home_object = Some(Box::new(object.clone()));
                    }
                }
                // MethodDefinition's SetFunctionName with the runtime key: a
                // computed method key names the closure after the computed
                // key, even a Symbol (`[namedSym]() {}` -> `"[test262]"`).
                if matches!(ins.op, Opcode::DefineMethod | Opcode::DefineObjectMethod)
                    && value
                        .as_function()
                        .map(|f| f.name.is_empty())
                        .unwrap_or(false)
                {
                    set_function_name_from_key(&mut value, &key);
                }
                // Object-literal property values: an anonymous function value
                // under a computed key is named after the key at runtime.
                if ins.op == Opcode::DefineObjectPropertyNamed
                    && value
                        .as_function()
                        .map(|f| f.name.is_empty())
                        .unwrap_or(false)
                {
                    set_function_name_from_key(&mut value, &key);
                }
                let descriptor = PropertyDescriptor::Data {
                    value,
                    attr: js_runtime::object::Attribute {
                        writable: true,
                        enumerable: matches!(
                            ins.op,
                            Opcode::DefineDataProperty
                                | Opcode::DefineObjectPropertyNamed
                                | Opcode::DefineObjectMethod
                        ),
                        configurable: true,
                    },
                };
                let proxy = self.active_proxy(&object)?;
                let defined = if let Some(proxy) = proxy {
                    let trap = self.get_property_value(
                        modules,
                        &proxy.handler,
                        &Value::string("defineProperty"),
                        &proxy.handler,
                    )?;
                    if trap.is_nullish() {
                        let target = obj_as_object(&proxy.target).cloned().ok_or_else(|| {
                            InterpError::Internal("Proxy target is not an object".into())
                        })?;
                        define_own_property(&target, &key, descriptor)
                    } else if trap.is_function() {
                        let descriptor_value = property_descriptor_value(&descriptor);
                        is_truthy(&self.call_value(
                            modules,
                            trap,
                            vec![proxy.target, key.clone(), descriptor_value],
                            proxy.handler,
                        )?)
                    } else {
                        return Err(InterpError::Throw(type_error(
                            "Proxy defineProperty trap is not callable",
                        )));
                    }
                } else {
                    define_own_property(&handle, &key, descriptor)
                };
                if !defined {
                    return Err(InterpError::Throw(type_error(
                        "class element property cannot be defined",
                    )));
                }
            }
            Opcode::SetObjectPrototype => {
                let prototype = self.top().stack.pop();
                let object = self.top().stack.pop();
                if prototype.is_null() || obj_as_object(&prototype).is_some() {
                    let handle = obj_as_object(&object).ok_or_else(|| {
                        InterpError::Internal("SetObjectPrototype target is not an object".into())
                    })?;
                    handle.borrow_mut().proto = Some(prototype);
                }
            }
            Opcode::DefineGetter
            | Opcode::DefineSetter
            | Opcode::DefineObjectGetter
            | Opcode::DefineObjectSetter => {
                let key = self.top().stack.pop();
                let key = self.to_property_key_value(modules, key)?;
                let object = self.top().stack.pop();
                let mut function = self.top().stack.pop();
                if let Some(mut callable) = function.as_function_mut() {
                    callable.home_object = Some(Box::new(object.clone()));
                }
                let getter = matches!(ins.op, Opcode::DefineGetter | Opcode::DefineObjectGetter);
                let enumerable = matches!(
                    ins.op,
                    Opcode::DefineObjectGetter | Opcode::DefineObjectSetter
                );
                // Accessor MethodDefinition assigns the "get "/"set " prefix +
                // runtime key as the closure name (computed accessor keys).
                if function
                    .as_function()
                    .map(|f| f.name.is_empty())
                    .unwrap_or(false)
                {
                    let prefix = if getter { "get " } else { "set " };
                    set_class_element_name(&mut function, &key, prefix);
                }
                if !define_accessor(&object, &key, function, getter, enumerable) {
                    return Err(InterpError::Throw(type_error(
                        "accessor property cannot be defined",
                    )));
                }
            }
            Opcode::GetPrivate => {
                let object = self.top().stack.pop();
                let private_name = self.private_name(module, ins.operand)?;
                let descriptor = obj_as_object(&object)
                    .and_then(|object| object.borrow().private_elements.get(&private_name).cloned())
                    .ok_or_else(|| {
                        InterpError::Throw(type_error(
                            "private member is not declared on this object",
                        ))
                    })?;
                let value = match descriptor {
                    PropertyDescriptor::Data { value, .. } => value,
                    PropertyDescriptor::Accessor { get, .. } => match get {
                        Some(getter) => {
                            self.call_value(modules, getter, Vec::new(), object.clone())?
                        }
                        None => {
                            return Err(InterpError::Throw(type_error(
                                "private accessor has no getter",
                            )))
                        }
                    },
                };
                self.top().stack.push(value);
            }
            Opcode::SetPrivate => {
                let object = self.top().stack.pop();
                let value = self.top().stack.pop();
                let private_name = self.private_name(module, ins.operand)?;
                let handle = obj_as_object(&object).cloned().ok_or_else(|| {
                    InterpError::Throw(type_error("private member base is not an object"))
                })?;
                let descriptor = handle
                    .borrow()
                    .private_elements
                    .get(&private_name)
                    .cloned()
                    .ok_or_else(|| {
                        InterpError::Throw(type_error(
                            "private member is not declared on this object",
                        ))
                    })?;
                match descriptor {
                    PropertyDescriptor::Data { attr, .. } if attr.writable => {
                        handle
                            .borrow_mut()
                            .private_elements
                            .insert(private_name, PropertyDescriptor::Data { value, attr });
                    }
                    PropertyDescriptor::Accessor {
                        set: Some(setter), ..
                    } => {
                        self.call_value(modules, setter, vec![value], object)?;
                    }
                    _ => {
                        return Err(InterpError::Throw(type_error(
                            "private member is not writable",
                        )))
                    }
                }
            }
            Opcode::DefinePrivate
            | Opcode::DefinePrivateMethod
            | Opcode::DefinePrivateGetter
            | Opcode::DefinePrivateSetter
            | Opcode::DefinePrivateMethodTemplate
            | Opcode::DefinePrivateGetterTemplate
            | Opcode::DefinePrivateSetterTemplate => {
                let object = self.top().stack.pop();
                let mut value = self.top().stack.pop();
                let private_name = self.private_name(module, ins.operand)?;
                if ins.op != Opcode::DefinePrivate {
                    let home_object = if matches!(
                        ins.op,
                        Opcode::DefinePrivateMethodTemplate
                            | Opcode::DefinePrivateGetterTemplate
                            | Opcode::DefinePrivateSetterTemplate
                    ) {
                        get_property(&object, &Value::string("prototype"))
                    } else {
                        object.clone()
                    };
                    if let Some(mut function) = value.as_function_mut() {
                        function.home_object = Some(Box::new(home_object));
                    }
                }
                define_private_element(&object, private_name, value, ins.op)?;
            }
            Opcode::PrivateIn => {
                let object = self.top().stack.pop();
                let private_name = self.private_name(module, ins.operand)?;
                let handle = obj_as_object(&object).ok_or_else(|| {
                    InterpError::Throw(type_error(
                        "right-hand side of private `in` is not an object",
                    ))
                })?;
                let present = handle.borrow().private_elements.contains_key(&private_name);
                self.top().stack.push(Value::boolean(present));
            }
            Opcode::CopyDataProperties => {
                // Frozen contract: `[target, source, excluded] -> [target]`.
                // `excluded` is an Array of already-selected Property Keys
                // (object-rest) or an empty Array (object spread). The
                // implementation lives on the Interpreter itself so it can route
                // Get/[[GetOwnProperty]]/[[OwnPropertyKeys]] through the
                // observable property pipeline (accessor getters + Proxy traps).
                let excluded_array = self.top().stack.pop();
                let source = self.top().stack.pop();
                let target = self.top().stack.pop();
                let excluded = argument_list_values(&excluded_array).map_err(|mut e| {
                    // argument_list_values surfaces an Internal error; keep the
                    // shape but the caller is responsible for producing a real
                    // Array, so downgrade only the message clarity.
                    if matches!(e, InterpError::Internal(_)) {
                        e = InterpError::Internal(
                            "CopyDataProperties exclusion operand is not an Array".into(),
                        );
                    }
                    e
                })?;
                self.copy_data_properties(modules, &target, &source, &excluded)?;
                self.top().stack.push(target);
            }
            Opcode::DeleteProp | Opcode::DeletePropStrict => {
                let key = self.top().stack.pop();
                let object = self.top().stack.pop();
                // A null/undefined base throws TypeError BEFORE ToPropertyKey
                // (the reference's null-base check precedes key conversion), so
                // `delete null[k]` throws and never converts the key.
                if object.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot delete properties of null or undefined (deleting property)",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                self.ensure_deferred_namespace_for_key(modules, &object, &key)?;
                // Strict delete semantics are driven by the CURRENT function's
                // strictness (a `"use strict"` directive may appear in a sloppy
                // module's function body), not by the module's strictness alone.
                let strict = ins.op == Opcode::DeletePropStrict
                    || {
                        let frame = self.top();
                        let f = func_ref(module, frame.func_index);
                        f.is_strict
                    }
                    || module.is_module;
                let deleted = self.delete_property_value(modules, &object, &key)?;
                if strict && !deleted {
                    return Err(InterpError::Throw(type_error(
                        "Cannot delete property: property is non-configurable",
                    )));
                }
                self.top().stack.push(Value::boolean(deleted));
            }
            Opcode::DeleteSuperProp => {
                let _key = self.top().stack.pop();
                let _receiver = self.top().stack.pop();
                let _base = self.top().stack.pop();
                return Err(InterpError::Throw(crate::builtins::error_ctor(
                    &Value::undefined(),
                    &[Value::string("cannot delete a super property")],
                    "ReferenceError",
                )));
            }
            Opcode::New | Opcode::NewWithArgumentList => {
                let (callee, args) = if ins.op == Opcode::NewWithArgumentList {
                    let arguments = self.top().stack.pop();
                    let args = argument_list_values(&arguments)?;
                    let callee = self.top().stack.pop();
                    (callee, args)
                } else {
                    pop_args(self, ins.operand)
                };
                let value = self.construct_value(modules, callee.clone(), args, callee)?;
                self.top().stack.push(value);
            }
            Opcode::DynamicImport | Opcode::DynamicImportSource | Opcode::DynamicImportDefer => {
                // The source expression was evaluated for side effects; its
                // value (the runtime specifier) is popped only to keep the stack
                // balanced. Resolution uses the request INDEX carried by the
                // opcode, which encodes the full ModuleRequest (specifier +
                // phase + attributes) — so two imports of the same specifier
                // with different attributes resolve to distinct records. A
                // sentinel index (`u16::MAX`, non-literal source) or an index
                // with no host resolution yields "unresolved".
                let options = self.top().stack.pop();
                let source = self.top().stack.pop();
                let promise = crate::builtins::promise_pending(self);
                let specifier = match self
                    .to_primitive(modules, source, ToPrimitiveHint::String)
                    .and_then(|primitive| to_string_of_primitive(&primitive))
                {
                    Ok(specifier) => specifier,
                    Err(InterpError::Throw(reason)) => {
                        crate::builtins::reject_promise(self, promise.clone(), reason);
                        self.top().stack.push(Value::object(promise));
                        return Ok(Step::More);
                    }
                    Err(error @ InterpError::Internal(_)) => return Err(error),
                };
                let attributes = match self.dynamic_import_attributes(modules, options) {
                    Ok(attributes) => attributes,
                    Err(InterpError::Throw(reason)) => {
                        crate::builtins::reject_promise(self, promise.clone(), reason);
                        self.top().stack.push(Value::object(promise));
                        return Ok(Step::More);
                    }
                    Err(error @ InterpError::Internal(_)) => return Err(error),
                };
                let phase = match ins.op {
                    Opcode::DynamicImport => js_syntax::ImportPhase::Eval,
                    Opcode::DynamicImportSource => js_syntax::ImportPhase::Source,
                    Opcode::DynamicImportDefer => js_syntax::ImportPhase::Defer,
                    _ => unreachable!(),
                };
                let request_index = ins.operand as usize;
                // Dynamic import needs the active host graph to look up the
                // request's resolution. A frame with `graph_slot = None`
                // (Script/eval, or a module function that escaped its graph and
                // is now invoked with that graph gone) has no host graph to
                // query — reject the import explicitly rather than aliasing
                // another graph's slot 0.
                let resolution = match self.top().graph_slot {
                    Some(module_index) => self
                        .dynamic_imports
                        .as_ref()
                        .and_then(|modules| modules.get(module_index))
                        .and_then(|requests| requests.get(request_index))
                        .cloned()
                        .map(Some)
                        .unwrap_or(None),
                    None => self
                        .script_dynamic_imports
                        .as_ref()
                        .and_then(|requests| requests.get(request_index))
                        .cloned()
                        .map(Some)
                        .unwrap_or(None),
                };
                let referrer = self.top().graph_slot;
                self.dynamic_import_requests
                    .push_back(DynamicImportRequest {
                        resolution,
                        specifier,
                        phase,
                        attributes,
                        referrer,
                        promise: promise.clone(),
                    });
                self.top().stack.push(Value::object(promise));
            }

            Opcode::LogicalAnd | Opcode::LogicalOr | Opcode::NullishCoal => {
                return Err(InterpError::Internal(format!(
                    "opcode {:?} not implemented yet (lowered to runtime calls)",
                    ins.op
                )));
            }
        }
        Ok(Step::More)
    }

    /// Short-hand for the currently executing frame.
    pub(crate) fn top(&mut self) -> &mut CallFrame {
        self.frames.last_mut().unwrap()
    }

    /// frames 的结构性变化统一入口:push/pop/clear/take/整体替换都必须
    /// 经此(或手动 bump `step_epoch`),使 step 热缓存失效。单次 push/pop
    /// 本会改变 (len,基址) 键,但 **pop+push 序列下键不变而栈顶帧已换**
    /// —— 新帧会带着旧帧缓存的 code 基址执行(错误字节码;实锤:
    /// throwing-done-getter 的异常被吞)。epoch 计入缓存键封住该洞。
    /// 新增 frames 结构操作时必须走这里。
    #[inline]
    pub(crate) fn push_frame(&mut self, frame: CallFrame) {
        self.step_epoch = self.step_epoch.wrapping_add(1);
        self.frames.push(frame);
    }

    #[inline]
    pub(crate) fn pop_frame(&mut self) -> Option<CallFrame> {
        self.step_epoch = self.step_epoch.wrapping_add(1);
        self.frames.pop()
    }

    #[inline]
    pub(crate) fn clear_frames(&mut self) {
        self.step_epoch = self.step_epoch.wrapping_add(1);
        self.frames.clear();
    }

    /// Finish a `return ret;` whose value is already off the stack: pop the
    /// frame and route the result back to the caller. Handles every flavour of
    /// frame — generator body (wrap in `{value, done:true}`), async function
    /// (resolve its promise), `new` (substitute `this` for non-object results),
    /// and plain script/function (push to caller or top-level Done).
    ///
    /// Continue a break/continue completion across exactly the protected
    /// regions recorded by the compiler. Catch-only handlers are discarded;
    /// the first finally is entered and carries the remaining count. When the
    /// count reaches zero the jump lands without disturbing outer handlers.
    pub(crate) fn continue_abrupt_jump(
        &mut self,
        target_pc: usize,
        mut remaining_handlers: u16,
    ) -> Result<(), InterpError> {
        while remaining_handlers > 0 {
            let handler = self.top().try_stack.pop().ok_or_else(|| {
                InterpError::Internal("abrupt jump crosses more handlers than are active".into())
            })?;
            remaining_handlers -= 1;
            if let Some(finally_pc) = handler.finally_pc {
                let frame = self.top();
                frame.completion = Some(Completion::Jump {
                    target_pc,
                    remaining_handlers,
                });
                frame.pc = finally_pc as usize;
                return Ok(());
            }
        }
        let frame = self.top();
        frame.completion = None;
        frame.pc = target_pc;
        Ok(())
    }

    /// This is shared by `Opcode::Return` and the `Return` arm of `FinallyEnd`
    /// so an abrupt return that crosses a `finally` produces the same effects
    /// as a direct return.
    pub(crate) fn complete_return(
        &mut self,
        modules: &BytecodeGraph<'_>,
        ret: Value,
    ) -> Result<Step, InterpError> {
        let (
            was_construct,
            was_derived_construct,
            this_obj,
            this_binding,
            gen,
            async_generator_promise,
            async_promise,
        ) = {
            let f = self.frames.last().expect("frame returning");
            (
                f.is_construct,
                f.is_construct && f.superclass.is_some(),
                f.this.clone(),
                f.this_binding.clone(),
                f.generator.clone(),
                f.async_generator_promise.clone(),
                f.async_promise.clone(),
            )
        };
        // A generator body completing: mark done, return {value, done:true}.
        if let Some(g) = gen {
            {
                let mut state = g.borrow_mut();
                state.done = true;
                state.executing = false;
            }
            self.pop_frame();
            if let Some(promise) = async_generator_promise {
                crate::builtins::fulfill_promise(self, promise.clone(), iter_result(ret, true));
                self.take_active_request(&g);
                self.finish_async_generator_request(g);
                if self.frames.is_empty() {
                    return Ok(Step::Done(Value::object(promise)));
                }
                self.top().stack.push(Value::object(promise));
                return Ok(Step::More);
            }
            if self.frames.is_empty() {
                return Ok(Step::Done(Value::undefined()));
            }
            self.top().stack.push(iter_result(ret, true));
            return Ok(Step::More);
        }
        if self.frames.len() == 1 {
            // Drain pending PromiseJobs when the TOP-LEVEL frame returns — but
            // ONLY for a classic Script/eval frame (no Module Record). A module
            // top-level return is handled by the engine evaluation driver: it
            // transitions the module to `Evaluated` (`complete_module`) and THEN
            // drains jobs in its own loop, so a reaction queued during the
            // module body (e.g. by a promise a deferred namespace read observes)
            // sees the module as `Evaluated`. Draining here for a module would
            // run those reactions before the `Evaluated` transition, leaking an
            // `EvaluatingAsync` status to spec code that must see `Evaluated`.
            let is_script_top_level = self
                .frames
                .last()
                .map_or(true, |frame| frame.module_instance.is_none());
            if is_script_top_level {
                self.drain_jobs(modules)?;
            }
        }
        self.pop_frame();
        let ret = if was_derived_construct && !ret.is_object() {
            if ret.is_undefined() {
                this_binding.get().map_err(binding_error_value)?
            } else {
                return Err(InterpError::Throw(type_error(
                    "derived constructor returned a non-object value",
                )));
            }
        } else if was_construct && !ret.is_object() {
            this_obj
        } else if let Some(promise) = async_promise {
            crate::builtins::resolve_promise(self, modules, promise.clone(), ret)?;
            Value::object(promise)
        } else {
            ret
        };
        if self.frames.is_empty() {
            return Ok(Step::Done(ret));
        }
        self.top().stack.push(ret);
        Ok(Step::More)
    }

    /// Reference to the topmost frame, if any (the dispatcher may have popped
    /// the frame during exception unwinding — used defensively by close).
    pub(crate) fn top_opt(&self) -> Option<&CallFrame> {
        self.frames.last()
    }
}
