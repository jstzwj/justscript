//! 寄存器机 ISA（阶段 10）。
//!
//! 阶段 10 把 operand stack 换成编译期分配的**寄存器文件**：每函数
//! `register_count` 个 `Value` 槽（`CallFrame.registers`），指令显式携带
//! 寄存器号。局部变量仍是 `Vec<Cell>`（upvalue 捕获/TDZ/binding_references
//! 语义面不动）——寄存器只承载：表达式临时值、调用参数 staging、异常落点
//! （`RegHandlerSpec::catch_reg`）、生成器/await 恢复落点（`a` 槽）。
//!
//! 编码：`Instruction { op, a, b, c, d }`，4 个 u16 槽。调用家族用
//! `b=staging base, c=argc` 借用调用者寄存器连续区（`Call`：
//! `[callee, args...]`；`CallMethod`：`[this, callee, args...]`），被调者
//! `build_locals` 直接吃 `&[Value]`，无 Vec 分配无反转。
//!
//! 静态命名属性融合进操作数（`GetNamedProp a=dst, b=obj, c=const`），消灭
//! 每属性访问一条 LdaConst。栈搬运 opcode（Pop/Dup/Swap）死亡；短路
//! `&&`/`||` 由 JumpIf*（**读不消耗**）完成，LogicalAnd/LogicalOr 随之
//! 死亡（栈机版本就只是畸形 AST 的防御臂）。
//!
//! 校验分两层（`verify_reg`）：`signature(op)` 给每槽静态角色（索引上界
//! 与未使用槽必须为 0）；**def-use 活性数据流**沿 CFG 传播"已定义寄存器"
//! 位图（merge 点取交集 = must-defined 分析），每条指令的读寄存器必须在
//! 所有到达路径上已定义。这比水位模拟更精确：语句边界处编译器 freereg
//! 下降无 opcode 承载，位图交集在 merge 点天然正确；TryBegin→catch 的边
//! 只保证 try 入口处已定义的寄存器（表达式进行中抛出时，try 体内新定义
//! 的寄存器不保证存活）。
//!
//! IC（阶段 9 证伪、编译期关闭）不占指令槽；未来复活用 pc→ic_idx 侧表。

use crate::local::BindingKind;

/// 一条指令：opcode + 4 个 u16 操作数槽。槽语义由 [`signature`] 决定；
/// 未使用的槽必须为 0（verify 强制）。
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[cfg_attr(feature = "aot", derive(serde::Serialize, serde::Deserialize))]
pub struct Instruction {
    pub op: Opcode,
    pub a: u16,
    pub b: u16,
    pub c: u16,
    pub d: u16,
}

impl Instruction {
    pub const fn array_segment(&self) -> usize {
        self.b as usize | ((self.c as usize) << 16)
    }

    pub const fn new(op: Opcode) -> Instruction {
        Instruction { op, a: 0, b: 0, c: 0, d: 0 }
    }
    pub const fn a(op: Opcode, a: u16) -> Instruction {
        Instruction { op, a, b: 0, c: 0, d: 0 }
    }
    pub const fn ab(op: Opcode, a: u16, b: u16) -> Instruction {
        Instruction { op, a, b, c: 0, d: 0 }
    }
    pub const fn abc(op: Opcode, a: u16, b: u16, c: u16) -> Instruction {
        Instruction { op, a, b, c, d: 0 }
    }
    pub const fn abcd(op: Opcode, a: u16, b: u16, c: u16, d: u16) -> Instruction {
        Instruction { op, a, b, c, d }
    }
}

/// 寄存器机 opcode 集。名称与栈机版保持一致（语义平移 + 操作数寄存器化）。
/// 相对栈机：Pop/Dup/Swap/LogicalAnd/LogicalOr 死亡；新增 GetNamedProp/
/// SetNamedProp(SetPropStrict)/DeleteNamedProp(Strict) 静态名融合与
/// LdaRefKey（ref 转换后 key 物化回寄存器）。
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
#[cfg_attr(feature = "aot", derive(serde::Serialize, serde::Deserialize))]
pub enum Opcode {
    // --- 装载（a=dst） -----------------------------------------------
    /// `a ← constants[b]`。
    LdaConst,
    /// `a ← locals[b]`。
    LdaLocal,
    /// `a ←` 当前调用 arguments 自索引 `b` 起的剩余参数（rest 形参）。
    LdaRestArgs,
    /// `a ← undefined`。
    LdaUndefined,
    /// `a ← null`。
    LdaNull,
    /// `a ← true`。
    LdaTrue,
    /// `a ← false`。
    LdaFalse,
    /// `a ←` 当前 this 绑定。
    LdaThis,
    /// `a ←` 当前函数 Environment Record 的 [[NewTarget]]（普通调用为
    /// undefined；箭头帧持词法值）。
    LdaNewTarget,
    /// `a ←` 活动方法的 super base（`[[HomeObject]].[[Prototype]]`）。
    /// 发射于 computed key 求值后、ToPropertyKey 前。
    LdaSuperBase,
    /// `a ← upvalues[b]`。
    LdaUpvalue,
    /// `a ←` 函数表索引 `b`（1-based，0=main）的函数值。
    LdaFunction,
    /// 寄存器 `a` 的值经 SetFunctionName 以字符串常量 `b` 命名（原地更新；
    /// 匿名 function/class/arrow 的命名求值）。
    SetFunctionName,
    /// `a ← r[b]`：值归位（member 赋值的 prepare 钉住区上方值回落表达式
    /// 槽，保参数/数组元素的单槽占位连续性）。
    Mov,

    // --- 存储（a=目标槽, b=src；src 保持存活——赋值表达式值仍在 b） ---
    /// `locals[a] ← r[b]`。
    StaLocal,
    /// `upvalues[a] ← r[b]`。
    StaUpvalue,
    /// InitializeBinding：`locals[a] ← r[b]`，TDZ 一次性初始化。
    InitLocal,
    /// InitializeBinding 经 upvalue 表。
    InitUpvalue,
    /// 为局部槽 `a` 铸造 [`BindingKind::b`] 的新绑定 cell，替换槽上现有
    /// cell（逐块/逐迭代 fresh binding）。旧 cell 已被闭包持有的照旧共享
    ///（`Cell` 是共享 `Rc`）。槽与 kind 分槽携带（栈机版打包进单一 u16
    /// 的高 2 位，装不下 FunctionName=4——本 ISA 顺带消灭该截断隐患）。
    RenewLocal,

    // --- completion（帧字段，非寄存器；eval/script 结果） -------------
    /// `r[a]` 写入帧 Completion Record。
    SetCompletionValue,
    /// Completion Record 值置 undefined。
    SetCompletionUndefined,
    /// `a ←` 帧 Completion Record 值（空值代 undefined）。
    LoadCompletionValue,

    // --- 算术/二元（a=dst, b=lhs, c=rhs） -----------------------------
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    /// `a ← ToNumeric(r[b])`（对象经 valueOf 恰一次）。发射于更新目标
    /// load 之后；`Inc`/`Dec` 是纯 ±1/±1n 增量，**不得**重跑 ToNumeric
    ///（会二次调 valueOf）。
    ToNumeric,
    /// `a ← ToString(r[b])`（String hint 的 ToPrimitive）。模板替换用它
    /// 而非 `Add`（Default hint 的可观察顺序不同）。
    ToString,
    /// `a ← r[b] ± 1`（BigInt 单位 1n）。
    Inc,
    Dec,
    Eq,
    StrictEq,
    Lt,
    Le,
    Gt,
    Ge,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
    /// `a ← r[c] in r[b]`。右操作数非对象抛 TypeError。
    In,
    /// `??` 的非短路二元形态（操作数均已求值；正常 `??` 短路由
    /// JumpIfNullish 完成）。
    NullishCoal,

    // --- 一元（a=dst, b=src） -----------------------------------------
    Neg,
    Pos,
    Not,
    BitNot,
    Typeof,
    Void,
    /// `a ← r[b] instanceof r[c]`。
    Instanceof,

