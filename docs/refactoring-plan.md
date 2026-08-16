# 大文件拆分与重构规划

> 状态：阶段 1 ✅（ebfcb40）、阶段 2 ✅（9705e91..5ca3a44，builtins 33,578 行 → 27 文件，最大 3,444）、
> 阶段 4 ✅（9e27944..cb332c6，value.rs 2,016 → 4 文件、object/mod.rs 1,133 → 6 文件）、
> 阶段 3 ✅（44c3be0..299081b，interp.rs 16,986 行 → 10 文件，最大 2,970）、
> 阶段 5 ✅（cee4f95..ea493dc，parser/engine/bytecode-compiler 外围全部拆完）。
> **五阶段重构全部完成。**
> 原则：**只移动代码，不改行为**。每步拆分后 `cargo test --workspace` 全绿 +
> test262 profile 基线 diff（PASS→FAIL/INCOMPLETE = 0）才进下一步，一步一提交。

## 一、现状清单（>900 行的文件）

| 文件 | 行数 | 性质 |
|---|---|---|
| `js-vm/src/builtins.rs` | ~33,000 | 781 个内建实现 + ID 表 + 3400 行 dispatch + 25 个家族 + install/wire 注册 |
| `js-vm/src/interp.rs` | 16,945 | Interpreter + step() 分派 + 属性/调用/生成器/异步/eval/模块求值 |
| `js-vm/src/regex_string_properties.rs` | 8,847 | 纯生成数据表（@generated，不拆内容） |
| `js-bytecode/src/compiler.rs` | 7,223 | AST→字节码编译器 |
| `js-vm/src/regex.rs` | 3,540 | 正则引擎：AST+Parser+Compiler+Pike VM 三合一 |
| `js-parser/src/early_errors.rs` | 2,432 | Early Error Checker（impl ~1500 行） |
| `js-parser/src/expr.rs` | 2,421 | 表达式解析 |
| `js-lexer/src/unicode_id_tables.rs` | 2,206 | 纯生成数据表（不拆） |
| `js-runtime/src/value.rs` | 2,016 | Value + Cell/Binding + 生成器状态机 + JsBigInt 算术 |
| `js-engine/src/pipeline.rs` | 1,909 | Engine 入口 + 模块链接 + ModuleEvaluator 三合一 |
| `js-parser/src/stmt.rs` | 1,689 | 语句解析 + import/export |
| `js-runtime/src/gc/heap.rs` | 1,320 | 分配/页管理/标记/GcHeap（内聚尚可，不动） |
| `js-runtime/src/object/mod.rs` | 1,133 | ObjectData + Promise/迭代器/TypedArray 数据类型 |

## 二、问题诊断

1. **builtins.rs 全家桶**：ID 表、调度器、实现、注册、辅助全在一个命名空间，冲突面巨大。
2. **interp.rs 八种职责**，与 builtins.rs 双向耦合（builtins 拿 `&mut Interpreter` 回调 ~40 个方法）。
3. **js-runtime 按层不按域**：value.rs / object/mod.rs 混杂多个领域的数据类型；既有空的
   `builtins/` 目录骨架说明按域拆分的意图未执行。

## 三、实施阶段

### 阶段 1：js-vm 正则子系统（热身，~12,400 行）

`regex.rs` + `regex_string_properties.rs` 改为目录模块：

```
js-vm/src/regex/
├── mod.rs          # 公开类型 re-export + compile() 入口 + 集成测试
├── ast.rs          # Ast / UnicodeSet / Modifiers / Insn / RegexProgram / RegexMatch
├── parser.rs       # struct Parser + 解析辅助
├── compiler.rs     # AST → Insn 编译 + compile()/compile_js_string() 入口
├── vm.rs           # 执行器 / VmCtx / 字符分类 / case 等价辅助
└── properties.rs   # ← regex_string_properties.rs 原样搬入（@generated）
```

手法：子模块统一 `use super::*;` 减少导入手术；共享类型留在 mod.rs（父模块私有项对子模块天然可见），
跨兄弟模块引用的项标 `pub(super)`。外部引用 `crate::regex::RegexProgram` 不变。

### 阶段 2：builtins.rs 按家族拆分 ✅ 已完成（9705e91..5ca3a44，10 个原子提交）

```
js-vm/src/builtins/
├── mod.rs          # pub use 聚合 + all_builtins() + install_globals 骨架
├── id.rs           # 781 个 ID 常量（机械搬出）
├── dispatch.rs     # Builtin + call_fallback 巨型 match
├── helpers.rs      # arg_*/this_*/coerce/native_fn/namespace/错误构造（先做，其他文件的落点）
├── array.rs  string.rs  number_math.rs  object_reflect.rs  promise.rs  json.rs
├── regexp.rs typed_array.rs(ArrayBuffer/DataView)  collections.rs(Map/Set/Weak*)
├── error.rs  date.rs  iterator.rs  atomics.rs  uri.rs  temporal.rs(将来可再拆子目录)
├── disposable.rs  shadow_realm.rs  proxy.rs  function.rs  u8_codec.rs(base64/hex)  test262.rs
```

