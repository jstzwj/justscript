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
            | Opcode::GetNamedProp
            | Opcode::SetProp
            | Opcode::SetPropStrict
            | Opcode::SetNamedProp
            | Opcode::SetNamedPropStrict
            | Opcode::GetMemberRef
            | Opcode::Mov
            | Opcode::BitAnd
            | Opcode::BitOr
            | Opcode::BitXor
            | Opcode::Shl
            | Opcode::Shr
            | Opcode::Ushr
            | Opcode::Neg
            | Opcode::Not
            | Opcode::Typeof
            | Opcode::ToString
            | Opcode::JumpIfNullish
            // 实证负优化(2026-08 阶段 12a):NewObject/NewArray/ArrayPush
            // 三臂入快集 geomean 120.2→115.0——NewArray 臂大(对象构造
            // 内联展开),快循环代码膨胀 icache 变差;慢路径的语义优化
            // (elements 直建/append 稳态快路径)才是纯收益,快集不加。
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
                // 循环不变量的物理局部化:`step_code`/`step_code_len`/
                // `step_module` 的 self 字段 load 是每条指令的固定税
                // (self 存在可变借用,编译器无法把它们提升出循环)。
                // epoch 检查保证快循环期间帧/代码缓存存续 —— 重入让位
                // 后重新进入时会在此重取。
                let step_code = self.step_code;
                let step_code_len = self.step_code_len;
                let step_module = self.step_module;
                let frame_ptr = self.step_frame;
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
                    // SAFETY: 不变量成立期间裸帧指针恒指当前栈顶帧
                    // (epoch 检查通过 ⇒ 缓存存续 ⇒ 局部 frame_ptr 有效)。
                    let frame: &mut CallFrame = unsafe { &mut *frame_ptr };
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
                    if pc >= step_code_len {
                        break 'fast Some(Ok(Step::Done(Value::undefined())));
                    }
                    let ins = unsafe { *step_code.add(pc) };
                    // 冷 opcode 让位必须发生在 pc 前进之前 —— 否则 step()
                    // 会执行下一条,本条被静默跳过(实锤:`print(f())` 的
                    // GetGlobal 被吞,Call 拿到错位栈)。
                    if !fast_opcode(ins.op) {
                        break 'fast None;
                    }
                    frame.pc = pc + 1;
                    // SAFETY: 帧级常量,缓存建立时已验证。
                    let module: &BytecodeModule = unsafe { &*step_module };
                    match ins.op {
                        // ---- 纯帧数据操作:经缓存的裸帧直访 ----
                        Opcode::LdaLocal => {
                            let cell = unsafe { frame.locals.get_unchecked(ins.b as usize) };
                            if let Some(v) = cell.get_inline() {
                                unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = v };
                            } else {
                                // TDZ / Shared / Indirect:完整语义。注意不能用
                                // `?` —— 那会直接从 dispatch 返回,绕过异常
                                // 处理器(实锤:async 参数默认值 TDZ 逃逸)。
                                let v = match cell.get() {
                                    Ok(v) => v,
                                    Err(e) => break 'fast Some(Err(binding_error_value(e))),
                                };
                                unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = v };
                            }
                        }
                        Opcode::StaLocal => {
                            let v = unsafe { frame.registers.get_unchecked(ins.b as usize) }.clone();
                            let cell = unsafe { frame.locals.get_unchecked(ins.a as usize) };
                            if !cell.set_inline_mutable(v.clone()) {
                                if let Err(e) =
                                    cell.set_mutable_with_strict(v, self.step_strict)
                                {
                                    break 'fast Some(Err(binding_error_value(e)));
                                }
                            }
                        }
                        Opcode::LdaConst => {
                            let v = unsafe { module.constants.get_unchecked(ins.b) }.clone();
                            unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = v };
                        }
                        Opcode::LdaUndefined => unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = Value::undefined() },
                        Opcode::LdaNull => unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = Value::null() },
                        Opcode::LdaTrue => unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = Value::boolean(true) },
                        Opcode::LdaFalse => unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = Value::boolean(false) },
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
                            unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = v };
                        }
                        Opcode::Jump => frame.pc = ins.a as usize,
                        Opcode::JumpIfTrue => {
                            let v = unsafe { frame.registers.get_unchecked(ins.b as usize) };
                            if is_truthy(v) {
                                frame.pc = ins.a as usize;
                            }
                        }
                        Opcode::JumpIfFalse => {
                            let v = unsafe { frame.registers.get_unchecked(ins.b as usize) };
                            if is_falsy(v) {
                                frame.pc = ins.a as usize;
                            }
                        }
                        // ---- 数值/比较/属性:helper 可能重入用户代码
                        // (valueOf/getter/Proxy),其间的 frames 结构变化由
                        // epoch 兜底;arm 体逐字对应 step() 的同名 arm
                        // (经 self.top() 重取帧)。 ----
                        Opcode::Add => match self.op_add(modules, ins.a, ins.b, ins.c) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Sub => {
                            match self.op_numeric_binary(modules, NumericBinOp::Sub, ins.a, ins.b, ins.c) {
                                Ok(()) => {}
                                Err(e) => break 'fast Some(Err(e)),
                            }
                        }
                        Opcode::Mul => {
                            match self.op_numeric_binary(modules, NumericBinOp::Mul, ins.a, ins.b, ins.c) {
                                Ok(()) => {}
                                Err(e) => break 'fast Some(Err(e)),
                            }
                        }
                        Opcode::Inc => match self.op_update(modules, true, ins.a, ins.b) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Dec => match self.op_update(modules, false, ins.a, ins.b) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::ToNumeric => match self.op_to_numeric(modules, ins.a, ins.b) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Eq => match self.op_eq_loose(modules, ins.a, ins.b, ins.c) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::StrictEq => self.cmp_reg(ins.a, ins.b, ins.c, eq_strict),
                        Opcode::Lt => match self.op_compare(modules, OrdDir::Lt, ins.a, ins.b, ins.c) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Le => match self.op_compare(modules, OrdDir::Le, ins.a, ins.b, ins.c) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Gt => match self.op_compare(modules, OrdDir::Gt, ins.a, ins.b, ins.c) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Ge => match self.op_compare(modules, OrdDir::Ge, ins.a, ins.b, ins.c) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::GetNamedProp => {
                            let obj = unsafe { self.top().registers.get_unchecked(ins.b as usize) }.clone();
                            let key = match unsafe { module.constants.get_unchecked(ins.c) }.data() {
                                ValueData::String(k) => Value::string(k.as_str()),
                                _ => Value::string(""),
                            };
                            if obj.is_nullish() {
                                break 'fast Some(Err(InterpError::Throw(type_error(
                                    "Cannot read properties of null or undefined (reading property)",
                                ))));
                            }
                            let value = match self.get_property_value(modules, &obj, &key, &obj) {
                                Ok(v) => v,
                                Err(e) => break 'fast Some(Err(e)),
                            };
                            unsafe { *self.top().registers.get_unchecked_mut(ins.a as usize) = value };
                        }
                        Opcode::GetProp => {
                            let key = unsafe { self.top().registers.get_unchecked(ins.c as usize) }.clone();
                            let obj = unsafe { self.top().registers.get_unchecked(ins.b as usize) }.clone();
                            if obj.is_nullish() {
                                break 'fast Some(Err(InterpError::Throw(type_error(
                                    "Cannot read properties of null or undefined (reading property)",
                                ))));
                            }
                            let key = match self.to_property_key_value(modules, key) {
                                Ok(k) => k,
                                Err(e) => break 'fast Some(Err(e)),
                            };
                            let value = match self.get_property_value(modules, &obj, &key, &obj) {
                                Ok(v) => v,
                                Err(e) => break 'fast Some(Err(e)),
                            };
                            unsafe { *self.top().registers.get_unchecked_mut(ins.a as usize) = value };
                        }
                        Opcode::SetProp | Opcode::SetPropStrict => {
                            // a=obj, b=key, c=value（值寄存器保持存活）。
                            let obj = unsafe { self.top().registers.get_unchecked(ins.a as usize) }.clone();
                            let key = unsafe { self.top().registers.get_unchecked(ins.b as usize) }.clone();
                            let value = unsafe { self.top().registers.get_unchecked(ins.c as usize) }.clone();
                            if obj.is_nullish() {
                                break 'fast Some(Err(InterpError::Throw(type_error(
                                    "Cannot set properties of null or undefined (setting property)",
                                ))));
                            }
                            let key = match self.to_property_key_value(modules, key) {
                                Ok(k) => k,
                                Err(e) => break 'fast Some(Err(e)),
                            };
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
                        Opcode::SetNamedProp | Opcode::SetNamedPropStrict => {
                            // a=obj, b=常量名, c=value。
                            let obj = unsafe { self.top().registers.get_unchecked(ins.a as usize) }.clone();
                            let value = unsafe { self.top().registers.get_unchecked(ins.c as usize) }.clone();
                            let key = match unsafe { module.constants.get_unchecked(ins.b) }.data() {
                                ValueData::String(k) => Value::string(k.as_str()),
                                _ => Value::string(""),
                            };
                            if obj.is_nullish() {
                                break 'fast Some(Err(InterpError::Throw(type_error(
                                    "Cannot set properties of null or undefined (setting property)",
                                ))));
                            }
                            let key = match self.to_property_key_value(modules, key) {
                                Ok(k) => k,
                                Err(e) => break 'fast Some(Err(e)),
                            };
                            let strict =
                                ins.op == Opcode::SetNamedPropStrict || self.step_strict;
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
                        Opcode::BitAnd => match self
                            .op_numeric_binary(modules, NumericBinOp::BitAnd, ins.a, ins.b, ins.c)
                        {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::BitOr => match self
                            .op_numeric_binary(modules, NumericBinOp::BitOr, ins.a, ins.b, ins.c)
                        {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::BitXor => match self
                            .op_numeric_binary(modules, NumericBinOp::BitXor, ins.a, ins.b, ins.c)
                        {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Shl => match self
                            .op_numeric_binary(modules, NumericBinOp::Shl, ins.a, ins.b, ins.c)
                        {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Shr => match self
                            .op_numeric_binary(modules, NumericBinOp::Shr, ins.a, ins.b, ins.c)
                        {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Ushr => match self
                            .op_numeric_binary(modules, NumericBinOp::Ushr, ins.a, ins.b, ins.c)
                        {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Neg => match self.op_numeric_unary(modules, UnaryOp::Neg, ins.a, ins.b)
                        {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::Not => {
                            let v = unsafe { frame.registers.get_unchecked(ins.b as usize) }.clone();
                            unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = Value::boolean(!is_truthy(&v)) };
                        }
                        Opcode::Typeof => {
                            let v = unsafe { frame.registers.get_unchecked(ins.b as usize) }.clone();
                            unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = typeof_(v) };
                        }
                        Opcode::ToString => match self.op_to_string(modules, ins.a, ins.b) {
                            Ok(()) => {}
                            Err(e) => break 'fast Some(Err(e)),
                        },
                        Opcode::JumpIfNullish => {
                            if unsafe { frame.registers.get_unchecked(ins.b as usize) }.is_nullish() {
                                frame.pc = ins.a as usize;
                                continue;
                            }
                        }
                        Opcode::Mov => {
                            let v = unsafe { frame.registers.get_unchecked(ins.b as usize) }.clone();
                            unsafe { *frame.registers.get_unchecked_mut(ins.a as usize) = v };
                        }
                        Opcode::GetMemberRef => {
                            // a=dst, b=base, c=ref_id：null 检查 base、读 ref
                            // 条目已转换的 key、Get，值写 a。
                            let obj = unsafe { self.top().registers.get_unchecked(ins.b as usize) }.clone();
                            let key = match self.top().member_keys.get(ins.c as usize) {
                                Some(k) => k.clone(),
                                None => break 'fast Some(Err(InterpError::Internal(
                                    "GetMemberRef references an unprepared ref slot".into(),
                                ))),
                            };
                            if obj.is_nullish() {
                                break 'fast Some(Err(InterpError::Throw(type_error(
                                    "Cannot read properties of null or undefined (reading property)",
                                ))));
                            }
                            let value = match self.get_property_value(modules, &obj, &key, &obj)
                            {
                                Ok(v) => v,
                                Err(e) => break 'fast Some(Err(e)),
                            };
                            unsafe { *self.top().registers.get_unchecked_mut(ins.a as usize) = value };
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
                        self.poll_countdown = self.poll_countdown.saturating_sub(1);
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
                    // 阶段 10：thrown 落 handler 的 catch_reg 寄存器（编译期
                    // 与 catch 体 lower_pattern 契约对齐）。
                    let catch_reg = h.catch_reg;
                    let frame = self.frames.last_mut().unwrap();
                    if let Some(catch_pc) = h.catch_pc {
                        // A catch handles this propagation. Any frames
                        // accumulated while crossing a native callback no
                        // longer describe an escaping exception.
                        self.error_trace.clear();
                        frame.pc = catch_pc as usize;
                        frame.registers[catch_reg as usize] = thrown;
                        frame.completion = None;
                        // The catch arm consumed the combined handler, but its
                        // body is still protected by the same finally. Re-arm
                        // a finally-only handler; the compiler emits a matching
                        // TryEnd for normal catch fallthrough.
                        if h.finally_pc.is_some() {
                            frame.try_stack.push(crate::frame::ActiveTry {
                                catch_pc: None,
                                finally_pc: h.finally_pc,
                                catch_reg: 0,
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
                            let dst = frame.ret_dst;
                            crate::builtins::reject_promise(self, promise.clone(), thrown);
                            self.pop_frame();
                            self.take_active_request(&generator);
                            self.finish_async_generator_request(generator);
                            self.deliver_caller_value(dst, Value::object(promise));
                            return Ok(());
                        }
                    } else if let Some(promise) = frame.async_promise.clone() {
                        let dst = frame.ret_dst;
                        crate::builtins::reject_promise(self, promise.clone(), thrown);
                        self.pop_frame();
                        self.deliver_caller_value(dst, Value::object(promise));
                        return Ok(());
                    }
                    self.error_trace.push(runtime_frame(module, frame));
                    self.pop_frame(); // no handler here → unwind to caller
                }
            }
        }
        Err(InterpError::Throw(thrown))
    }

    /// 挂起点（pc-1）指令的恢复值落点：Yield/Await 的 a 槽。生成器恢复时
    /// 把 resume 值写进 `registers[code[pc-1].a]`。直接经帧缓存代码基址读。
    #[inline]
    fn code_dst_at(&self, pc: usize) -> u16 {
        if pc == 0 {
            return 0;
        }
        // SAFETY: step_code 指向当前帧函数的指令数组（缓存建立时验证）。
        unsafe { (*self.step_code.add(pc - 1)).a }
    }

    /// 解析任意帧 `code[pc + delta]` 的 a 槽（resume 值注入/读取协议：
    /// Yield/Await 挂起点若被 repeat 回退则 delta=0 读指令自身，正常前进
    /// 挂起 delta=-1 读前一条）。
    pub(crate) fn frame_code_dst(
        &self,
        modules: &BytecodeGraph<'_>,
        frame: &CallFrame,
        delta: isize,
    ) -> u16 {
        let target = frame.pc as isize + delta;
        if target < 0 {
            return 0;
        }
        let module = Self::frame_module_ref(modules, frame);
        let read = |module: &BytecodeModule| {
            func_ref(module, frame.func_index)
                .code
                .get(target as usize)
                .map(|ins| ins.a)
        };
        match module {
            Some(module) => read(module).unwrap_or(0),
            None => match frame.stored_module() {
                Some(module) => read(module).unwrap_or(0),
                None => 0,
            },
        }
    }

    /// 写 scratch 栈顶层（u16::MAX 哨兵 dst 的结果交付）。无监听层时丢弃
    /// （MAX 只在 call_value/eval_value 驱动语境出现，二者必有层）。
    pub(crate) fn set_scratch(&mut self, value: Value) {
        if let Some(slot) = self.scratch_stack.last_mut() {
            *slot = value;
        }
    }

    /// 弹帧后的统一返回值交付：写 caller 的 `registers[dst]`。`dst` 是**被
    /// 弹帧**的 `ret_dst`（它作为被调者时由 invoke 记录的 Call 指令 a 槽）
    /// ——caller 自己的 ret_dst 字段是 caller 上一次被调时的旧值，不可用。
    /// 收敛全部原 `caller.stack.push` 散点。
    pub(crate) fn deliver_caller_value(&mut self, dst: u16, value: Value) {
        if dst == u16::MAX {
            self.set_scratch(value);
            return;
        }
        if let Some(caller) = self.frames.last_mut() {
            let idx = dst as usize;
            if idx < caller.registers.len() {
                caller.registers[idx] = value;
            }
        }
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
        let pc = frame.pc;
        if let Some((kind, value)) = plain_resume {
            match kind {
                // 恢复值落 r[code[pc-1].a]（挂起点 Yield/Await 的 dst 槽）。
                GeneratorResumeKind::Next => {
                    let dst = self.code_dst_at(pc);
                    frame.registers[dst as usize] = value;
                }
                GeneratorResumeKind::Throw => return Err(InterpError::Throw(value)),
                GeneratorResumeKind::Return => return self.route_generator_return(value),
            }
        }
        // Fetch + advance the PC without holding a long-lived borrow. The
        // per-instruction `frame.span` write is DELIBERATELY GONE: error and
        // diagnostics paths recover the span lazily from `pc - 1`
        // (`runtime_frame`), saving a source-map lookup per instruction.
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
                let kind = if ins.b == 0 {
                    js_runtime::value::DisposeKind::Sync
                } else {
                    js_runtime::value::DisposeKind::Async
                };
                let resource = self.top().registers[ins.a as usize].clone();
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
                let v = self.top().registers[ins.b as usize].clone();
                let arr = self.top().registers[ins.a as usize].clone();
                array_append(&arr, v);
            }
            Opcode::ArrayExtend => {
                let src = self.top().registers[ins.b as usize].clone();
                let arr = self.top().registers[ins.a as usize].clone();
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
                let v = self.top().registers[ins.b as usize].clone();
                let record = self.get_iterator_record(modules, v, false)?;
                self.top().registers[ins.a as usize] = iterator_record_value(record);
            }
            Opcode::IterNext => {
                // Legacy single-shot step: pushes the raw `{value, done}` result
                // object. Routed through the shared `iterator_call_next` /
                // `iterator_complete` helpers so `[[Done]]` stays authoritative
                // (the record is marked done the moment a result reports it,
                // and `next` is never re-issued afterwards).
                let record_value = self.top().registers[ins.b as usize].clone();
                let result = self.iterator_call_next(modules, &record_value)?;
                let done_val = self.iterator_complete(modules, &result)?;
                if is_truthy(&done_val) {
                    self.mark_iter_done(&record_value);
                }
                self.top().registers[ins.a as usize] = result;
            }
            // --- destructuring iterator opcodes (Phase 0 frozen contracts) ---
            // ECMA-262 §7.4: IteratorStep / IteratorValue / IteratorToList /
            // IteratorClose, operating on the opaque iterRecord Value pushed by
            // `GetIterator`. `done` is authoritative: once true, no further
            // `next` is issued and `IterClose` becomes a no-op.
            Opcode::IterStep => {
                // `r[a] ← step(r[b])` — result | false 哨兵。
                let record = self.top().registers[ins.b as usize].clone();
                match self.iterator_step(modules, &record)? {
                    Some(result) => self.top().registers[ins.a as usize] = result,
                    None => self.top().registers[ins.a as usize] = Value::boolean(false),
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
                // (dst=r[a], record=r[b], result=r[c])。
                let result = self.top().registers[ins.c as usize].clone();
                let record = self.top().registers[ins.b as usize].clone();
                let value = match self.iterator_value(modules, &result) {
                    Ok(v) => v,
                    Err(error) => {
                        // value getter abrupt → set [[Done]] so subsequent close
                        // is a no-op (matching the close-skip completion rule).
                        self.mark_iter_done(&record);
                        return Err(error);
                    }
                };
                self.top().registers[ins.a as usize] = value;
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
                let record = self.top().registers[ins.b as usize].clone();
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
                        self.top().registers[ins.a as usize] = make_array(collected, proto);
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
                // record = r[a] — IteratorClose, completion-aware.
                let record = self.top().registers[ins.a as usize].clone();
                self.iterator_close(modules, &record, false, Value::undefined())?;
            }
            Opcode::GetAsyncIterator => {
                // `[iterable] -> [iterRecord]` — GetIterator(async): prefer
                // `Symbol.asyncIterator`; else `Symbol.iterator` + an
                // Async-from-Sync wrapper so the body sees a uniform async
                // iterator (`.next()` returns the continuation Promise).
                let v = self.top().registers[ins.b as usize].clone();
                let record = self.get_iterator_record(modules, v, true)?;
                let record = if record.async_from_sync {
                    self.wrap_async_from_sync(modules, record)?
                } else {
                    record
                };
                self.top().registers[ins.a as usize] = iterator_record_value(record);
            }
            Opcode::AsyncIterNext => {
                // `[iterRecord] -> [nextRaw]` — call next, push the raw result
                // (a Promise for a native async iterator / the inline
                // async-from-sync wrapper, or a plain result object). A separate
                // `Await` follows so the suspension goes through the Promise job.
                let record = self.top().registers[ins.b as usize].clone();
                let raw = self.iterator_call_next_raw(modules, &record)?;
                self.top().registers[ins.a as usize] = raw;
            }
            Opcode::AsyncIterComplete => {
                // `[iterRecord, result] -> [result | false]` — validate the
                // (awaited) result is an object, then observe `done`. Output
                // mirrors sync `IterStep` so the compiler branches identically.
                // (dst=r[a], record=r[b], result=r[c])。
                let result = self.top().registers[ins.c as usize].clone();
                let record = self.top().registers[ins.b as usize].clone();
                if !result.is_object() {
                    self.mark_iter_done(&record);
                    return Err(InterpError::Throw(type_error(
                        "iterator result is not an object",
                    )));
                }
                let done_val = self.iterator_complete(modules, &result)?;
                if is_truthy(&done_val) {
                    self.mark_iter_done(&record);
                    self.top().registers[ins.a as usize] = Value::boolean(false);
                } else {
                    self.top().registers[ins.a as usize] = result;
                }
            }
            Opcode::AsyncIterValue => {
                // `[iterRecord, result] -> [value]`. Read `value` via an
                // observable Get; an abrupt getter marks `[[Done]]` so a later
                // close is a no-op. The value is already unwrapped for an
                // async-from-sync iterator (the wrapper's continuation awaited
                // it), so no extra await is needed here.
                // (dst=r[a], record=r[b], result=r[c])。
                let result = self.top().registers[ins.c as usize].clone();
                let record = self.top().registers[ins.b as usize].clone();
                let value = match self.iterator_value(modules, &result) {
                    Ok(v) => v,
                    Err(error) => {
                        self.mark_iter_done(&record);
                        return Err(error);
                    }
                };
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::AsyncIterClose => {
                // record = r[a] — AsyncIteratorClose, completion-aware;
                // the return() result is AWAITED (replay-on-resume pattern).
                let record = self.top().registers[ins.a as usize].clone();
                return self.async_iter_close(modules, record);
            }
            Opcode::RequireObjectCoercible => {
                // r[a] 就地校验（读 b 写 a 覆写同槽）。
                let v = self.top().registers[ins.b as usize].clone();
                if v.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "cannot destructure null or undefined",
                    )));
                }
                self.top().registers[ins.a as usize] = v;
            }
            Opcode::ObjectKeys => {
                let v = self.top().registers[ins.b as usize].clone();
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
                self.top().registers[ins.a as usize] = Value::object(o);
            }

            // ---- registers / constants ----
            Opcode::LdaUndefined => self.top().registers[ins.a as usize] = Value::undefined(),
            Opcode::LdaNull => self.top().registers[ins.a as usize] = Value::null(),
            Opcode::LdaTrue => self.top().registers[ins.a as usize] = Value::boolean(true),
            Opcode::LdaFalse => self.top().registers[ins.a as usize] = Value::boolean(false),
            Opcode::LdaConst => {
                let v = module.constants.get(ins.b).clone();
                self.top().registers[ins.a as usize] = v;
            }
            Opcode::LdaFunction => {
                let f = self.function_value(module, module_index, ins.b as u32)?;
                self.top().registers[ins.a as usize] = Value::function(f);
            }
            Opcode::SetFunctionName => {
                let name = match module.constants.get(ins.b).data() {
                    ValueData::String(name) => name.as_str().to_string(),
                    _ => {
                        return Err(InterpError::Internal(
                            "SetFunctionName operand is not a string".into(),
                        ))
                    }
                };
                let mut value = self.top().registers[ins.a as usize].clone();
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
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::LdaThis => {
                let v = self.current_this()?;
                self.top().registers[ins.a as usize] = v;
            }
            Opcode::LdaNewTarget => {
                let value = self
                    .frames
                    .last()
                    .and_then(|frame| frame.new_target.clone())
                    .unwrap_or_else(Value::undefined);
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::LdaSuperBase => {
                let base = self.super_base_value()?;
                self.top().registers[ins.a as usize] = base;
            }
            Opcode::LdaUpvalue => {
                let v = self.top().upvalues[ins.b as usize]
                    .get()
                    .map_err(binding_error_value)?;
                self.top().registers[ins.a as usize] = v;
            }
            Opcode::StaUpvalue => {
                let v = self.top().registers[ins.b as usize].clone();
                let strict = self.step_strict;
                self.top().upvalues[ins.a as usize]
                    .set_mutable_with_strict(v, strict)
                    .map_err(binding_error_value)?;
            }
            Opcode::InitUpvalue => {
                let v = self.top().registers[ins.b as usize].clone();
                self.top().upvalues[ins.a as usize]
                    .initialize(v)
                    .map_err(binding_error_value)?;
            }
            Opcode::LdaLocal => {
                let cell = &self.top().locals[ins.b as usize];
                if let Some(v) = cell.get_inline() {
                    self.top().registers[ins.a as usize] = v;
                } else {
                    let v = cell.get().map_err(binding_error_value)?;
                    self.top().registers[ins.a as usize] = v;
                }
            }
            Opcode::LdaRestArgs => {
                let values = self
                    .top()
                    .arguments
                    .get(ins.b as usize..)
                    .unwrap_or_default()
                    .to_vec();
                let array = make_array(values, self.array_prototype());
                self.top().registers[ins.a as usize] = array;
            }
            Opcode::StaLocal => {
                let v = self.top().registers[ins.b as usize].clone();
                let strict = self.step_strict;
                let cell = &self.top().locals[ins.a as usize];
                if !cell.set_inline_mutable(v.clone()) {
                    cell.set_mutable_with_strict(v, strict)
                        .map_err(binding_error_value)?;
                }
            }
            Opcode::InitLocal => {
                let v = self.top().registers[ins.b as usize].clone();
                self.top().locals[ins.a as usize]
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
                let (slot, kind) = (ins.a, js_bytecode::local::BindingKind::from_u8(ins.b as u8));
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
            Opcode::Mov => {
                let v = self.top().registers[ins.b as usize].clone();
                self.top().registers[ins.a as usize] = v;
            }
            Opcode::SetCompletionValue => {
                let value = self.top().registers[ins.a as usize].clone();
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
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::SetClassHeritage => {
                // a=class（保持存活），b=superclass。
                let mut class = self.top().registers[ins.a as usize].clone();
                let superclass = self.top().registers[ins.b as usize].clone();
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
                self.top().registers[ins.a as usize] = class;
            }
            Opcode::SetClassInstanceInitializer => {
                let mut initializer = self.top().registers[ins.b as usize].clone();
                let mut class = self.top().registers[ins.a as usize].clone();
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
                self.top().registers[ins.a as usize] = class;
            }
            Opcode::DefineClassFieldKey => {
                // a=class（保持存活），b=key。
                let class = self.top().registers[ins.a as usize].clone();
                let key = self.top().registers[ins.b as usize].clone();
                let key = self.to_property_key_value(modules, key)?;
                {
                    let function = class.as_function().ok_or_else(|| {
                        InterpError::Internal("computed class key target is not a function".into())
                    })?;
                    function.class_field_keys.borrow_mut().push(key);
                }
                self.top().registers[ins.a as usize] = class;
            }
            Opcode::LoadClassFieldKey => {
                let key = self
                    .frames
                    .last()
                    .unwrap()
                    .class_field_keys
                    .as_ref()
                    .and_then(|keys| keys.borrow().get(ins.b as usize).cloned())
                    .ok_or_else(|| {
                        InterpError::Internal(format!(
                            "computed class key {} was not initialized",
                            ins.b
                        ))
                    })?;
                self.top().registers[ins.a as usize] = key;
            }
            Opcode::ActivateClassPrivateEnvironment => {
                let brands = self
                    .top()
                    .registers
                    .get(ins.a as usize)
                    .and_then(|v| v.as_function())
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
            Opcode::Add => self.op_add(modules, ins.a, ins.b, ins.c)?,
            Opcode::Sub => self.op_numeric_binary(modules, NumericBinOp::Sub, ins.a, ins.b, ins.c)?,
            Opcode::ToNumeric => self.op_to_numeric(modules, ins.a, ins.b)?,
            Opcode::ToString => self.op_to_string(modules, ins.a, ins.b)?,
            Opcode::Inc => self.op_update(modules, true, ins.a, ins.b)?,
            Opcode::Dec => self.op_update(modules, false, ins.a, ins.b)?,
            Opcode::Mul => self.op_numeric_binary(modules, NumericBinOp::Mul, ins.a, ins.b, ins.c)?,
            Opcode::Div => self.op_numeric_binary(modules, NumericBinOp::Div, ins.a, ins.b, ins.c)?,
            Opcode::Mod => self.op_numeric_binary(modules, NumericBinOp::Mod, ins.a, ins.b, ins.c)?,
            Opcode::Exp => self.op_numeric_binary(modules, NumericBinOp::Exp, ins.a, ins.b, ins.c)?,
            Opcode::BitAnd => self.op_numeric_binary(modules, NumericBinOp::BitAnd, ins.a, ins.b, ins.c)?,
            Opcode::BitOr => self.op_numeric_binary(modules, NumericBinOp::BitOr, ins.a, ins.b, ins.c)?,
            Opcode::BitXor => self.op_numeric_binary(modules, NumericBinOp::BitXor, ins.a, ins.b, ins.c)?,
            Opcode::Shl => self.op_numeric_binary(modules, NumericBinOp::Shl, ins.a, ins.b, ins.c)?,
            Opcode::Shr => self.op_numeric_binary(modules, NumericBinOp::Shr, ins.a, ins.b, ins.c)?,
            Opcode::Ushr => self.op_numeric_binary(modules, NumericBinOp::Ushr, ins.a, ins.b, ins.c)?,

            // ---- comparison ----
            Opcode::Eq => self.op_eq_loose(modules, ins.a, ins.b, ins.c)?,
            Opcode::StrictEq => self.cmp_reg(ins.a, ins.b, ins.c, eq_strict),
            Opcode::Lt => self.op_compare(modules, OrdDir::Lt, ins.a, ins.b, ins.c)?,
            Opcode::Le => self.op_compare(modules, OrdDir::Le, ins.a, ins.b, ins.c)?,
            Opcode::Gt => self.op_compare(modules, OrdDir::Gt, ins.a, ins.b, ins.c)?,
            Opcode::Ge => self.op_compare(modules, OrdDir::Ge, ins.a, ins.b, ins.c)?,
            Opcode::Instanceof => {
                let b = self.top().registers[ins.c as usize].clone();
                let a = self.top().registers[ins.b as usize].clone();
                let result = self.instanceof_operator(modules, &a, &b)?;
                self.top().registers[ins.a as usize] = Value::boolean(result);
            }
            Opcode::In => {
                let object = self.top().registers[ins.b as usize].clone();
                let key = self.top().registers[ins.c as usize].clone();
                if !is_object_value(&object) {
                    return Err(InterpError::Throw(type_error(
                        "right-hand side of 'in' is not an object",
                    )));
                }
                // ToPropertyKey runs as part of HasProperty, i.e. AFTER the
                // right-hand side is type-checked (§13.10.2).
                let key = self.to_property_key_value(modules, key)?;
                let result = self.has_property_observable(modules, &object, &key)?;
                self.top().registers[ins.a as usize] = Value::boolean(result);
            }

            // ---- unary ----
            Opcode::Neg => self.op_numeric_unary(modules, UnaryOp::Neg, ins.a, ins.b)?,
            Opcode::Pos => self.op_numeric_unary(modules, UnaryOp::Pos, ins.a, ins.b)?,
            Opcode::Not => {
                let b = is_falsy(&self.top().registers[ins.b as usize]);
                self.top().registers[ins.a as usize] = Value::boolean(b);
            }
            Opcode::BitNot => self.op_numeric_unary(modules, UnaryOp::BitNot, ins.a, ins.b)?,
            Opcode::Typeof => self.unary_reg(ins.a, ins.b, typeof_),
            Opcode::Void => {
                self.top().registers[ins.a as usize] = Value::undefined();
            }

            // ---- globals ----
            Opcode::GetGlobal => {
                let name = match module.constants.get(ins.b).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                // GlobalEnvironmentRecord.HasBinding: the Declarative sub-record
                // (`global_lexical`, top-level let/const/class) shadows the
                // Object sub-record (global object properties) and the intrinsics
                // cache. A TDZ cell here surfaces ReferenceError via `Cell::get`.
                if let Some(cell) = self.dynamic_binding_cell(name) {
                    let value = cell.get().map_err(binding_error_value)?;
                    self.top().registers[ins.a as usize] = value;
                    return Ok(Step::More);
                }
                let lexical_cell = match module.constants.get(ins.b).data() {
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
                self.top().registers[ins.a as usize] = v;
            }
            Opcode::GetGlobalObject => {
                let name = match module.constants.get(ins.b).data() {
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
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::TypeofGlobal => {
                let name = match module.constants.get(ins.b).data() {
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
                    self.top().registers[ins.a as usize] = typeof_(value);
                    return Ok(Step::More);
                }
                let lexical_cell = match module.constants.get(ins.b).data() {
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
                self.top().registers[ins.a as usize] = match value {
                    Some(value) => typeof_(value),
                    None => Value::string("undefined"),
                };
            }
            Opcode::SetGlobal => {
                let v = self.top().registers[ins.b as usize].clone();
                let name = match module.constants.get(ins.a).data() {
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
                let lexical_cell = match module.constants.get(ins.a).data() {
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
                let value = self.top().registers[ins.b as usize].clone();
                let name = match module.constants.get(ins.a).data() {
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
                let name = match module.constants.get(ins.b).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let cell = match module.constants.get(ins.b).data() {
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
                self.top().registers[ins.a as usize] = v;
            }
            Opcode::SetGlobalLexical => {
                let value = self.top().registers[ins.b as usize].clone();
                let name = match module.constants.get(ins.a).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let cell = match module.constants.get(ins.a).data() {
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
                let value = self.top().registers[ins.b as usize].clone();
                let name = match module.constants.get(ins.a).data() {
                    ValueData::String(s) => s.as_str(),
                    _ => "",
                };
                let cell = match module.constants.get(ins.a).data() {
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
                let value = self.top().registers[ins.a as usize].clone();
                let object = self.to_object(&value)?;
                self.top().with_environments.push(object);
            }
            Opcode::LeaveWith => {
                self.top().with_environments.pop().ok_or_else(|| {
                    InterpError::Internal("unbalanced object Environment Record".into())
                })?;
            }
            Opcode::GetName | Opcode::TypeofName => {
                let name = constant_string(module, ins.b);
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
                self.top().registers[ins.a as usize] = if ins.op == Opcode::TypeofName {
                    typeof_(value)
                } else {
                    value
                };
            }
            Opcode::GetNameForCall => {
                // a=Reg2 双写 [this, callee]。
                let name = constant_string(module, ins.b);
                let (this_value, function) = self.resolve_name_for_call(modules, module, name)?;
                let frame = self.top();
                frame.registers[ins.a as usize] = this_value;
                frame.registers[ins.a as usize + 1] = function;
            }
            Opcode::SetName | Opcode::SetNameStrict => {
                let value = self.top().registers[ins.b as usize].clone();
                let name = constant_string(module, ins.a);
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
                // a=ref_id, b=name_const（名字直接取常量池，不再经寄存器）。
                let name = match module.constants.get(ins.b).data() {
                    ValueData::String(name) => name.as_str().to_string(),
                    _ => {
                        return Err(InterpError::Internal(
                            "PrepareNameRef operand is not a string".into(),
                        ))
                    }
                };
                let reference = self.resolve_binding_reference(
                    modules,
                    module,
                    &name,
                    ins.op == Opcode::PrepareNameRefStrict,
                )?;
                self.top().binding_references.insert(ins.a, reference);
            }
            Opcode::GetNameRef => {
                let reference = self
                    .top()
                    .binding_references
                    .get(&ins.b)
                    .cloned()
                    .ok_or_else(|| {
                        InterpError::Internal("prepared identifier Reference is missing".into())
                    })?;
                let value = self.get_binding_reference_value(modules, &reference)?;
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::PutNameRef => {
                let value = self.top().registers[ins.b as usize].clone();
                let reference = self
                    .top()
                    .binding_references
                    .remove(&ins.a)
                    .ok_or_else(|| {
                        InterpError::Internal("prepared identifier Reference is missing".into())
                    })?;
                self.put_binding_reference_value(modules, reference, value)?;
            }
            Opcode::DeleteName => {
                let name = constant_string(module, ins.b);
                let deleted = if let Some(object) = self.with_binding_object(modules, &name)? {
                    delete_property(&object, &Value::string(name.as_str()))
                } else {
                    self.delete_static_name(module, &name)
                };
                self.top().registers[ins.a as usize] = Value::boolean(deleted);
            }
            Opcode::DeleteGlobal => {
                let name = match module.constants.get(ins.b).data() {
                    ValueData::String(s) => s.as_str().to_string(),
                    _ => String::new(),
                };
                if let Some(deleted) = self.delete_dynamic_binding(&name) {
                    self.top().registers[ins.a as usize] = Value::boolean(deleted);
                    return Ok(Step::More);
                }
                let deleted = self.delete_global_object_binding(&name);
                self.top().registers[ins.a as usize] = Value::boolean(deleted);
            }

            // ---- control flow ----
            Opcode::Jump => {
                self.top().pc = ins.a as usize;
            }
            Opcode::AbruptJump => {
                let spec =
                    func_ref(module, self.top().func_index).abrupt_jumps[ins.a as usize];
                // An abrupt completion originating inside a finally replaces
                // the completion that entered that finally.
                self.top().completion = None;
                self.continue_abrupt_jump(spec.target_pc as usize, spec.handler_count)?;
            }
            Opcode::JumpIfTrue => {
                let v = self.top().registers[ins.b as usize].clone();
                if is_truthy(&v) {
                    self.top().pc = ins.a as usize;
                }
            }
            Opcode::JumpIfFalse => {
                let v = self.top().registers[ins.b as usize].clone();
                if is_falsy(&v) {
                    self.top().pc = ins.a as usize;
                }
            }
            Opcode::JumpIfNullish => {
                let value = self.top().registers[ins.b as usize].clone();
                if value.is_nullish() {
                    self.top().pc = ins.a as usize;
                }
            }
            Opcode::Return => {
                let ret = self.frames.last().unwrap().registers[ins.a as usize].clone();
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
                let v = self.top().registers[ins.a as usize].clone();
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
                let spec = func_ref(module, idx).handlers[ins.a as usize];
                self.top().try_stack.push(crate::frame::ActiveTry {
                    catch_pc: spec.catch_pc,
                    finally_pc: spec.finally_pc,
                    catch_reg: spec.catch_reg,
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
                let yielded = self.frames.last().unwrap().registers[ins.b as usize].clone();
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
                let awaited = self.top().registers[ins.b as usize].clone();
                return self.suspend_async_await(modules, awaited, true, AsyncAwaitSite::Plain);
            }
            Opcode::AsyncGeneratorAwaitReturn => {
                let awaited = self.top().registers[ins.b as usize].clone();
                return self.suspend_generator(
                    modules,
                    awaited,
                    false,
                    SuspendYield::AsyncAwait(
                        js_runtime::value::AsyncGeneratorAwaitSite::ReturnExpression,
                    ),
                );
            }

            // ---- calls（staging 连续寄存器区；dst=ins.a，invoke 记 ret_dst） ----
            Opcode::Call => {
                let (callee, args) = staging_args(self, ins.b, 1, ins.c);
                self.invoke(modules, callee, args, Value::undefined(), false, None, ins.a)?;
            }
            Opcode::CallWithArgumentList | Opcode::CallDirectEvalWithArgumentList => {
                let arguments = self.top().registers[ins.c as usize].clone();
                let args = argument_list_values(&arguments)?;
                let callee = self.top().registers[ins.b as usize].clone();
                let intrinsic_eval = ins.op == Opcode::CallDirectEvalWithArgumentList
                    && self.is_current_realm_eval(&callee);
                if intrinsic_eval {
                    let input = args.into_iter().next().unwrap_or_else(Value::undefined);
                    let site_pc = self.top().pc.saturating_sub(1) as u32;
                    let value = self.eval_value(modules, input, true, Some(site_pc))?;
                    self.top().registers[ins.a as usize] = value;
                } else {
                    self.invoke(modules, callee, args, Value::undefined(), false, None, ins.a)?;
                }
            }
            Opcode::CallDirectEval => {
                let (callee, args) = staging_args(self, ins.b, 1, ins.c);
                let intrinsic_eval = self.is_current_realm_eval(&callee);
                if intrinsic_eval {
                    let input = args.into_iter().next().unwrap_or_else(Value::undefined);
                    let site_pc = self.top().pc.saturating_sub(1) as u32;
                    let value = self.eval_value(modules, input, true, Some(site_pc))?;
                    self.top().registers[ins.a as usize] = value;
                } else {
                    self.invoke(modules, callee, args, Value::undefined(), false, None, ins.a)?;
                }
            }
            Opcode::CallMethod => {
                // staging：r[b]=this, r[b+1]=callee, args 于 [b+2..b+2+c)。
                let (args, this, callee) = {
                    let n = ins.c as usize;
                    let frame = self.frames.last().unwrap();
                    let base = ins.b as usize;
                    let a: Vec<Value> =
                        frame.registers[base + 2..base + 2 + n].to_vec();
                    let mut callee = frame.registers[base + 1].clone();
                    let this = frame.registers[base].clone();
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
                let dst = ins.a;
                self.invoke(modules, callee, args, this, false, None, dst)?;
            }
            Opcode::CallMethodWithArgumentList => {
                // a=dst, b=this, c=callee, d=list。
                let arguments = self.top().registers[ins.d as usize].clone();
                let args = argument_list_values(&arguments)?;
                let mut callee = self.top().registers[ins.c as usize].clone();
                let this = self.top().registers[ins.b as usize].clone();
                inherit_method_context(&this, &mut callee);
                self.invoke(modules, callee, args, this, false, None, ins.a)?;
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
                // 双写 [a]=newTarget, [a+1]=superConstructor。
                let frame = self.top();
                frame.registers[ins.a as usize] = new_target;
                frame.registers[ins.a as usize + 1] = superclass;
            }
            Opcode::CallSuper | Opcode::CallSuperWithArgumentList => {
                // CallSuper：b=staging base（[newTarget, superConstructor]），
                // c=argc（u16::MAX = 转发 frame.arguments）；List 变体
                // b=base、c=list_reg。
                let args = if ins.op == Opcode::CallSuperWithArgumentList {
                    let arguments = self.top().registers[ins.c as usize].clone();
                    argument_list_values(&arguments)?
                } else if ins.c == u16::MAX {
                    self.frames.last().unwrap().arguments.clone()
                } else {
                    let base = ins.b as usize + 2;
                    let count = ins.c as usize;
                    self.frames.last().unwrap().registers[base..base + count].to_vec()
                };
                let superclass = self.top().registers[ins.b as usize + 1].clone();
                let new_target = self.top().registers[ins.b as usize].clone();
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
                frame.registers[ins.a as usize] = result;
            }
            Opcode::SetSuperProp => {
                // a=base, b=receiver, c=key, d=value。
                let base = self.top().registers[ins.a as usize].clone();
                let receiver = self.top().registers[ins.b as usize].clone();
                let key = self.top().registers[ins.c as usize].clone();
                let value = self.top().registers[ins.d as usize].clone();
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
                // a=dst, b=base, c=receiver, d=key_reg（转换写回 d）。
                let base = self.top().registers[ins.b as usize].clone();
                let receiver = self.top().registers[ins.c as usize].clone();
                let key = self.top().registers[ins.d as usize].clone();
                if base.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "cannot read a property through a null super base",
                    )));
                }
                let converted = self.to_property_key_value(modules, key)?;
                let value = self.get_property_value(modules, &base, &converted, &receiver)?;
                self.top().registers[ins.d as usize] = converted;
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::NewObject => {
                let o = js_runtime::object::ObjectData::new_handle();
                o.borrow_mut().proto = self.object_prototype();
                self.top().registers[ins.a as usize] = Value::object(o);
            }
            Opcode::NewRegex => {
                // Constant holds exact UTF-16
                // "<pattern-code-unit-length>:<pattern><flags>".
                let combined = match module.constants.get(ins.b).data() {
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
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::NewArray => {
                // a=dst, b=staging base, c=count。元素直装 `elements` 稠密
                // 向量(旧实现逐元素 properties.insert:每索引一次 String 堆
                // 分配+哈希插入,且首次 ArrayPush 时 set_dense_element 还会
                // resize hole 前缀造成 elements/properties 双存)。编译器侧
                // 常规字面量(无 hole/spread)才用元素装载形态;hole/spread
                // 路径恒为 NewArray(0),不依赖装载语义。
                let base = ins.b as usize;
                let n = ins.c as usize;
                let args: Vec<Value> =
                    self.frames.last().unwrap().registers[base..base + n].to_vec();
                let o = js_runtime::object::ObjectData::new_handle();
                {
                    let mut obj = o.borrow_mut();
                    obj.class = "Array";
                    obj.set_is_exotic_array(true);
                    obj.proto = self.array_prototype();
                    obj.elements = Some(args);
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
                self.top().registers[ins.a as usize] = Value::object(o);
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
                let key = (self.realm_id, code_id, func_index as u32, ins.b);
                // Bind the cache lookup to a local so the persistent `Ref` is
                // dropped at the end of this statement — otherwise NLL keeps it
                // alive across the `else`/`None` branch and the subsequent
                // `borrow_mut` trips "RefCell already borrowed".
                let cached = self.persistent.borrow().get_template(key);
                let value = match cached {
                    Some(value) => value,
                    None => {
                        let site =
                            &func_ref(module, func_index).template_sites[ins.b as usize];
                        let value = create_template_object(site);
                        self.persistent
                            .borrow_mut()
                            .insert_template(key, value.clone());
                        value
                    }
                };
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::GetImportMeta => {
                let value = self.get_import_meta_value()?;
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::GetNamedProp => {
                // 静态名融合：a=dst, b=obj, c=name 常量。
                let obj = self.top().registers[ins.b as usize].clone();
                let key = match module.constants.get(ins.c).data() {
                    ValueData::String(k) => Value::string(k.as_str()),
                    _ => Value::string(""),
                };
                if obj.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot read properties of null or undefined (reading property)",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                let value = self.get_property_value(modules, &obj, &key, &obj)?;
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::SetNamedProp | Opcode::SetNamedPropStrict => {
                // 静态名融合：a=obj, b=name 常量, c=value。
                let obj = self.top().registers[ins.a as usize].clone();
                let value = self.top().registers[ins.c as usize].clone();
                let key = match module.constants.get(ins.b).data() {
                    ValueData::String(k) => Value::string(k.as_str()),
                    _ => Value::string(""),
                };
                if obj.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot set properties of null or undefined (setting property)",
                    )));
                }
                let key = self.to_property_key_value(modules, key)?;
                let strict = ins.op == Opcode::SetNamedPropStrict || self.step_strict;
                let target = self.to_object(&obj)?;
                if !self.set_property_value(modules, &target, &key, value, &obj)? && strict {
                    return Err(InterpError::Throw(type_error("property assignment failed")));
                }
            }
            Opcode::GetProp => {
                let key = self.top().registers[ins.c as usize].clone();
                let obj = self.top().registers[ins.b as usize].clone();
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
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::SetProp | Opcode::SetPropStrict => {
                // a=obj, b=key, c=value（值寄存器保持存活：赋值表达式值）。
                let obj = self.top().registers[ins.a as usize].clone();
                let key = self.top().registers[ins.b as usize].clone();
                let value = self.top().registers[ins.c as usize].clone();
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
                // a=dst, b=base, c=ref_id：null 检查 base、读 ref 条目中
                // PrepareMemberRef 转换好的 key、Get。值写 a。
                let obj = self.top().registers[ins.b as usize].clone();
                if obj.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot read properties of null or undefined (reading property)",
                    )));
                }
                let converted = match self.top().member_keys.get(ins.c as usize) {
                    Some(k) => k.clone(),
                    None => {
                        return Err(InterpError::Internal(
                            "GetMemberRef references an unprepared ref slot".into(),
                        ))
                    }
                };
                let value = self.get_property_value(modules, &obj, &converted, &obj)?;
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::PrepareMemberRef => {
                // a=ref_id, b=key_reg：ToPropertyKey 恰一次存进 member_keys
                // ref 条目（复合成员赋值跨 get+set 复用）。base 恒在 key 槽
                // 下方（prepare 布局 obj@P/key@P+1）——null 检查先于 key 转换
                //（`null[k] += r` 抛 TypeError，不跑 toString）。
                let base = self.top().registers[ins.b as usize - 1].clone();
                if base.is_nullish() {
                    return Err(InterpError::Throw(type_error(
                        "Cannot read properties of null or undefined (preparing property key)",
                    )));
                }
                let key = self.top().registers[ins.b as usize].clone();
                let converted = self.to_property_key_value(modules, key)?;
                let frame = self.top();
                let idx = ins.a as usize;
                if frame.member_keys.len() <= idx {
                    frame.member_keys.resize(idx + 1, Value::undefined());
                }
                frame.member_keys[idx] = converted;
            }
            Opcode::LdaRefKey => {
                // 把 ref 条目 b 的转换后 key 物化到寄存器 a。
                let key = match self.top().member_keys.get(ins.b as usize) {
                    Some(k) => k.clone(),
                    None => {
                        return Err(InterpError::Internal(
                            "LdaRefKey references an unprepared ref slot".into(),
                        ))
                    }
                };
                self.top().registers[ins.a as usize] = key;
            }
            Opcode::DefineDataProperty
            | Opcode::DefineMethod
            | Opcode::DefineObjectMethod
            | Opcode::DefineObjectPropertyNamed
            | Opcode::DefineObjectPropertyComputed => {
                // 新 ISA：a=obj, b=key(reg)/const/computed reg, c=value。
                // （DefineObjectPropertyNamed 的 b 是值、c 是常量——分支处理。）
                let (object, key, value) = if ins.op == Opcode::DefineObjectPropertyNamed {
                    let object = self.top().registers[ins.a as usize].clone();
                    let key = match module.constants.get(ins.c).data() {
                        ValueData::String(s) => Value::string(s.as_str()),
                        _ => Value::string(""),
                    };
                    let value = self.top().registers[ins.b as usize].clone();
                    let key = self.to_property_key_value(modules, key)?;
                    (object, key, value)
                } else {
                    let object = self.top().registers[ins.a as usize].clone();
                    let key = self.top().registers[ins.b as usize].clone();
                    let key = self.to_property_key_value(modules, key)?;
                    let value = self.top().registers[ins.c as usize].clone();
                    (object, key, value)
                };
                let mut value = value;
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
                // under a (computed or static) key is named after the key at
                // runtime — DefineObjectPropertyNamed/Computed both carry
                // SetFunctionName semantics.
                if matches!(
                    ins.op,
                    Opcode::DefineObjectPropertyNamed | Opcode::DefineObjectPropertyComputed
                ) && value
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
                                | Opcode::DefineObjectPropertyComputed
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
                let prototype = self.top().registers[ins.b as usize].clone();
                let object = self.top().registers[ins.a as usize].clone();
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
                let key = self.top().registers[ins.b as usize].clone();
                let key = self.to_property_key_value(modules, key)?;
                let object = self.top().registers[ins.a as usize].clone();
                let mut function = self.top().registers[ins.c as usize].clone();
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
                // a=dst, b=obj, c=私有名常量。
                let object = self.top().registers[ins.b as usize].clone();
                let private_name = self.private_name(module, ins.c)?;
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
                self.top().registers[ins.a as usize] = value;
            }
            Opcode::SetPrivate => {
                let object = self.top().registers[ins.a as usize].clone();
                let value = self.top().registers[ins.c as usize].clone();
                let private_name = self.private_name(module, ins.b)?;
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
                let object = self.top().registers[ins.a as usize].clone();
                let mut value = if matches!(
                    ins.op,
                    Opcode::DefinePrivateMethodTemplate
                        | Opcode::DefinePrivateGetterTemplate
                        | Opcode::DefinePrivateSetterTemplate
                ) {
                    let f = self.function_value(module, module_index, ins.c as u32)?;
                    Value::function(f)
                } else {
                    self.top().registers[ins.c as usize].clone()
                };
                let private_name = self.private_name(module, ins.b)?;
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
                // a=dst, b=obj, c=私有名常量。
                let object = self.top().registers[ins.b as usize].clone();
                let private_name = self.private_name(module, ins.c)?;
                let handle = obj_as_object(&object).ok_or_else(|| {
                    InterpError::Throw(type_error(
                        "right-hand side of private `in` is not an object",
                    ))
                })?;
                let present = handle.borrow().private_elements.contains_key(&private_name);
                self.top().registers[ins.a as usize] = Value::boolean(present);
            }
            Opcode::CopyDataProperties => {
                // Frozen contract: `[target, source, excluded] -> [target]`.
                // `excluded` is an Array of already-selected Property Keys
                // (object-rest) or an empty Array (object spread). The
                // implementation lives on the Interpreter itself so it can route
                // Get/[[GetOwnProperty]]/[[OwnPropertyKeys]] through the
                // observable property pipeline (accessor getters + Proxy traps).
                let excluded_array = self.top().registers[ins.d as usize].clone();
                let source = self.top().registers[ins.c as usize].clone();
                let target = self.top().registers[ins.b as usize].clone();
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
                self.top().registers[ins.a as usize] = target;
            }
            Opcode::DeleteProp | Opcode::DeletePropStrict
            | Opcode::DeleteNamedProp | Opcode::DeleteNamedPropStrict => {
                let (object, key) = match ins.op {
                    Opcode::DeleteNamedProp | Opcode::DeleteNamedPropStrict => {
                        let object = self.top().registers[ins.b as usize].clone();
                        let key = match module.constants.get(ins.c).data() {
                            ValueData::String(s) => Value::string(s.as_str()),
                            _ => Value::string(""),
                        };
                        (object, key)
                    }
                    _ => {
                        let key = self.top().registers[ins.c as usize].clone();
                        let object = self.top().registers[ins.b as usize].clone();
                        (object, key)
                    }
                };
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
                self.top().registers[ins.a as usize] = Value::boolean(deleted);
            }
            Opcode::DeleteSuperProp => {
                // a=base, b=receiver, c=key_reg（求值后拒绝）。
                return Err(InterpError::Throw(crate::builtins::error_ctor(
                    &Value::undefined(),
                    &[Value::string("cannot delete a super property")],
                    "ReferenceError",
                )));
            }
            Opcode::New | Opcode::NewWithArgumentList => {
                let (callee, args) = if ins.op == Opcode::NewWithArgumentList {
                    let arguments = self.top().registers[ins.c as usize].clone();
                    let args = argument_list_values(&arguments)?;
                    let callee = self.top().registers[ins.b as usize].clone();
                    (callee, args)
                } else {
                    staging_args(self, ins.b, 1, ins.c)
                };
                let value = self.construct_value(modules, callee.clone(), args, callee)?;
                self.top().registers[ins.a as usize] = value;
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
                let options = if ins.op == Opcode::DynamicImportSource {
                    Value::undefined()
                } else {
                    self.top().registers[ins.c as usize].clone()
                };
                let source = self.top().registers[ins.b as usize].clone();
                let promise = crate::builtins::promise_pending(self);
                let specifier = match self
                    .to_primitive(modules, source, ToPrimitiveHint::String)
                    .and_then(|primitive| to_string_of_primitive(&primitive))
                {
                    Ok(specifier) => specifier,
                    Err(InterpError::Throw(reason)) => {
                        crate::builtins::reject_promise(self, promise.clone(), reason);
                        self.top().registers[ins.a as usize] = Value::object(promise);
                        return Ok(Step::More);
                    }
                    Err(error @ InterpError::Internal(_)) => return Err(error),
                };
                let attributes = match self.dynamic_import_attributes(modules, options) {
                    Ok(attributes) => attributes,
                    Err(InterpError::Throw(reason)) => {
                        crate::builtins::reject_promise(self, promise.clone(), reason);
                        self.top().registers[ins.a as usize] = Value::object(promise);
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
                let request_index = ins.d as usize;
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
                self.top().registers[ins.a as usize] = Value::object(promise);
            }

            Opcode::NullishCoal => self.op_eq_nullish_coal(ins.a, ins.b, ins.c)?,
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
            ret_dst,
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
                f.ret_dst,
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
                self.deliver_caller_value(ret_dst, Value::object(promise));
                return Ok(Step::More);
            }
            if self.frames.is_empty() {
                return Ok(Step::Done(Value::undefined()));
            }
            self.deliver_caller_value(ret_dst, iter_result(ret, true));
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
        self.deliver_caller_value(ret_dst, ret);
        Ok(Step::More)
    }

    /// Reference to the topmost frame, if any (the dispatcher may have popped
    /// the frame during exception unwinding — used defensively by close).
    pub(crate) fn top_opt(&self) -> Option<&CallFrame> {
        self.frames.last()
    }
}