    // --- 属性 ----------------------------------------------------------
    /// 动态键读：`a ← r[b][r[c]]`（key 寄存器）。
    GetProp,
    /// 静态名读（新融合）：`a ← r[b][constants[c]]`。
    GetNamedProp,
    /// 动态键写：`r[a][r[b]] ← r[c]`；赋值表达式值 = `r[c]`（保持存活）。
    SetProp,
    SetPropStrict,
    /// 静态名写（新融合）：`r[a][constants[b]] ← r[c]`。
    SetNamedProp,
    SetNamedPropStrict,
    /// 动态键删除：`a ← delete r[b][r[c]]`。
    DeleteProp,
    DeletePropStrict,
    /// 静态名删除（新融合）：`a ← delete r[b][constants[c]]`。
    DeleteNamedProp,
    DeleteNamedPropStrict,
    /// 复合成员读（`a[p] op= …`、`a[p]++`）：null 检查 base、ToPropertyKey
    /// 恰一次（转换后 key 存 ref 条目），读当前值。`a=dst, b=base_reg,
    /// c=ref_id`。
    GetMemberRef,
    /// 复合成员/key 预解析：`a=ref_id, b=key_reg`——ToPropertyKey 恰一次
    /// 并把转换后 key 存进 ref 条目。base 留在寄存器供后续 Get/SetProp。
    PrepareMemberRef,
    /// 把 ref 条目 `b` 的转换后 key 物化到寄存器 `a`（复合成员写回的
    /// SetProp key 操作数；ToPropertyKey 幂等，用户转换恰一次跨 get+set）。
    LdaRefKey,
    /// super 属性写：`a=base, b=receiver, c=key_reg, d=value`。
    SetSuperProp,
    /// super 属性读：`a=dst, b=base, c=receiver, d=key_reg`。转换后 key
    /// **写回 `r[d]`**（随后的 SetSuperProp 复用——用户转换恰一次跨
    /// get+set）。
    GetSuperProp,
    /// super 属性 delete（求值后拒绝：TypeError）。`a=base, b=receiver,
    /// c=key_reg`。
    DeleteSuperProp,
    /// Annex B：CallExpression 作赋值/更新目标（`f() = 1`）。callee 已
    /// 运行（副作用），此 opcode 抛 ReferenceError。
    ThrowCallTarget,

    // --- 定义属性/对象字面量 ------------------------------------------
    /// `a=obj, b=key_reg, c=value`（enumerable:true）。
    DefineDataProperty,
    /// 对象字面量属性值可能需 SetFunctionName：匿名函数以 key 命名
    ///（Symbol 作 `[desc]`）。`a=obj, b=value, c=name_const`。
    DefineObjectPropertyNamed,
    /// computed 键版：key 已在寄存器（经 PrepareMemberRef 转换恰一次）。
    /// `a=obj, b=key_reg, c=value`。
    DefineObjectPropertyComputed,
    /// 公有类方法（enumerable:false）：`a=obj, b=key_reg, c=value`。
    DefineMethod,
    /// 对象字面量方法（enumerable:true）+ 安装 [[HomeObject]]。
    DefineObjectMethod,
    /// 对象字面量 ProtoSetterDefinition：`a=target, b=proto`。Object/null
    /// 替换 [[Prototype]]；原始值忽略（不是属性写）。
    SetObjectPrototype,
    /// `a=obj, b=function, c=key_reg`。
    DefineGetter,
    DefineSetter,
    DefineObjectGetter,
    DefineObjectSetter,

    // --- 私有元素（b=class-local 私有名常量） -------------------------
    /// `a ← r[b][#c]`。
    GetPrivate,
    /// `r[a][#b] ← r[c]`。
    SetPrivate,
    /// `r[a][#b] ← r[c]`（定义私有字段）。
    DefinePrivate,
    /// `r[a][#b] ← r[c]`（定义私有方法/getter/setter）。
    DefinePrivateMethod,
    DefinePrivateGetter,
    DefinePrivateSetter,
    /// 模板变体：值来自函数表（`c` 为函数 id）。
    DefinePrivateMethodTemplate,
    DefinePrivateGetterTemplate,
    DefinePrivateSetterTemplate,
    /// `a ← #c in r[b]`。
    PrivateIn,

    // --- 对象/数组构造 --------------------------------------------------
    /// `a ← {}`。
    NewObject,
    /// `a ←` 从连续寄存器区 `r[b..b+c]` 拷贝构造的新数组（典型 b==a，
    /// 数组覆写首元素槽）。
    NewArray,
    /// `r[a].push(r[b])`（a、b 均保持存活）。
    ArrayPush,
    /// 把 `r[b]`（可迭代）的每个元素追加到 `r[a]`。
    ArrayExtend,
    /// For-in pins the boxed receiver in b for later live property checks
    /// and writes the key snapshot to a. Nullish inputs have no keys.
    ObjectKeys,
    /// `a ← CopyDataProperties(target=r[a], source=r[b], excluded=r[c])`：
    /// 拷贝 target 上不在 excluded（已选 PropertyKey 数组）中的可枚举自有
    /// 属性。对象 spread 传空数组；对象 rest 传已解构 key。
    CopyDataProperties,
    /// `a ←` 常量 `b`（pattern+"\0"+flags）的 RegExp。
    NewRegex,

    // --- 调用（b=staging base, c=argc；连续寄存器区借用） --------------
    /// `a ← r[b](r[b+1..b+1+c])`。staging：`[callee, args...]`。
    Call,
    /// `a ← r[b+1].call(this=r[b], r[b+2..b+2+c])`。staging：
    /// `[this, callee, args...]`。receiver 的类上下文（private_brands/
    /// class_field_keys/superclass）戳给 callee。
    CallMethod,
    /// CallExpression 的 IdentifierReference `eval`：被解析为域内建 eval
    /// 时执行 direct-eval 语义（pc-1 查 eval_environments 站点），否则
    /// 普通调用。staging 同 [`Call`]。
    CallDirectEval,
    /// 动态参数表变体：`a ← r[b](...r[c])`（r[c] 为现建数组）。
    CallWithArgumentList,
    /// direct-eval 的参数表变体：`a=dst, b=callee, c=list_reg`。
    CallDirectEvalWithArgumentList,
    /// `a=dst, b=this, c=callee, d=list_reg`。
    CallMethodWithArgumentList,
    /// `new`：`a ← new r[b](r[b+1..b+1+c])`。
    New,
    /// `a=dst, b=callee, c=list_reg`。
    NewWithArgumentList,
    /// 派生构造器 super 调用。`c = u16::MAX` 表示转发合成默认构造器的全部
    /// 参数（此时**无** staging 读，参数取自 frame.arguments）。
    CallSuper,
    /// `a=dst, b=staging base`（`[newTarget, superConstructor]`，由
    /// PrepareSuperCall 产），`c=list_reg`。
    CallSuperWithArgumentList,
    /// SuperCall 参数表求值前捕获 `[a]=newTarget, [a+1]=superConstructor`
    ///（双写）。后续 `CallSuper*` 消费。
    PrepareSuperCall,

    // --- 控制流 ---------------------------------------------------------
    /// 无条件跳转到 pc `a`。
    Jump,
    /// `r[b]` 为假值跳 `a`（**读不消耗**）。
    JumpIfFalse,
    /// `r[b]` 为真值跳 `a`。
    JumpIfTrue,
    /// `r[b]` nullish 跳 `a`。
    JumpIfNullish,
    /// break/continue：可能跨源 finally。`a` = abrupt_jumps 表索引（二级
    /// 间接，退出 try 区时逐个弹 handler）。
    AbruptJump,
    /// `return r[a]`。
    Return,
    /// `throw r[a]`。
    Throw,
    /// `yield`：交出 `r[b]` 挂起帧；恢复值写 `r[a]`（典型 a==b，寄存器
    /// 复用）。恢复路径读 `code[pc-1].a`。
    Yield,
    /// 委托迭代器（sync/async）。`b` = iterable；恢复值/控制写 `r[a]`。
    /// VM 跨挂起保留 iterator record 并转发 next/throw/return 完成度。
    YieldStar,
    /// `await`：Promise resolve 后挂起；fulfillment 写 `r[a]`（rejection
    /// 抛出）。`b` = 被等待值。
    Await,
    /// async generator 显式 `return` 表达式的 await（走生成器请求续体
    /// 而非普通 async 函数帧）。
    AsyncGeneratorAwaitReturn,
    /// 压入异常 handler（表索引 `a`；[`RegHandlerSpec`] 含
    /// catch_pc/finally_pc/catch_reg——异常落点寄存器）。
    TryBegin,
    /// 弹出最内 handler（保护区正常退出）。
    TryEnd,
    /// Enter a source finally, saving its incoming completion on the handler stack.
    FinallyBegin,
    /// finally 块结束：消费 pending completion——重抛 Throw、完成 Return、
    /// 续跳 AbruptJump，无则正常继续。
    FinallyEnd,