关键：**不改 ID 调度机制**（781 ID + `all_builtins()` 原样），家族文件内函数签名不变，
mod.rs 统一 `pub use`，外部 `crate::builtins::xxx` 引用零改动。
顺序：helpers.rs → id.rs → 按家族逐个搬（每 2-3 个家族一个 commit）。

### 阶段 3：interp.rs 按职责拆分 ✅ 已完成（44c3be0..299081b，8 个原子提交；generator 部分随 1f1e5c2 入库）

实现与规划的差异：binding 解析并入 call.rs（调用前置解析）；dispose/using 续体并入 generator.rs（挂起语义同域）；realm 原型访问器与 GC 根留在 mod.rs。

```
js-vm/src/interp/
├── mod.rs          # Interpreter 定义 + new()/run() + NativeFn trait
├── dispatch.rs     # dispatch()/step()/handle_exception()
├── object_ops.rs   # get/set/delete/defineOwn/Proxy/原型链（~2900）
├── call.rs         # invoke/invoke_native/invoke_bytecode/arguments
├── generator.rs    # suspend/resume/yield*
├── async_iter.rs   # 迭代器协议 + Promise 组合器 + await 挂起
├── module_eval.rs  # run_module/GDI/dispatch_module/jobs drain
├── eval_realm.rs   # eval/ShadowRealm/动态 import
├── operators.rs    # op_add/op_compare/abstract_eq/数值工具
└── class_ops.rs    # 类元素/私有成员/函数命名
```

手法：`impl Interpreter` 块分散到多个文件（同 crate 内合法），**不引入 VmOps trait 抽象**。
顺序：先抽尾部自由函数（operators/工具）→ object_ops → 其余，最后才动 step()。

### 阶段 4：js-runtime 按域重排 ✅ 已完成（9e27944..cb332c6，6 个原子提交）

```
js-runtime/src/
├── value/mod.rs        # Value/ValueData/JsFunction/JsSymbol + is_str_white_space（823）
├── value/bigint.rs     # JsBigInt 算术（661）
├── value/binding.rs    # Cell/BindingCell/DynamicEnvironment/BindingError（275）
├── value/generator.rs  # GeneratorState/AsyncGeneratorState/Dispose*/IteratorRecord（276）
├── object/mod.rs       # ObjectData 核心 + Proxy/ShadowRealm/Collection/Arguments 等（640）
├── object/promise.rs   # Promise/fromAsync 全家桶数据类型（177）
├── object/iterator.rs  # IteratorData/helpers/WrappedIterator 系列（98）
├── object/typed_array.rs # TypedArrayKind/TypedArrayData/ArrayBuffer/DataView（238）
└── gc/                 # 不动
```

### 阶段 5：外围清理 ✅ 已完成（cee4f95..ea493dc，5 个原子提交）

module_item.rs(668)/pattern.rs(313) 拆出、parser 测试外移 tests/parser_unit.rs(800)、
pipeline.rs → engine.rs(940)+module_link.rs(405)+module_eval.rs(684)、
compiler.rs → compiler/{mod 2835, stmt 1556, expr 1670, pattern 594, class 604}。
early_errors.rs 按计划未动。

- **js-parser**：stmt.rs 拆出 `module_item.rs`（import/export）；expr.rs 拆出 `pattern.rs`（绑定模式）；
  parser.rs 的 ~790 行测试移到 tests/。early_errors.rs 暂不动。
- **js-engine**：pipeline.rs 拆为 `engine.rs` + `module_link.rs` + `module_eval.rs`。
- **js-bytecode/compiler.rs**：最后做，按语句/表达式/模式/类四个阶段拆目录；
  `compile_expr`（~680 行单 match）只挪不拆。

## 四、门禁与纪律

1. 前置：当前工作区改动必须已提交（拆分类 commit 的 diff 应几乎全是移动）。
2. 每步：`cargo test --workspace` + test262 language/built-ins profile 基线 diff，
   PASS→FAIL/INCOMPLETE = 0 才提交。
3. 不做的事：不改 ID 调度机制、不引入新 trait 抽象、不动 @generated 数据表内容、不顺手改代码。
4. 顺序：阶段 1 → 2 → 4 → 3 → 5（阶段 3 放 2 后：builtins 拆完后 interp 各方法的消费方一目了然）。