    // --- 迭代器（哨兵语义：result 对象恒真，false=耗尽） ----------------
    /// `a ← GetIterator(r[b])`（iterator record 值）。
    GetIterator,
    /// legacy 单发 step：`a ← next() 的原始 {value,done}`。
    IterNext,
    /// IteratorStep：`a ← result | false`。[[Done]] 已真则不再调 next。
    /// 编译器以 JumpIfFalse 分支（false=耗尽，result 对象恒真值）。
    IterStep,
    /// IteratorValue：`a ← r[c].value`（可观察 Get）。**携带 record
    /// `r[b]`**：value getter 突然完成时标 [[Done]]，防后续 close 调
    /// return() 违反完成记录规则（close-skip）。
    IterValue,
    /// IteratorToList：`a ←` 步进到底收集的新数组（`b` = record）。
    IterCollect,
    /// IteratorClose（completion-aware）：`a` = record。非 Done 且有
    /// return 方法则调用；帧已在 unwind 中时 return() 的错误被抑制。
    IterClose,
    /// `[a] ← RequireObjectCoercible(r[b])`（null/undefined 抛
    /// TypeError）。对象解构模式入口。
    RequireObjectCoercible,
    /// GetIterator(async)：`a ← record`（无 asyncIterator 时 sync 迭代器
    /// 包 %AsyncFromSyncIterator% 适配器）。
    GetAsyncIterator,
    /// `a ← record.next() 的原始结果`（Promise）。同步 throw 标 [[Done]]
    /// 并传播（close-skip）。后随独立 Await 走 Promise job。
    AsyncIterNext,
    /// 验证 + 读 done：`a ← result | false`（镜像 [`IterStep`] 输出）。
    /// `b` = record, `c` = awaited result。
    AsyncIterComplete,
    /// `a ← r[c].value`（b = record，同 [`IterValue`] 的 close-skip 契约；
    /// async-from-sync 已在适配器内 unwrap，无后续 opcode）。
    AsyncIterValue,
    /// AsyncIteratorClose：return() 结果被 AWAIT（opcode 挂起并在恢复时
    /// 重放）后验证为对象；unwind 中抑制。`a` = record。
    AsyncIterClose,

    // --- 模板/模块/动态导入 ---------------------------------------------
    /// `a ←` 站点 `b` 的冻结模板对象。
    GetTemplateObject,
    /// `a ←` 活动 Module Record 的 import.meta。
    GetImportMeta,
    /// 动态 import：`a ←` host 的 Promise。`b` = specifier, `c` = options,
    /// `d` = 静态 ModuleRequest 索引（u16::MAX = 运行时求值 specifier）。
    DynamicImport,
    /// source-phase：`a=dst, b=specifier, d=request`。
    DynamicImportSource,
    /// defer：`a=dst, b=specifier, c=options, d=request`。
    DynamicImportDefer,

    // --- with 环境 --------------------------------------------------------
    /// 压入 `r[a]` 的对象 Environment Record。
    EnterWith,
    /// 弹出最内对象 Environment Record。
    LeaveWith,

    // --- 类 ----------------------------------------------------------------
    /// 记录继承：`a=class, b=superclass`（a 保持存活）。
    SetClassHeritage,
    /// 记录实例字段工作：`a=class, b=initializer`。
    SetClassInstanceInitializer,
    /// 定义期 computed key 追加：`a=class, b=key`。
    DefineClassFieldKey,
    /// `a ←` 定义期捕获的 computed 类元素 key `b`（帧旁路 vec 索引）。
    LoadClassFieldKey,
    /// 使 `r[a]` 类值的私有环境在本帧激活。
    ActivateClassPrivateEnvironment,
    /// 恢复激活前的私有环境。
    DeactivateClassPrivateEnvironment,

    // --- 全局/名字（名字为字符串常量槽） ----------------------------------
    /// `a ← globals[k_b]`（可抛 ReferenceError）。
    GetGlobal,
    /// GlobalDeclarationInstantiation 建的全局 Object Record 名字快速：
    /// 稳定 own-data 走快路径，描述符被用户代码改动则回退普通 [[Get]]。
    GetGlobalObject,
    /// `a ← typeof globals[k_b]`（未解析得 "undefined"，不抛）。
    TypeofGlobal,
    /// `globals[k_a] ← r[b]`。
    SetGlobal,
    /// 已知属于本字节码全局 Object Record 的名字存储（直槽路径）。
    SetGlobalObject,
    /// 顶层词法（let/const/class）：`a ← realm.global_lexical[k_b]`（永不
    /// 查 global object；TDZ cell 经 cell.get 抛 ReferenceError）。
    GetGlobalLexical,
    /// `realm.global_lexical[k_a] ← r[b]`（let 收、const 抛 TypeError、
    /// TDZ 抛 ReferenceError）。
    SetGlobalLexical,
    /// 顶层词法 InitializeBinding（一次性；const 恰在声明点接受一次写）。
    InitGlobalLexical,
    /// 经活动对象 Environment Record 解析再静态兜底：`a ← GetName(k_b)`。
    GetName,
    /// CallExpression callee 的标识符：`[a]=thisValue, [a+1]=function`
    ///（双写）。对象 Environment Record 贡献 WithBaseObject 作 this，
    /// 其余 undefined——经调用求值保留 Reference。
    GetNameForCall,
    /// `SetName(k_a, r[b])`。
    SetName,
    SetNameStrict,
    /// 解析标识符 Reference 一次并保留在帧 ref 条目：`a=ref_id,
    /// b=name_const`。`GetNameRef`/`PutNameRef` 跨 RHS 副作用与挂起重用
    /// 同一 Reference。
    PrepareNameRef,
    PrepareNameRefStrict,
    /// `a ← ref[b] 的值`。
    GetNameRef,
    /// `ref[a] ← r[b]`。
    PutNameRef,
    /// `a ← typeof 名字`（未解析 "undefined"）。
    TypeofName,
    /// `a ← delete 名字`（经对象 Environment Record/绑定解析）。
    DeleteName,
    /// 删除未限定的全局引用：`a ← delete globals[k_b]`。
    DeleteGlobal,

    // --- 记账 ---------------------------------------------------------------
    /// No-op/填充。
    Nop,
    /// using/await using：压入空 DisposableScope。
    EnterDisposableScope,
    /// 把 `r[a]` 记为最内 DisposableScope 的资源（读 dispose 方法：
    /// sync `@@dispose`；async `@@asyncDispose` 回退 `@@dispose`）。
    /// sync using 对 null/undefined 不记录；await using 记
    /// `kind: Async, method: undefined`（退出时 Await(undefined)，按
    /// spec）。`b`：0=sync, 1=async。
    AddDisposableResource,
    /// LIFO 释放并弹最内 DisposableScope。Async 资源 Await 后继（可
    /// 挂起）；pending completion 保留后重抛；错误聚合
    /// %SuppressedError%。
    DisposeResources,
    /// Append one literal segment to array r[a]. Its index is b | c << 16.
    AppendArrayLiteral,
}

/// 每个操作数槽的静态角色（[`signature`] 的元素）。决定 verify 的索引
/// 上界检查与未使用槽必须为 0。
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum OpRole {
    /// 槽必须为 0。
    None,
    /// 单寄存器操作数（读/写/原地更新由 [`reg_effects`] 区分）。
    Reg,
    /// 双连续寄存器写的基（a, a+1 都被写）。
    Reg2,
    /// staging 基址（连续寄存器区，范围由兄弟 Count 槽决定）。
    RegBase,
    /// 常量池索引。
    Const,
    /// 局部槽索引。
    Local,
    /// Local slot plus one for a lexical fallback after a with lookup, or zero.
    FallbackLocal,
    /// upvalue 索引。
    Upvalue,
    /// 函数表索引（1-based）。
    Func,
    /// 绝对 pc（跳转目标）。
    Jump,
    /// handlers 表索引。
    Handler,
    /// abrupt_jumps 表索引。
    Abrupt,
    /// template_sites 表索引。
    Template,
    /// class_field_keys 索引（定义期捕获，编译期不可静态计数——不校验
    /// 上界，语义上恒有对应捕获）。
    ClassField,
    /// binding-reference id（函数级计数器空间）。
    Ref,
    /// 小整数（argc/start），无表上界。
    Count,
    /// 0..=1（sync/async dispose）。
    DisposeKind,
    /// BindingKind 判别值（RenewLocal 的 b 槽）。
    Kind,
}

/// 异常表条目（寄存器版）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegHandlerSpec {
    pub catch_pc: Option<u16>,
    pub finally_pc: Option<u16>,
    /// catch 入口的异常落点寄存器（try 入口水位处的首寄存器）。
    /// finally-only handler 不使用（仍需填 0 供 verify 越界检查）。
    pub catch_reg: u16,
}

/// 每槽角色签名（a, b, c, d 的顺序）。match 无通配——新增 opcode 不给
/// 签名即编译错误。
pub fn signature(op: Opcode) -> [OpRole; 4] {
    use OpRole as R;
    // (a, b, c, d)
    #[rustfmt::skip]
    let (a, b, c, d) = {
        use Opcode::*;
        match op {
            // 装载
            LdaConst => (R::Reg, R::Const, R::None, R::None),
            LdaLocal => (R::Reg, R::Local, R::None, R::None),
            LdaRestArgs => (R::Reg, R::Count, R::None, R::None),
            LdaUndefined | LdaNull | LdaTrue | LdaFalse | LdaThis | LdaNewTarget
            | LdaSuperBase | GetImportMeta | NewObject | LoadCompletionValue
                => (R::Reg, R::None, R::None, R::None),
            LdaUpvalue => (R::Reg, R::Upvalue, R::None, R::None),
            LdaFunction => (R::Reg, R::Func, R::None, R::None),
            SetFunctionName => (R::Reg, R::Const, R::None, R::None),
            Mov => (R::Reg, R::Reg, R::None, R::None),
            // 存储
            StaLocal | InitLocal => (R::Local, R::Reg, R::None, R::None),
            StaUpvalue | InitUpvalue => (R::Upvalue, R::Reg, R::None, R::None),
            RenewLocal => (R::Local, R::Kind, R::None, R::None),
            // completion
            SetCompletionValue => (R::Reg, R::None, R::None, R::None),
            SetCompletionUndefined | Nop | EnterDisposableScope | DisposeResources
            | TryEnd | FinallyBegin | FinallyEnd | LeaveWith | DeactivateClassPrivateEnvironment
                => (R::None, R::None, R::None, R::None),
            // 二元/一元
            Add | Sub | Mul | Div | Mod | Exp | Eq | StrictEq | Lt | Le | Gt | Ge
            | BitAnd | BitOr | BitXor | Shl | Shr | Ushr | In | NullishCoal
            | Instanceof => (R::Reg, R::Reg, R::Reg, R::None),
            ToNumeric | ToString | Inc | Dec | Neg | Pos | Not | BitNot | Typeof
            | Void => (R::Reg, R::Reg, R::None, R::None),
            // 属性
            GetProp => (R::Reg, R::Reg, R::Reg, R::None),
            GetNamedProp => (R::Reg, R::Reg, R::Const, R::None),
            SetProp | SetPropStrict => (R::Reg, R::Reg, R::Reg, R::None),
            SetNamedProp | SetNamedPropStrict => (R::Reg, R::Const, R::Reg, R::None),
            DeleteProp | DeletePropStrict => (R::Reg, R::Reg, R::Reg, R::None),
            DeleteNamedProp | DeleteNamedPropStrict => (R::Reg, R::Reg, R::Const, R::None),
            GetMemberRef => (R::Reg, R::Reg, R::Ref, R::None),
            PrepareMemberRef => (R::Ref, R::Reg, R::None, R::None),
            LdaRefKey => (R::Reg, R::Ref, R::None, R::None),
            SetSuperProp => (R::Reg, R::Reg, R::Reg, R::Reg),
            GetSuperProp => (R::Reg, R::Reg, R::Reg, R::Reg),
            DeleteSuperProp => (R::Reg, R::Reg, R::Reg, R::None),
            ThrowCallTarget => (R::Reg, R::None, R::None, R::None),
            // 定义属性
            DefineDataProperty | DefineMethod | DefineObjectMethod | DefineGetter
            | DefineSetter | DefineObjectGetter | DefineObjectSetter
                => (R::Reg, R::Reg, R::Reg, R::None),
            DefineObjectPropertyNamed => (R::Reg, R::Reg, R::Const, R::None),
            DefineObjectPropertyComputed => (R::Reg, R::Reg, R::Reg, R::None),
            SetObjectPrototype => (R::Reg, R::Reg, R::None, R::None),
            // 私有
            GetPrivate => (R::Reg, R::Reg, R::Const, R::None),
            SetPrivate | DefinePrivate | DefinePrivateMethod
            | DefinePrivateGetter | DefinePrivateSetter => (R::Reg, R::Const, R::Reg, R::None),
            DefinePrivateMethodTemplate | DefinePrivateGetterTemplate
            | DefinePrivateSetterTemplate => (R::Reg, R::Const, R::Func, R::None),
            PrivateIn => (R::Reg, R::Reg, R::Const, R::None),
            // 对象/数组
            NewArray => (R::Reg, R::RegBase, R::Count, R::None),
            AppendArrayLiteral => (R::Reg, R::Count, R::Count, R::None),
            ArrayPush | ArrayExtend | ObjectKeys => (R::Reg, R::Reg, R::None, R::None),
            CopyDataProperties => (R::Reg, R::Reg, R::Reg, R::Reg),
            NewRegex => (R::Reg, R::Const, R::None, R::None),
            // 调用
            Call | CallDirectEval | New | CallMethod | CallSuper
                => (R::Reg, R::RegBase, R::Count, R::None),
            CallWithArgumentList | CallDirectEvalWithArgumentList
            | NewWithArgumentList => (R::Reg, R::Reg, R::Reg, R::None),
            CallSuperWithArgumentList => (R::Reg, R::RegBase, R::Reg, R::None),
            CallMethodWithArgumentList => (R::Reg, R::Reg, R::Reg, R::Reg),
            PrepareSuperCall => (R::Reg2, R::None, R::None, R::None),
            // 控制流
            Jump => (R::Jump, R::None, R::None, R::None),
            JumpIfFalse | JumpIfTrue | JumpIfNullish => (R::Jump, R::Reg, R::None, R::None),
            AbruptJump => (R::Abrupt, R::None, R::None, R::None),
            Return | Throw | IterClose | AsyncIterClose => (R::Reg, R::None, R::None, R::None),
            Yield | YieldStar | Await | AsyncGeneratorAwaitReturn => (R::Reg, R::Reg, R::None, R::None),
            TryBegin => (R::Handler, R::None, R::None, R::None),
            // 迭代器
            GetIterator | GetAsyncIterator | IterNext | IterStep | IterCollect
            | AsyncIterNext => (R::Reg, R::Reg, R::None, R::None),
            IterValue | AsyncIterComplete | AsyncIterValue => (R::Reg, R::Reg, R::Reg, R::None),
            RequireObjectCoercible => (R::Reg, R::Reg, R::None, R::None),
            // 模板/模块
            GetTemplateObject => (R::Reg, R::Template, R::None, R::None),
            DynamicImport | DynamicImportDefer => (R::Reg, R::Reg, R::Reg, R::Count),
            DynamicImportSource => (R::Reg, R::Reg, R::None, R::Count),
            // with/类
            EnterWith => (R::Reg, R::None, R::None, R::None),
            SetClassHeritage | SetClassInstanceInitializer | DefineClassFieldKey
                => (R::Reg, R::Reg, R::None, R::None),
            LoadClassFieldKey => (R::Reg, R::ClassField, R::None, R::None),
            ActivateClassPrivateEnvironment => (R::Reg, R::None, R::None, R::None),
            // 全局/名字
            GetGlobal | GetGlobalObject | TypeofGlobal | GetGlobalLexical | DeleteGlobal
                => (R::Reg, R::Const, R::None, R::None),
            SetGlobal | SetGlobalObject | SetGlobalLexical | InitGlobalLexical
                => (R::Const, R::Reg, R::None, R::None),
            // d counts outer object environments hidden by a declarative binding.
            SetName | SetNameStrict => (R::Const, R::Reg, R::FallbackLocal, R::Count),
            PrepareNameRef | PrepareNameRefStrict => (R::Ref, R::Const, R::FallbackLocal, R::Count),
            GetNameRef => (R::Reg, R::Ref, R::None, R::None),
            PutNameRef => (R::Ref, R::Reg, R::None, R::None),
            GetName | TypeofName | DeleteName => (R::Reg, R::Const, R::FallbackLocal, R::Count),
            GetNameForCall => (R::Reg2, R::Const, R::FallbackLocal, R::Count),
            // 记账
            AddDisposableResource => (R::Reg, R::DisposeKind, R::None, R::None),
        }
    };
    [a, b, c, d]
}

/// 一条指令的寄存器访问效果（def-use 数据流的转移素材）。槽位下标：
/// 0=a, 1=b, 2=c, 3=d。读槽=值必须已定义；写槽=写后视为已定义（含
/// 原地更新，如 GetSuperProp 的 key 转换写回）。
#[derive(Default)]
pub struct RegEffects {
    /// 读取的寄存器槽位（值必须在所有到达路径已定义）。
    pub reads: [Option<u8>; 4],
    /// 写入的寄存器槽位（除 Reg2 双写外逐槽列出）。
    pub writes: [Option<u8>; 2],
    /// staging 连续读区：(基槽下标, 跳过数, 数量槽下标)。区宽 =
    /// skip + 数量。
    pub staging: Option<(u8, u8, u8)>,
    /// 双写基槽（写 a 与 a+1：PrepareSuperCall / GetNameForCall）。
    pub write_pair: Option<u8>,
}

/// 一条指令的 def-use 效果。与 [`signature`] 一样穷尽 match——新增
/// opcode 不给效果即编译错误。
pub fn reg_effects(op: Opcode) -> RegEffects {
    let mut e = RegEffects::default();
    match op {
        // 无寄存器效果（表操作/环境记账/控制流边）。
        Opcode::Nop
        | Opcode::SetCompletionUndefined
        | Opcode::TryBegin
        | Opcode::TryEnd
        | Opcode::FinallyBegin
        | Opcode::FinallyEnd
        | Opcode::Jump
        | Opcode::AbruptJump
        | Opcode::LeaveWith
        | Opcode::DeactivateClassPrivateEnvironment
        | Opcode::EnterDisposableScope
        | Opcode::DisposeResources
        | Opcode::RenewLocal
        | Opcode::PrepareNameRef
        | Opcode::PrepareNameRefStrict => {}
        // 纯写 a（装载/解析产出）。
        Opcode::LdaConst
        | Opcode::LdaLocal
        | Opcode::LdaRestArgs
        | Opcode::LdaUndefined
        | Opcode::LdaNull
        | Opcode::LdaTrue
        | Opcode::LdaFalse
        | Opcode::LdaThis
        | Opcode::LdaNewTarget
        | Opcode::LdaSuperBase
        | Opcode::LdaUpvalue
        | Opcode::LdaFunction
        | Opcode::LoadClassFieldKey
        | Opcode::GetTemplateObject
        | Opcode::GetImportMeta
        | Opcode::NewObject
        | Opcode::NewRegex
        | Opcode::GetGlobal
        | Opcode::GetGlobalObject
        | Opcode::TypeofGlobal
        | Opcode::GetGlobalLexical
        | Opcode::GetName
        | Opcode::GetNameRef
        | Opcode::TypeofName
        | Opcode::DeleteName
        | Opcode::DeleteGlobal
        | Opcode::LoadCompletionValue
        | Opcode::LdaRefKey => e.writes[0] = Some(0),
        // 纯读 b（src 存入非寄存器目标：局部/upvalue/全局/ref/completion）。
        Opcode::StaLocal
        | Opcode::JumpIfFalse
        | Opcode::JumpIfTrue
        | Opcode::JumpIfNullish
        | Opcode::StaUpvalue
        | Opcode::InitLocal
        | Opcode::InitUpvalue
        | Opcode::SetGlobal
        | Opcode::SetGlobalObject
        | Opcode::SetGlobalLexical
        | Opcode::InitGlobalLexical
        | Opcode::SetName
        | Opcode::SetNameStrict
        | Opcode::PutNameRef
        | Opcode::PrepareMemberRef => e.reads[0] = Some(1),
        // 纯读 a（副作用/终止指令，无产出）。
        Opcode::Throw
        | Opcode::Return
        | Opcode::IterClose
        | Opcode::AsyncIterClose
        | Opcode::ThrowCallTarget
        | Opcode::EnterWith
        | Opcode::SetCompletionValue
        | Opcode::AddDisposableResource
        | Opcode::ActivateClassPrivateEnvironment
        | Opcode::DefinePrivateMethodTemplate
        | Opcode::DefinePrivateGetterTemplate
        | Opcode::DefinePrivateSetterTemplate => e.reads[0] = Some(0),
        // 读 a+b，无寄存器写（对象/数组原地变异）。
        Opcode::SetObjectPrototype
        | Opcode::SetClassHeritage
        | Opcode::SetClassInstanceInitializer
        | Opcode::DefineClassFieldKey => {
            e.reads[0] = Some(0);
            e.reads[1] = Some(1);
        }
        // 读 b 写 a（一元/单键属性/迭代器单值变换）。
        Opcode::ToNumeric
        | Opcode::ToString
        | Opcode::Inc
        | Opcode::Dec
        | Opcode::Neg
        | Opcode::Pos
        | Opcode::Not
        | Opcode::BitNot
        | Opcode::Typeof
        | Opcode::Void
        | Opcode::GetNamedProp
        | Opcode::DeleteNamedProp
        | Opcode::DeleteNamedPropStrict
        | Opcode::GetPrivate
        | Opcode::PrivateIn
        | Opcode::GetIterator
        | Opcode::GetAsyncIterator
        | Opcode::IterNext
        | Opcode::IterStep
        | Opcode::IterCollect
        | Opcode::AsyncIterNext
        | Opcode::RequireObjectCoercible
        | Opcode::Yield
        | Opcode::YieldStar
        | Opcode::Await
        | Opcode::AsyncGeneratorAwaitReturn => {
            e.reads[0] = Some(1);
            e.writes[0] = Some(0);
        }
        // 动态导入：读 b(+c) 写 a（d 是 ModuleRequest 索引非寄存器）。
        Opcode::DynamicImport | Opcode::DynamicImportDefer => {
            e.reads[0] = Some(1);
            e.reads[1] = Some(2);
            e.writes[0] = Some(0);
        }
        Opcode::DynamicImportSource => {
            e.reads[0] = Some(1);
            e.writes[0] = Some(0);
        }
        // 读 b+c 写 a（二元/比较；GetMemberRef 的 c 是 ref-id 非寄存器）。
        Opcode::Add
        | Opcode::GetProp
        | Opcode::DeleteProp
        | Opcode::DeletePropStrict
        | Opcode::Sub
        | Opcode::Mul
        | Opcode::Div
        | Opcode::Mod
        | Opcode::Exp
        | Opcode::Eq
        | Opcode::StrictEq
        | Opcode::Lt
        | Opcode::Le
        | Opcode::Gt
        | Opcode::Ge
        | Opcode::BitAnd
        | Opcode::BitOr
        | Opcode::BitXor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Ushr
        | Opcode::In
        | Opcode::NullishCoal
        | Opcode::Instanceof => {
            e.reads[0] = Some(1);
            e.reads[1] = Some(2);
            e.writes[0] = Some(0);
        }
        Opcode::ObjectKeys => {
            e.reads[0] = Some(1);
            e.writes = [Some(0), Some(1)];
        }
        Opcode::GetMemberRef => {
            e.reads[0] = Some(1);
            e.writes[0] = Some(0);
        }
        // 迭代器双读（record + result）写 a。
        Opcode::IterValue | Opcode::AsyncIterComplete | Opcode::AsyncIterValue => {
            e.reads[0] = Some(1);
            e.reads[1] = Some(2);
            e.writes[0] = Some(0);
        }
        // 定义属性族：读 a=obj + b/c（无寄存器写，对象原地变异）。
        Opcode::DefineDataProperty
        | Opcode::DefineMethod
        | Opcode::DefineObjectMethod
        | Opcode::DefineGetter
        | Opcode::DefineSetter
        | Opcode::DefineObjectGetter
        | Opcode::DefineObjectSetter => {
            e.reads[0] = Some(0);
            e.reads[1] = Some(1);
            e.reads[2] = Some(2);
        }
        Opcode::DefineObjectPropertyNamed => {
            e.reads[0] = Some(0);
            e.reads[1] = Some(1);
        }
        Opcode::DefineObjectPropertyComputed => {
            e.reads[0] = Some(0);
            e.reads[1] = Some(1);
            e.reads[2] = Some(2);
        }
        // 命名成员和私有成员的 b 是常量，不是寄存器。
        Opcode::SetNamedProp
        | Opcode::SetNamedPropStrict
        | Opcode::SetPrivate
        | Opcode::DefinePrivate
        | Opcode::DefinePrivateMethod
        | Opcode::DefinePrivateGetter
        | Opcode::DefinePrivateSetter => {
            e.reads[0] = Some(0);
            e.reads[1] = Some(2);
        }
        Opcode::SetProp | Opcode::SetPropStrict | Opcode::CopyDataProperties => {
            e.reads[0] = Some(0);
            e.reads[1] = Some(1);
            e.reads[2] = Some(2);
        }
        Opcode::AppendArrayLiteral => e.reads[0] = Some(0),
        Opcode::ArrayPush | Opcode::ArrayExtend => {
            e.reads[0] = Some(0);
            e.reads[1] = Some(1);
        }
        Opcode::SetFunctionName => {
            e.reads[0] = Some(0);
            e.writes[0] = Some(0);
        }
        Opcode::Mov => {
            e.reads[0] = Some(1);
            e.writes[0] = Some(0);
        }
        // super 引用四件套。
        Opcode::SetSuperProp => {
            e.reads[0] = Some(0);
            e.reads[1] = Some(1);
            e.reads[2] = Some(2);
            e.reads[3] = Some(3);
        }
        Opcode::GetSuperProp => {
            e.reads[0] = Some(1);
            e.reads[1] = Some(2);
            e.reads[2] = Some(3);
            e.writes[0] = Some(0);
            e.writes[1] = Some(3); // key 转换写回 d
        }
        Opcode::DeleteSuperProp => {
            e.reads[0] = Some(0);
            e.reads[1] = Some(1);
            e.reads[2] = Some(2);
        }
        // ---- staging 家族 ----
        Opcode::NewArray => {
            e.staging = Some((1, 0, 2));
            e.writes[0] = Some(0);
        }
        // [callee, args...]；dst 写。
        Opcode::Call | Opcode::CallDirectEval | Opcode::New => {
            e.staging = Some((1, 1, 2));
            e.writes[0] = Some(0);
        }
        // [this, callee, args...]。
        Opcode::CallMethod => {
            e.staging = Some((1, 2, 2));
            e.writes[0] = Some(0);
        }
        // [base]=newTarget, [base+1]=superConstructor（PrepareSuperCall 产），
        // 参数于 [base+2..base+2+argc)（skip 2）；c == u16::MAX 转发
        // frame.arguments（仅保留双槽前缀）。
        Opcode::CallSuper => {
            e.staging = Some((1, 2, 2));
            e.writes[0] = Some(0);
        }
        Opcode::CallWithArgumentList | Opcode::CallDirectEvalWithArgumentList
        | Opcode::NewWithArgumentList => {
            e.reads[0] = Some(1);
            e.reads[1] = Some(2);
            e.writes[0] = Some(0);
        }
        // [base]=newTarget, [base+1]=superConstructor（PrepareSuperCall 产，
        // staging 区宽恒 2），c=list_reg。
        Opcode::CallSuperWithArgumentList => {
            e.staging = Some((1, 2, u8::MAX));
            e.reads[0] = Some(2);
            e.writes[0] = Some(0);
        }
        Opcode::CallMethodWithArgumentList => {
            e.reads[0] = Some(1);
            e.reads[1] = Some(2);
            e.reads[2] = Some(3);
            e.writes[0] = Some(0);
        }
        // 双写 a 与 a+1。
        Opcode::PrepareSuperCall | Opcode::GetNameForCall => e.write_pair = Some(0),
    }
    e
}

/// `RenewLocal` 的槽位对（本 ISA 无打包：a=slot, b=kind）。
pub fn renew_local_parts(ins: &Instruction) -> (u16, BindingKind) {
    (ins.a, BindingKind::from_u8(ins.b as u8))
}

/// Map a parsed [`BinOp`](js_syntax::ast::op::BinOp) to its lowering opcode.
/// `&&`/`||` 由控制流处理（无对应 opcode）；`NotEq`/`StrictNotEq` 返回
/// 正向比较（调用方补 `Not`）。
pub fn for_binop(op: js_syntax::ast::op::BinOp) -> Opcode {
    use js_syntax::ast::op::BinOp::*;
    match op {
        Add => Opcode::Add,
        Sub => Opcode::Sub,
        Mul => Opcode::Mul,
        Div => Opcode::Div,
        Mod => Opcode::Mod,
        Exp => Opcode::Exp,
        Eq | NotEq => Opcode::Eq,
        StrictEq | StrictNotEq => Opcode::StrictEq,
        Lt => Opcode::Lt,
        Gt => Opcode::Gt,
        Le => Opcode::Le,
        Ge => Opcode::Ge,
        And | Or => Opcode::Nop, // 短路由 JumpIf* 处理；此映射仅为防御
        NullishCoal => Opcode::NullishCoal,
        BitAnd => Opcode::BitAnd,
        BitOr => Opcode::BitOr,
        BitXor => Opcode::BitXor,
        Shl => Opcode::Shl,
        Shr => Opcode::Shr,
        Ushr => Opcode::Ushr,
        In => Opcode::In,
        Instanceof => Opcode::Instanceof,
    }
}

/// Map a parsed [`UnaryOp`](js_syntax::ast::op::UnaryOp) to its lowering
/// opcode (`delete` 有专门协议，返回 None)。
pub fn for_unaryop(op: js_syntax::ast::op::UnaryOp) -> Option<Opcode> {
    use js_syntax::ast::op::UnaryOp::*;
    Some(match op {
        Neg => Opcode::Neg,
        Pos => Opcode::Pos,
        Not => Opcode::Not,
        BitNot => Opcode::BitNot,
        Typeof => Opcode::Typeof,
        Void => Opcode::Void,
        Delete => return None,
    })
}

// ---------------------------------------------------------------------------
// 校验：静态角色 + def-use 活性数据流
// ---------------------------------------------------------------------------

/// verify 的输入快照（M2 中由 `BytecodeFunction` 提供）。
pub struct RegVerifySpec<'a> {
    pub code: &'a [Instruction],
    pub register_count: u16,
    pub handlers: &'a [RegHandlerSpec],
    /// abrupt_jumps[i].target_pc。
    pub abrupt_jump_targets: &'a [u16],
    pub constants_len: usize,
    /// 嵌套函数表长度（`LdaFunction` 的 b 是 1-based id）。
    pub functions_len: usize,
    pub locals_len: u16,
    pub upvalues_len: usize,
    pub template_sites_len: usize,
    /// binding-reference 条目数（函数级 next_ref_id 收敛值）。
    pub ref_count: u16,
}

/// 校验错误（pc 定位）。
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct RegVerifyError {
    pub pc: usize,
    pub message: String,
}

#[derive(Clone)]
struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn new(n: usize) -> BitSet {
        BitSet { words: vec![0; n.div_ceil(64)] }
    }
    fn contains(&self, i: usize) -> bool {
        self.words[i / 64] >> (i % 64) & 1 == 1
    }
    fn insert(&mut self, i: usize) {
        if i / 64 < self.words.len() {
            self.words[i / 64] |= 1 << (i % 64);
        }
    }
    /// 就地交集；返回是否有变化。
    fn intersect(&mut self, other: &BitSet) -> bool {
        let mut changed = false;
        for (w, o) in self.words.iter_mut().zip(other.words.iter()) {
            let next = *w & *o;
            if next != *w {
                *w = next;
                changed = true;
            }
        }
        changed
    }
}

fn slot(ins: &Instruction, i: usize) -> u16 {
    match i {
        0 => ins.a,
        1 => ins.b,
        2 => ins.c,
        _ => ins.d,
    }
}

// Even a forwarding super() reads both new.target and the superclass.
// A spread list supplies its arguments in a separate register.
fn staging_range(
    ins: &Instruction,
    (base_slot, prefix, count_slot): (u8, u8, u8),
) -> std::ops::Range<usize> {
    let base = slot(ins, base_slot as usize) as usize;
    let argc = if count_slot == u8::MAX || (ins.op == Opcode::CallSuper && ins.c == u16::MAX) {
        0
    } else {
        slot(ins, count_slot as usize) as usize
    };
    base..base + prefix as usize + argc
}

/// Bit i means a path from `start` may read the old value of registers[i].
/// Use only in functions without exception handlers. At a join we must
/// propagate the union of the values that may still reach it, even on a backedge.
pub(crate) fn live_at(code: &[Instruction], start: usize, registers: &[u16]) -> u32 {
    assert!(registers.len() < 32);
    let all = (1u32 << registers.len()) - 1;
    if code.len() > 4096 {
        return all;
    }
    let bit = |r| registers.iter().position(|&x| x == r).map_or(0, |i| 1 << i);
    let mut seen = vec![0u32; code.len()];
    let mut work = vec![(start, all)];
    let mut live = 0;
    while let Some((pc, incoming)) = work.pop() {
        let Some(ins) = code.get(pc) else { continue };
        let mut through = incoming & !(live | seen[pc]);
        if through == 0 {
            continue;
        }
        seen[pc] |= through;
        use Opcode::*;
        if matches!(
            ins.op,
            AbruptJump | TryBegin | TryEnd | FinallyBegin | FinallyEnd
                | Await | Yield | YieldStar | AsyncGeneratorAwaitReturn
        ) {
            live |= through;
            continue;
        }
        let e = reg_effects(ins.op);
        let reg = |i: u8| slot(ins, i as usize);
        for &i in e.reads.iter().flatten() {
            live |= through & bit(reg(i));
        }
        if let Some(args) = e.staging {
            let area = staging_range(ins, args);
            for (i, &r) in registers.iter().enumerate() {
                if area.contains(&(r as usize)) {
                    live |= through & (1 << i);
                }
            }
        }
        for &i in e.writes.iter().flatten() {
            through &= !bit(reg(i));
        }
        if let Some(pair) = e.write_pair {
            through &= !(bit(reg(pair)) | bit(reg(pair).saturating_add(1)));
        }
        through &= !live;
        if through == 0 {
            continue;
        }
        match ins.op {
            Return | Throw => {}
            Jump => work.push((ins.a as usize, through)),
            JumpIfTrue | JumpIfFalse | JumpIfNullish => {
                work.push((ins.a as usize, through));
                work.push((pc + 1, through));
            }
            _ => work.push((pc + 1, through)),
        }
    }
    live
}
/// 校验一个寄存器机函数体。返回错误列表（空 = 通过）。
///
/// 两层：
/// 1. **静态**：每槽角色匹配（未用槽为 0）、寄存器/表索引上界、staging
///    区不越界。
/// 2. **def-use 数据流**：沿 CFG 传播 must-defined 位图（merge 取交集），
///    每条指令的读寄存器/ staging 区必须在所有到达路径已定义；handler
///    入口（catch_pc）只继承 TryBegin 处已定义的寄存器 + catch_reg。
pub fn verify_reg(spec: &RegVerifySpec) -> Vec<RegVerifyError> {
    let mut errors: Vec<RegVerifyError> = Vec::new();
    let code = spec.code;
    let rc = spec.register_count as usize;
    // ---- 第一遍：静态角色/上界 ----
    for (pc, ins) in code.iter().enumerate() {
        let sig = signature(ins.op);
        for (i, role) in sig.iter().enumerate() {
            let v = slot(ins, i);
            match role {
                OpRole::None => {
                    if v != 0 {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: slot {} must be 0, got {v}", ins.op, i),
                        });
                    }
                }
                OpRole::Reg | OpRole::Reg2 | OpRole::RegBase => {
                    if v as usize >= rc {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!(
                                "{:?}: register index {v} out of range (register_count={rc})",
                                ins.op
                            ),
                        });
                    } else if *role == OpRole::Reg2 && v as usize + 1 >= rc {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!(
                                "{:?}: pair base {v}+1 out of range (register_count={rc})",
                                ins.op
                            ),
                        });
                    }
                }
                OpRole::Const => {
                    if v as usize >= spec.constants_len {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: constant index {v} out of range", ins.op),
                        });
                    }
                }
                OpRole::FallbackLocal => {
                    if v > spec.locals_len {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: fallback slot {} out of range", ins.op, v - 1),
                        });
                    }
                }
                OpRole::Local => {
                    if v >= spec.locals_len {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: local slot {v} out of range", ins.op),
                        });
                    }
                }
                OpRole::Upvalue => {
                    if v as usize >= spec.upvalues_len {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: upvalue index {v} out of range", ins.op),
                        });
                    }
                }
                OpRole::Func => {
                    if v == 0 || v as usize > spec.functions_len {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: function id {v} out of range", ins.op),
                        });
                    }
                }
                OpRole::Jump => {
                    if v as usize > code.len() {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: jump target {v} out of range", ins.op),
                        });
                    }
                }
                OpRole::Handler => {
                    if v as usize >= spec.handlers.len() {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: handler index {v} out of range", ins.op),
                        });
                    }
                }
                OpRole::Abrupt => {
                    if v as usize >= spec.abrupt_jump_targets.len() {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("AbruptJump: index {v} out of range"),
                        });
                    }
                }
                OpRole::Template => {
                    if v as usize >= spec.template_sites_len {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: template site {v} out of range", ins.op),
                        });
                    }
                }
                OpRole::ClassField => {}
                OpRole::Ref => {
                    if v >= spec.ref_count {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!("{:?}: ref id {v} out of range", ins.op),
                        });
                    }
                }
                OpRole::Count | OpRole::Kind => {}
                OpRole::DisposeKind => {
                    if v > 1 {
                        errors.push(RegVerifyError {
                            pc,
                            message: format!(
                                "AddDisposableResource: kind must be 0/1, got {v}"
                            ),
                        });
                    }
                }
            }
        }
        // staging 上界。
        let effects = reg_effects(ins.op);
        if let Some(staging) = effects.staging {
            let range = staging_range(ins, staging);
            if range.end > rc {
                errors.push(RegVerifyError {
                    pc,
                    message: format!(
                        "{:?}: staging [r{}..r{}) exceeds register_count={rc}",
                        ins.op, range.start, range.end
                    ),
                });
            }
        }
    }
    for (index, handler) in spec.handlers.iter().enumerate() {
        let mut check = |pc: &Option<u16>, what: &str| {
            if let Some(pc) = pc {
                if *pc as usize >= code.len() {
                    errors.push(RegVerifyError {
                        pc: 0,
                        message: format!("handler {index} {what} pc {pc} out of range"),
                    });
                }
                if handler.catch_reg as usize >= rc {
                    errors.push(RegVerifyError {
                        pc: 0,
                        message: format!("handler {index} catch_reg out of range"),
                    });
                }
            }
        };
        check(&handler.catch_pc, "catch_pc");
        check(&handler.finally_pc, "finally_pc");
    }

    // ---- 第二遍：def-use 活性数据流（must-defined，merge 交集） ----
    let n = code.len();
    let mut defined_in: Vec<Option<BitSet>> = vec![None; n + 1];
    let mut worklist: Vec<usize> = Vec::new();
    if n > 0 {
        defined_in[0] = Some(BitSet::new(rc));
        worklist.push(0);
    }
    while let Some(pc) = worklist.pop() {
        if pc >= n {
            continue; // 落到函数尾（隐式 return undefined）。
        }
        let Some(current) = defined_in[pc].clone() else { continue };
        let ins = &code[pc];
        let effects = reg_effects(ins.op);
        let slot_of = |i: u8| slot(ins, i as usize) as usize;
        // 读检查：所有读/staging 寄存器必须已定义。
        for r in effects.reads.iter().flatten() {
            let idx = slot_of(*r);
            if idx < rc && !current.contains(idx) {
                errors.push(RegVerifyError {
                    pc,
                    message: format!(
                        "{:?}: reads r{idx} which is not defined on all paths",
                        ins.op
                    ),
                });
            }
        }
        if let Some(staging) = effects.staging {
            for idx in staging_range(ins, staging) {
                if idx < rc && !current.contains(idx) {
                    errors.push(RegVerifyError {
                        pc,
                        message: format!(
                            "{:?}: staging register r{idx} not defined on all paths",
                            ins.op
                        ),
                    });
                }
            }
        }
        // 转移：只插入写（definedness 单调；读不改变集合）。
        let mut out = current.clone();
        for w in effects.writes.iter().flatten() {
            out.insert(slot_of(*w));
        }
        if let Some(pair_slot) = effects.write_pair {
            let base = slot(ins, pair_slot as usize) as usize;
            out.insert(base);
            out.insert(base + 1);
        }
        // 后继边。
        let mut successors: Vec<(usize, BitSet)> = Vec::new();
        match ins.op {
            Opcode::Jump => successors.push((ins.a as usize, out)),
            Opcode::JumpIfFalse | Opcode::JumpIfTrue | Opcode::JumpIfNullish => {
                successors.push((ins.a as usize, out.clone()));
                successors.push((pc + 1, out));
            }
            Opcode::AbruptJump => {
                let target = spec
                    .abrupt_jump_targets
                    .get(ins.a as usize)
                    .copied()
                    .unwrap_or(0) as usize;
                successors.push((target, out));
            }
            Opcode::Return | Opcode::Throw => {}
            Opcode::TryBegin => {
                // try 体 fallthrough 用 out；handler 入口只继承 try 入口
                // 状态（current，非 out——TryBegin 自身无写，二者一致）。
                if let Some(handler) = spec.handlers.get(ins.a as usize) {
                    if let Some(catch_pc) = handler.catch_pc {
                        let mut catch_set = current.clone();
                        catch_set.insert(handler.catch_reg as usize);
                        successors.push((catch_pc as usize, catch_set));
                    }
                    if let Some(finally_pc) = handler.finally_pc {
                        successors.push((finally_pc as usize, current.clone()));
                    }
                }
                successors.push((pc + 1, out));
            }
            _ => successors.push((pc + 1, out)),
        }
        for (target, set) in successors {
            if target > n {
                continue;
            }
            match &mut defined_in[target] {
                None => {
                    defined_in[target] = Some(set);
                    worklist.push(target);
                }
                Some(existing) => {
                    if existing.intersect(&set) {
                        worklist.push(target);
                    }
                }
            }
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(code: &[Instruction], rc: u16) -> RegVerifySpec<'_> {
        RegVerifySpec {
            code,
            register_count: rc,
            handlers: &[],
            abrupt_jump_targets: &[],
            constants_len: 4,
            functions_len: 2,
            locals_len: 2,
            upvalues_len: 0,
            template_sites_len: 0,
            ref_count: 0,
        }
    }

    #[test]
    fn live_on_resume_tracks_branch_reads_and_staged_args() {
        use Instruction as I;
        use Opcode::*;
        let code = [
            I::a(LdaTrue, 0),
            I::ab(JumpIfFalse, 4, 3),
            I::abc(GetProp, 1, 0, 2),
            I::a(Jump, 5),
            I::ab(Mov, 2, 0),
            I::abc(CallMethod, 1, 0, 1),
            I::a(Return, 1),
        ];
        assert_eq!(live_at(&code, 0, &[0, 1, 2, 3, 4]), 0b1110);
        assert_eq!(live_at(&code, 4, &[0, 1, 2, 3, 4]), 0b0011);
        assert_eq!(live_at(&code, 6, &[4, 1]), 0b10);
    }

    #[test]
    fn live_on_resume_merges_backedges_without_resurrecting_killed_values() {
        use Instruction as I;
        use Opcode::*;
        let code = [
            I::a(LdaFalse, 2),
            I::ab(JumpIfTrue, 4, 2),
            I::abc(SetNamedProp, 1, 0, 2),
            I::a(Jump, 0),
            I::a(Return, 3),
        ];
        assert_eq!(live_at(&code, 0, &[0, 1, 2, 3]), 0b1010);
        assert_eq!(live_at(&code, 3, &[0, 1, 2, 3]), 0b1010);
    }
    #[test]
    fn accepts_straight_line_code() {
        // r0 = 1; r1 = 2; r0 = r0 + r1; return r0
        let code = [
            Instruction::ab(Opcode::LdaConst, 0, 0),
            Instruction::ab(Opcode::LdaConst, 1, 1),
            Instruction::abc(Opcode::Add, 0, 0, 1),
            Instruction::a(Opcode::Return, 0),
        ];
        assert_eq!(verify_reg(&spec(&code, 2)), Vec::<RegVerifyError>::new());
    }

    #[test]
    fn iterator_close_only_reads_its_record() {
        for op in [Opcode::IterClose, Opcode::AsyncIterClose] {
            let mut code = [
                Instruction::ab(Opcode::LdaConst, 1, 0),
                Instruction::a(op, 1),
            ];
            assert!(verify_reg(&spec(&code, 2)).is_empty());
            code[1] = Instruction::a(op, 0);
            assert!(verify_reg(&spec(&code, 2)).iter().any(|e| e.pc == 1));
        }
    }

    #[test]
    fn rejects_read_of_undefined_register() {
        // Add reads r1 before任何定义。
        let code = [
            Instruction::ab(Opcode::LdaConst, 0, 0),
            Instruction::abc(Opcode::Add, 0, 0, 1),
            Instruction::a(Opcode::Return, 0),
        ];
        let errors = verify_reg(&spec(&code, 2));
        assert!(errors.iter().any(|e| e.pc == 1 && e.message.contains("not defined")));
    }

    #[test]
    fn rejects_register_index_out_of_range() {
        let code = [
            Instruction::ab(Opcode::LdaConst, 0, 0),
            Instruction::ab(Opcode::LdaConst, 5, 0), // r5 越界（rc=2）
            Instruction::a(Opcode::Return, 0),
        ];
        let errors = verify_reg(&spec(&code, 2));
        assert!(errors.iter().any(|e| e.pc == 1 && e.message.contains("out of range")));
    }

    #[test]
    fn branch_merge_intersects_defined_sets() {
        // r0 = 1; if (r0) { r1 = 2 } ; return r0   —— r1 只在一边定义，
        // 合流后读 r1 必须报错。
        let code = [
            Instruction::ab(Opcode::LdaConst, 0, 0), // 0: r0 = 1
            Instruction::ab(Opcode::JumpIfFalse, 4, 0), // 1: false → 4
            Instruction::ab(Opcode::LdaConst, 1, 1),    // 2: r1 = 2
            Instruction::a(Opcode::Jump, 4),            // 3: → 4
            Instruction::a(Opcode::Return, 1),          // 4: return r1（一边未定义）
        ];
        let errors = verify_reg(&spec(&code, 2));
        assert!(errors.iter().any(|e| e.pc == 4 && e.message.contains("not defined")));
    }

    #[test]
    fn forwarding_super_needs_a_defined_constructor_pair() {
        let mut code = [
            Instruction::a(Opcode::LdaThis, 0),
            Instruction::abc(Opcode::CallSuper, 0, 0, u16::MAX),
            Instruction::a(Opcode::Return, 0),
        ];
        assert!(verify_reg(&spec(&code, 1)).iter().any(|e| e.message.contains("exceeds")));
        assert!(verify_reg(&spec(&code, 2)).iter().any(|e| e.message.contains("r1 not defined")));
        code[0] = Instruction::a(Opcode::PrepareSuperCall, 0);
        assert!(verify_reg(&spec(&code, 2)).is_empty());
        code[1] = Instruction::abc(Opcode::CallSuperWithArgumentList, 0, 0, 0);
        assert!(verify_reg(&spec(&code, 2)).is_empty());
    }

    #[test]
    fn call_staging_must_be_defined() {
        // r0 = f; Call dst=r0 base=r0 argc=1，但 r1（首参）未定义 → 报错。
        let code = [
            Instruction::ab(Opcode::LdaConst, 0, 0),
            Instruction::abc(Opcode::Call, 0, 0, 1),
            Instruction::a(Opcode::Return, 0),
        ];
        let errors = verify_reg(&spec(&code, 2));
        assert!(
            errors
                .iter()
                .any(|e| e.pc == 1 && e.message.contains("staging"))
        );
    }

    #[test]
    fn catch_entry_inherits_try_entry_state_only() {
        // try 内定义 r2；catch 读 r2（try 内才定义——必须报错：异常可能
        // 发生在 r2 定义前）。catch 只保证 try 入口集合 + catch_reg。
        let handlers = [RegHandlerSpec {
            catch_pc: Some(4),
            finally_pc: None,
            catch_reg: 1,
        }];
        let code = [
            Instruction::a(Opcode::TryBegin, 0),        // 0
            Instruction::ab(Opcode::LdaConst, 2, 0),    // 1: r2 = 1（try 体内）
            Instruction::a(Opcode::TryEnd, 0),          // 2
            Instruction::a(Opcode::Jump, 5),            // 3: 跳过 catch
            Instruction::a(Opcode::Return, 2),          // 4: catch: return r2 ✗
            Instruction::a(Opcode::Return, 1),          // 5
        ];
        let s = RegVerifySpec {
            code: &code,
            register_count: 3,
            handlers: &handlers,
            abrupt_jump_targets: &[],
            constants_len: 4,
            functions_len: 2,
            locals_len: 2,
            upvalues_len: 0,
            template_sites_len: 0,
            ref_count: 0,
        };
        let errors = verify_reg(&s);
        assert!(errors.iter().any(|e| e.pc == 4 && e.message.contains("not defined")));
    }

    #[test]
    fn loop_back_edge_consistency() {
        // r0 = 0; loop: r0 = r0 + 1; jump loop。back-edge 与入口集合一致。
        let code = [
            Instruction::ab(Opcode::LdaConst, 0, 0),    // 0
            Instruction::abc(Opcode::Add, 0, 0, 0),     // 1: r0 = r0+1
            Instruction::a(Opcode::Jump, 1),            // 2: → 1
        ];
        assert_eq!(verify_reg(&spec(&code, 1)), Vec::<RegVerifyError>::new());
    }

    #[test]
    fn yield_resume_write_makes_dst_defined() {
        // r0 = 1; yield r0 → r1（恢复值）; return r1。
        let code = [
            Instruction::ab(Opcode::LdaConst, 0, 0),
            Instruction::ab(Opcode::Yield, 1, 0),
            Instruction::a(Opcode::Return, 1),
        ];
        assert_eq!(verify_reg(&spec(&code, 2)), Vec::<RegVerifyError>::new());
    }
}
