# JustScript 里程碑

对照 [README](README.md) 的三种执行模式与命令行用法。基线为 2026-12-17 的 `d31959e`，验证环境为 Linux x86-64、Rust 1.102.0-nightly。

**M0 至 M28 已按下列范围通过验收。** 默认使用解释器，可启用 Cranelift JIT，或将脚本或 JavaScript 模块图编译为可链接的 AOT 目标文件。[发布验收记录](docs/release-checks.md)列出三种模式的实测范围、Test262 结果及已知差距。

## 目标与顺序

| 里程碑 | 当前状态 | 交付结果 | 依赖 |
| --- | --- | --- | --- |
| M0 构建与回归测试 | 已验收 | 工作区测试通过，四种构建配置可验证 | 无 |
| M1 命令行与文档 | 已验收 | README 示例可复现，REPL 能连续求值 | 可与 M0 并行 |
| M2 共享原生编译基础 | 已验收 | 已验证的字节码生成有效 IR，运行时调用约定有测试 | M0 的构建修复 |
| M3 JIT | 已验收 | 在进程内执行机器码，未覆盖的函数可回到解释器 | M2 |
| M4 AOT | 已验收 | 产出可链接的本机目标文件，宿主能调用导出入口 | M2，可与 M3 并行 |
| M5 发布验收 | 已验收 | 三种模式的结果、诊断、测试证据与文档一致 | M0 至 M4 |
| M6 普通函数调用与递归 | 已验收 | 原生函数传参、返回、递归，原生代码与解释器双向调用 | M3 至 M5 |
| M7 对象、数组与属性内联缓存 | 已验收 | 读写属性和数组元素、方法调用、缓存命中与失效验证 | M6 |
| M8 闭包与异常处理 | 已验收 | 捕获变量、异常处理器和 GC 根验证 | M7 |
| M9 迭代器、生成器与异步执行 | 已验收 | 迭代器关闭、上下文挂起与恢复、Promise 微任务顺序 | M8 |
| M10 类与构造调用 | 已验收 | 构造帧、继承、私有成员、静态初始化和展开参数 | M9 |
| M11 正则与带标签模板 | 已验收 | Unicode 捕获组名、独立匹配状态、模板站点身份 | M10 |
| M12 动态作用域 | 已验收 | 直接 eval 的词法绑定、展开实参、with 和动态名字查找 | M11 |
| M13 显式资源管理 | 已验收 | using、await using、逆序释放与异常合并 | M12 |
| M14 ES 模块 | 已验收 | 静态与动态导入、实时绑定、import.meta、顶层 await、模块打包 | M13 |
| M15 性能优化 | 已验收 | 原生局部变量快路径、数值转换、函数查找与正则程序复用 | M14 |
| M16 GC、内存与长期稳定性 | 已验收 | 跨执行回收、宿主根、调用缓冲区复用与原生回调合并 | M15 |
| M17 JIT 原生执行与寄存器访问 | 已验收 | 受保护的寄存器读写、整数位运算、回调后地址更新 | M16 |
| M18 函数调用与调用点缓存 | 已验收 | 同模块原生入口交接、四目标调用缓存、纯数值短函数紧凑栈帧 | M17 |
| M19 循环优化、类型特化与跨函数内联 | 已验收 | 计数循环、整数与属性访问特化、单目标与双目标数值函数内联 | M18 |
| M20 栈上替换与自适应编译 | 已验收 | 在长循环中转入原生代码，保留栈帧和指令预算 | M19 |
| M21 类型反馈与反优化 | 已验收 | 数值守卫反复失效时从当前指令恢复解释执行 | M20 |
| M22 SSA 与循环不变量 | 已验收 | 局部公共子表达式消除、常量优化、循环不变量外提 | M21 |
| M23 对象形状与多态属性缓存 | 已验收 | 优先探测上次命中形状，融合自有字段读取与整数累加 | M22 |
| M24 分代回收与分配优化 | 已验收 | 原地维护记忆集，消除两类不逃逸临时容器 | M23 |
| M25 JIT 代码复用与启动耗时 | 已验收 | 在同一引擎中复用活跃脚本的字节码和原生入口 | M24 |
| M26 AOT 模块图优化 | 已验收 | 对直接具名导入做受保护的跨模块内联 | M25 |
| M27 ECMAScript 兼容性与 Test262 | 已验收 | 修复 Symbol 描述、转换及属性描述符，逐变体核对状态 | M26 |
| M28 综合性能与发布验收 | 已验收 | 两轮性能测量、三模式验收、Linux x86-64 本地发布包 | M27 |

首版沿用现有的**寄存器式虚拟机**。原生后端先覆盖本机目标和普通脚本，明确列出支持的操作。跨平台编译、独立可执行文件、全部指令原生化和完整 ECMAScript 兼容性可独立推进。

## M0　恢复构建和测试（已验收）

原提交 `d31959e` 的三个字节码测试文件无法编译。排除 `js-bytecode` 时，其他测试有 1,320 项通过、9 项失败。恢复编译后另发现一项对象解构默认函数名断言过期。下表记录了处理方式。

| 范围 | 修复与回归验证 |
| --- | --- |
| [短路](crates/js-bytecode/tests/coalesce.rs)、[解构](crates/js-bytecode/tests/destructuring.rs)、[正则](crates/js-bytecode/tests/utf16_regex.rs) | 按 [寄存器指令签名](crates/js-bytecode/src/reg.rs) 检查分支、迭代器和常量索引。对象解构默认函数名取自绑定名 |
| [迭代器耗尽](crates/js-engine/tests/destructuring_reference_order.rs) | 每个目标只求值一次，在写入前合并正常值与耗尽后的 `undefined`，覆盖默认值、空位和剩余元素 |
| [严格模式](crates/js-engine/tests/class_strict_regions.rs)、[super](crates/js-engine/tests/toprimitive.rs) | 严格模式下删除不可配置的静态属性会抛错。计算属性名先于读取原型，键转换随后发生 |
| [具名生成器](crates/js-engine/tests/named_function_expression.rs) | 异常退出也恢复返回寄存器状态，参数默认值里的嵌套调用可以正常完成 |
| [异步迭代](crates/js-engine/tests/for_await.rs)、[正则解析](crates/js-parser/src/regexp.rs) | 排除测试自身 `.then()` 读取构造器的干扰。区分有无命名捕获组时的反向引用规则 |
| [垃圾回收](crates/js-engine/tests/gc.rs)、[弱引用](crates/js-engine/tests/weak_refs.rs) | 分别断言自动回收发生和完整回收后的存活量。手动 GC 在安全点处理清理队列，每个已清除的注册项独立传入其保留值 |
| [后端诊断](crates/js-engine/tests/diagnostics.rs)、[CLI](crates/js-cli/tests/backends.rs) | 修正 `NativeArtifact` 路径与配置条件。未启用和未实现的后端返回不同的 `EngineError::Fault`，附带源位置，CLI 退出码为 1 |

- [x] 迁移三个字节码测试文件并恢复全量测试。
- [x] 逐项复现和修正上述失败，增加副作用、嵌套调用和错误返回的回归测试。
- [x] 验证默认、`jit`、`aot` 和 `jit,aot` 四种 CLI 构建，以及各配置下的后端错误输出。

**M0 验收记录**　以下命令全部通过。默认和全功能测试各通过 1,407 项，失败 0 项，原有的反汇编调试用例 `verify::disasm_probe::dump` 保持忽略。

```bash
cargo test --locked --workspace
cargo build --locked -p js-cli
cargo build --locked -p js-cli --features jit
cargo build --locked -p js-cli --features aot
cargo build --locked -p js-cli --features jit,aot
cargo test --locked --workspace --all-features
```

## M1　让命令行和 README 一致（已验收）

- [x] 修订 [README](README.md)、[字节码架构](docs/bytecode-architecture.md)和 crate 简介，补全 11 个工作区成员及寄存器式解释器说明。
- [x] 保留 `--mode`，区分构建 feature 与实际可执行的后端。注明 CLI 使用 Script 语法目标，宿主通过 `Engine::run_module` 加载模块图。
- [x] 实现 [REPL](crates/js-cli/src/repl.rs) 和[集成测试](crates/js-cli/tests/repl.rs)。同一会话共享全局环境，支持多行输入、错误恢复、EOF 退出和管道输入。

**M1 验收记录**　在独立的干净构建目录中运行 README 示例和 M0 的六条命令。默认和全功能测试各通过 1,414 项，失败 0 项，忽略 1 项。运行 `scripts/test262-matrix.sh language-front-end`，44,475 个变体全部通过。构建和测试使用 nightly，开发与测试配置关闭调试符号，保留调试断言。

**交互验证**　在新构建的 CLI 中用终端和管道分别执行 README 示例。输入 `let n = 40`、`n + 2`、`throw 1`、`n + 3`，依次得到 `undefined`、`42`、带源位置的异常和 `43`。管道中不输出提示符。

**Test262 回归对比**　使用相同修订号分别运行 `d31959e` 和修改后的解释器，按路径和变体逐项比较，以下两个运行时分组均无状态变化。已有失败和未完成项仍需独立跟踪。

| 分组 | 通过 | 失败 | 未完成 | 跳过 |
| --- | ---: | ---: | ---: | ---: |
| `language-runtime` | 36,120 | 2 | 0 | 8,353 |
| `built-ins-runtime` | 46,068 | 157 | 10 | 796 |

## M2　打通共享的 Cranelift 编译路径（已验收）

- [x] [ISA 配置](crates/js-codegen/src/isa.rs) 支持本机 CPU 探测和完整目标三元组，区分无效三元组、不可用架构和配置错误。
- [x] [共享转换](crates/js-codegen/src/lower.rs) 先校验整个字节码模块，再为指定函数[生成 IR](crates/js-codegen/src/lower/emit.rs)，最后用目标 ISA 校验。覆盖常量、局部读写、数值运算、分支、跳转、返回和脚本完成值。
- [x] [调用约定](crates/js-codegen/src/abi.rs) 和 [VM 适配器](crates/js-vm/src/interp/native.rs) 传递参数、结果、上下文、异常、PC 和指令预算。[完整指令表与运行时约定](docs/cranelift.md) 记录了 22 条原生或带原生数值路径的指令、34 条由 VM 执行的指令、114 条暂不支持的指令，以及 GC 和回调重入规则。

**M2 验收记录**　[7 项转换测试](crates/js-codegen/tests/lowering.rs) 检查常量表达式、带参数的加法、分支、循环、空函数、目标配置和两个后端。非法跳转、越界寄存器和未定义寄存器在生成 IR 前被拒绝。未支持的属性读取可定位到函数名、PC、文件、行列和具体源码片段。

[5 项调用测试](crates/js-vm/src/interp/native/tests.rs) 用临时 JIT 模块执行生成的机器码。数值加法得到 42，字符串加法仅回调一次 VM 并得到 `"42"`。覆盖脚本完成值、逐次循环绑定、NaN、负零、`valueOf` 重入、异常和预算耗尽。测试入口独立于引擎调度。另有 2 项引擎诊断测试覆盖源码位置和错误目标。

```bash
cargo run --locked -p js-codegen --features ir --example ir -- 'function add(a,b){return a+b}' 1
cargo test --locked -p js-codegen --all-features
cargo test --locked -p js-vm --features native-tests --lib interp::native::tests
```

重复运行 M0 构建矩阵。四种 CLI 构建均通过。默认工作区测试通过 1,414 项，全功能测试通过 1,428 项，各失败 0 项、忽略 1 项。M2 沿用 M1 解释器的 Test262 基线。

## M3　JIT 实际执行机器码（已验收）

- [x] [JitCompiler](crates/js-codegen/src/jit/mod.rs) 使用 Cranelift 声明、定义和完成单函数编译，持有 `JITModule` 和入口。接通 [Engine](crates/js-engine/src/engine.rs)、[函数调用](crates/js-vm/src/interp/call.rs)、[VM 调度](crates/js-vm/src/interp/dispatch.rs) 与 CLI 的 `run`、`eval`、`repl`。
- [x] [引擎级缓存](crates/js-vm/src/jit.rs) 以 `(CodeId, function_index)` 为键，记录热度、编译尝试、原生入口、解释执行和回退原因。每次调用持有机器码的独立引用，允许回调重入。引擎释放缓存后，最后一个持有者负责释放代码页。
- [x] 按函数选择执行路径。先检查整个函数，再执行第一条指令。缓存未支持指令及其 PC。数值运算遇到其他类型时仅对该指令调用 VM，随后继续执行。异常沿用原栈帧和源码位置。JIT 模式下原生指令、解释执行、回调共享同一份指令预算。

**M3 默认策略**　脚本入口首次运行即尝试编译，普通函数第 16 次调用时编译。构造调用、生成器、异步函数和 ES 模块保留在 VM 中。可通过 `EngineConfig::jit_threshold` 调整阈值，通过 `Engine::jit_stats()` 获取累计统计。[JIT 文档](docs/cranelift.md#jit-execution) 定义了各项计数与生命周期。

**M3 验收记录**　[16 项引擎测试](crates/js-engine/tests/jit.rs) 在调试和优化构建中均通过。另有 [JIT 编译测试](crates/js-codegen/tests/lowering.rs)、[VM 调用测试](crates/js-vm/src/interp/native/tests.rs) 和 [CLI 测试](crates/js-cli/tests/backends.rs)。

| 执行路径 | 验收结果 |
| --- | --- |
| 原生执行 | 强制首调编译，`add(40, 2)` 得到 42，连续 21 次调用只编译一次，原生入口计数为 21 |
| 热度切换 | 默认阈值下调用 21 次，前 15 次解释执行、后 6 次原生执行 |
| 单条操作调用 VM | 同一份机器码执行 `add("4", 2)` 得到 `"42"`，数值类型检查触发一次 VM 调用，后续数值调用继续使用原生入口 |
| 整个函数解释执行 | 对含 `GetNamedProp` 的函数连续调用两次，仅尝试编译一次，两个调用都在解释器完成，`valueOf` 每次只执行一次 |
| 异常、重入和预算 | 异常保留定义与调用文件，回调可重入并请求 GC，无限循环和嵌套回调可由 `max_steps` 终止，混合执行预算精确到单条指令 |
| 缓存隔离 | 同名、同函数索引的不同脚本各自保留机器码。REPL 连续求值复用原函数 |

```bash
cargo build --locked -p js-cli --features jit
target/debug/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'function add(a,b){return a+b} add("4",2); add(40,2)'
cargo test --locked -p js-engine --features jit --test jit
cargo test --locked --release -p js-engine --features jit --test jit
```

M0 的四种 CLI 构建均通过。默认工作区通过 1,414 项，全功能通过 1,446 项，各失败 0 项、忽略 1 项。用固定修订号重跑解释器的 `language-runtime` 和 `built-ins-runtime`，与 M1 的 91,506 个变体逐项比较，状态变化为 0。已有失败和未完成项见 M1 表格。M3 的 JIT 验收范围为上述专项测试。四个 Test262 运行时分组的 JIT 结果见 M5。

## M4　AOT 交付可链接的目标文件（已验收）

- [x] [AotCompiler](crates/js-codegen/src/aot/mod.rs) 复用 M2 的 IR，通过 Cranelift `ObjectModule` 生成位置无关的机器码、只读脚本数据、导出入口和运行时重定位。`ObjectArtifact::finish()` 返回目标文件字节。
- [x] Rust 宿主通过 `Engine::compile_aot` 编译源码或用 `Engine::emit_object` 导出已编译脚本。[CLI](crates/js-cli/src/aot.rs) 支持 `--mode aot run` 和 `eval`，要求 `-o`，默认生成本机目标，可用 `--target` 指定完整三元组。编译阶段不执行 JS。
- [x] [Rust 宿主](crates/js-engine/examples/aot_host.rs) 通过 `Engine::run_linked` 调用入口。[链接指南](docs/aot.md) 说明运行时依赖与安全约定。编译成功后先写同目录临时文件，写完再重命名。

**M4 验收记录**　Linux x86-64 上对 `40 + 2;` 生成的 ELF 可重定位文件运行 `readelf -h -sW -rW`，确认导出 `justscript_entry`，三条重定位分别指向脚本数据、原生函数和外部符号 `justscript_runtime_v1`。调试和优化构建的宿主均返回 `Integer(42)`。

| 范围 | 实测结果 |
| --- | --- |
| [目标文件](crates/js-codegen/tests/aot.rs) | 架构、符号、重定位、常量、绑定和源码映射可验证。拒绝无效字节码、错误目标和不支持的函数 |
| [引擎](crates/js-engine/tests/aot.rs) | 编译含全局变量声明和自增的脚本后，原有计数仍为 0，新增变量仍未定义 |
| [CLI](crates/js-cli/tests/aot.rs) | 缺少输出路径、无效目标、语法错误、未支持的指令和写入失败均非零退出，无 panic，已有文件保持原样 |
| [链接回归](scripts/test-aot.sh) | 删除输入文件后链接并调用，算术、两种循环和字符串拼接结果正确。混合 BigInt 与 Number 在运行时抛出带原始位置的 `TypeError`，长循环触发步数限制 |

```bash
cargo test --locked -p js-codegen -p js-engine -p js-cli --features aot --test aot
cargo test --locked --release -p js-codegen -p js-engine --features aot --test aot
scripts/test-aot.sh
```

四种 CLI 构建均通过。默认工作区通过 1,414 项，全功能通过 1,454 项，各失败 0 项、忽略 1 项。M4 验收时 AOT 仅覆盖[指令表](docs/cranelift.md#opcode-coverage)支持的单入口经典脚本，不支持 ES 模块、嵌套函数和调用。每个宿主链接一份可信目标文件并使用同版本运行时。目标文件保留完整源码用于诊断。跨平台链接和三种模式的系统对比未计入 M4。

## M5　三种模式的一致性验证与发布验收（已验收）

- [x] [三模式对比](scripts/test-modes.py)为每份脚本生成并链接独立的目标文件。12 个用例在解释器、JIT 和链接后的 AOT 入口中完成值、异常类型、文件位置、JS 调用栈和执行后全局状态一致。逐个断言 JIT 确实进入机器码。
- [x] [引擎测试](crates/js-engine/tests/modes.rs)覆盖 `Compile / Module / Exception / Fault`。普通脚本通过 `run` 和 `execute` 检查，模块错误通过带加载器的宿主 API 触发。跨文件异常保留定义点与调用点。[模块运行时](docs/module-runtime.md#boundaries)列明各模式的静态加载和动态导入能力。
- [x] [Test262 运行器](crates/js-test262/src/runner.rs)支持隔离子进程选择解释器或 JIT，按变体记录 JIT 计数。[矩阵脚本](scripts/test262-matrix.sh)核对固定修订号，[差异脚本](scripts/diff-profile.py)逐项比较同一测试路径和变体。
- [x] [发布验收脚本](scripts/check-release.py)检查四种 CLI 构建、README 示例、REPL 异常恢复、IR、JIT 入口计数和 AOT 链接。保存代码与状态校验值、Git 提交号、工具链、平台、各分组统计及日志。

**M5 验收记录**　在独立检出目录应用候选改动并从空构建目录编译。默认工作区通过 1,418 项，全功能通过 1,459 项，各失败 0 项、忽略 1 项。对象创建、调用和 try/catch 的三项额外用例验证了 JIT 整体回退和 AOT 明确拒绝。跨文件异常栈覆盖解释器和 JIT，当时 AOT 尚不支持函数调用。

```bash
# 本机验证，不需要 Test262
scripts/check-release.py --quick

# 完整验收，使用 test262/test262 中的固定修订号
scripts/check-release.py
```

对照 M4 提交 `624add6` 的解释器，以[相同 Test262 修订号](test262-revision.txt)分组验收。下表运行时各行的解释器和 JIT 状态逐项相同，已包含原有失败、未完成和跳过项。

| 分组及阶段 | 通过 | 失败 | 未完成 | 跳过 | 至少一次进入 JIT 机器码的变体 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 语言前端 | 44,475 | 0 | 0 | 0 | — |
| 语言运行时 | 36,120 | 2 | 0 | 8,353 | 553 |
| 内置对象运行时 | 46,068 | 157 | 10 | 796 | 4,294 |
| Annex B 前端 | 1,377 | 0 | 0 | 0 | — |
| Annex B 运行时 | 761 | 516 | 0 | 100 | 43 |
| Intl402 运行时 | 3,334 | 2,998 | 0 | 350 | 62 |

两个后端分别对比 99,565 个运行时变体，各有 0 项状态变化。89,966 个实际执行的变体中，4,952 个至少一次进入 JIT 机器码，计数包括测试辅助脚本。AOT 验收限于单独链接的脚本。完整数据见[验收报告](docs/reports/m5.json)和[复现说明](docs/release-checks.md)。本里程碑完成发布前验证，未创建版本标签或对外发布制品。

## M6　普通函数调用与递归（已验收）

- [x] [共享 IR](docs/cranelift.md#ordinary-calls-and-recursion)支持普通 `Call`。机器码在调用点交回控制权，VM 解析当前函数值、传递实参并写回返回寄存器，调用方从下一条指令继续。递归使用 VM 栈帧。
- [x] [JIT](crates/js-engine/tests/jit.rs) 支持原生函数相互调用和解释器双向调用。专项测试覆盖回调请求 GC、异常传播、指令预算、800 层递归、超过调用深度上限后的引擎复用。
- [x] [AOT](docs/aot.md) 为脚本和每个函数生成独立机器码，链接时重定位入口表。按脚本标识和函数索引选择入口。跨脚本回调和入口退出后的函数复用已验证。**旧版目标文件需重新编译**，运行时符号已升级为 `justscript_runtime_v2`。
- [x] [三模式验收](scripts/test-modes.py)逐个核对 24 个脚本的值、异常或副作用，以及 JIT 和 AOT 的原生入口次数。涵盖声明提升、动态函数值、缺参、多余参数、默认参数、循环、递归与相互递归。
- [x] [发布验收报告](docs/reports/m6.json)记录默认工作区通过 1,418 项、全功能通过 1,463 项，各失败 0 项、忽略 1 项。固定 Test262 修订号对比 M5 提交 `2432cb3`，解释器和 JIT 的 99,565 个运行时变体各有 0 项状态变化。两个前端分组的状态也保持一致。JIT 在 7,100 个变体中至少进入一次机器码，计数包含辅助脚本。

| 示例 | 三种模式的返回值 | JIT 函数入口次数 | AOT 函数入口次数 |
| --- | ---: | ---: | ---: |
| `fib(10)` | 55 | 177 | 177 |
| `fib(30)` | 832040 | 2,692,537 | 2,692,537 |

脚本入口各执行一次，恢复调用方不重复计数。JIT 阈值为 1，`fib` 只编译一次。测试显式设置 100,000,000 步，保留引擎默认的 10,000,000 步限制。当前调用仍经过 VM 分派，验收关注语义和实际执行路径。

```bash
scripts/test-modes.py --fib30
scripts/check-release.py
```

**M6 验收范围**　AOT 只接收所有函数体都在[指令表](docs/cranelift.md#opcode-coverage)覆盖范围内的经典脚本。捕获外层绑定、方法调用、展开实参、构造调用和异常处理器仍有限制。JIT 对不支持的函数保留解释执行。链接与运行已在 Linux x86-64 上验证。

## M7　对象、数组、属性访问及内联缓存（已验收）

- [x] [共享 IR](docs/cranelift.md#opcode-coverage) 新增 28 条受支持指令。支持对象和数组字面量、计算属性、对象展开、读写、删除、`in`、方法和访问器。方法调用保留原始接收者，复合赋值只转换一次属性键。
- [x] [属性内联缓存](crates/js-vm/src/property_ic.rs)按函数和指令位置隔离。普通对象每处最多保存 4 组形状、属性键和槽位信息。数组每次检查索引、边界和空洞。命中读取当前值，写入经过 GC 写屏障。未命中调用 VM 执行当前指令。
- [x] [JIT 测试](crates/js-engine/tests/jit.rs)覆盖对象增删属性、访问器替换、原型方法更新、冻结、代理、键转换、回调重入、数组截断、缓存容量、GC 和指令预算。循环分配对象或数组时允许 VM 在结果写入寄存器之后执行 GC 检查。
- [x] [大字面量编译](docs/cranelift.md#literal-construction)将连续构造指令分组，每组最多 64 条，在分支目标、调用和属性缓存位置断开。逐条检查步数预算并保留出错位置。
- [x] [三模式验证](scripts/test-modes.py)新增 18 个用例，共 42 个。JIT 和 AOT 逐函数核对机器码入口与属性缓存计数。2,000 轮分配测试得到 1,999,000，读取命中 3,998 次，其中数组命中 1,999 次，未命中 2 次。

```bash
cargo build --locked -p js-cli --features jit
target/debug/justscript --mode jit --jit-stats eval \
  'var o={x:40}; for(let i=0;i<2;i++)o.x=o.x+1; o.x'
scripts/test-modes.py --fib30
scripts/check-release.py
```

**M7 边界**　JIT 和 AOT 通过运行时辅助函数探测缓存。原型链、访问器、代理、Symbol 键、数组空洞和长度写入等走 VM 语义。解释器保留原有读写路径。迭代器展开、`new` 和异常处理器等指令尚未接入共享 IR。性能样本与严格 GC 审计提示见[验收说明](docs/release-checks.md#objects-arrays-and-property-caches)。

**M7 验收记录**　Linux x86-64 上工作区默认配置通过 1,418 项，全功能配置通过 1,474 项，均为 0 失败、1 忽略。按固定 Test262 修订号对照 M5 提交 `2432cb3` 并核对 M6 报告，两个前端分组和 99,565 个运行时变体的状态均无变化。解释器与 JIT 分别验证运行时分组，AOT 单独链接验收。89,966 个实际执行的变体中，48,656 个进入过 JIT 机器码，350 个至少命中一次属性缓存。统计包含辅助脚本，详见[完整报告](docs/reports/m7.json)。

## M8　闭包与异常处理（已验收）

- [x] [共享编译路径](docs/cranelift.md#closures)新增支持 16 条指令，包括捕获变量、绑定引用、控制转移、普通 `new` 表达式和 `instanceof`。每次创建闭包时解析共享单元。支持多级捕获、兄弟闭包共享、不同调用和循环迭代各自保存状态，以及箭头函数的词法 `this`。
- [x] [异常展开](docs/cranelift.md#exception-handling)支持显式抛错、辅助函数异常和跨帧传播。每层 `finally` 单独保存待处理的完成记录与异常栈。普通退出恢复原结果，新的返回、抛错或跳转按经过的作用域覆盖原结果。步数耗尽仍是不可捕获的引擎错误。
- [x] [运行时](crates/js-vm/src/interp/dispatch.rs)修复内层仅有 `catch` 时返回跳过外层 `finally`、内层处理器覆盖外层待处理结果的问题。活动帧和挂起的生成器都会追踪保存的值。测试覆盖跨脚本 GC、嵌套回调、捕获常量和暂时性死区。
- [x] [AOT 元数据](crates/js-codegen/src/aot/image.rs)保存捕获描述符、名称、处理器和跳转表。字节码升至第 20 版，旧目标文件需重新编译。宿主调用结束后，留在同一引擎里的闭包仍可通过保留的字节码访问其上下文。
- [x] [三模式验证](scripts/test-modes.py)新增 21 个用例，共 63 个。对照返回值、异常栈、全局副作用、逐函数入口次数和属性缓存计数。12 万轮闭包压力测试中，每种模式均完成 6 次年轻代回收并返回 `239999`。详见[验收说明](docs/release-checks.md#closures-and-exception-handling)。

```bash
cargo build --locked -p js-cli --features jit
target/debug/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'function make(x){return n=>x+=n} const next=make(39);
   try {throw next(1)} catch(e) {next(2)} finally {next(1)}'
scripts/test-modes.py --fib30
scripts/check-release.py
```

**M8 边界**　普通 `new` 表达式调用 VM 的构造路径。构造函数帧、生成器和异步恢复仍由 VM 处理。直接 eval、迭代器展开、类和 ES 模块等仍有限制。AOT 要求经典脚本中的所有函数体均在[指令覆盖范围](docs/cranelift.md#opcode-coverage)内。

**M8 验收记录**　Linux x86-64 上默认配置通过 1,420 项，全功能配置通过 1,484 项，各为 0 失败、1 忽略。按固定 Test262 修订号对照 M5 提交 `2432cb3` 及 M6、M7 报告，两个前端分组和 99,565 个运行时变体的状态均无变化。89,966 个实际执行的变体中，67,949 个进入过 JIT 机器码，计数包含辅助脚本。AOT 单独链接验证。详见[完整报告](docs/reports/m8.json)和[严格 GC 审计记录](docs/release-checks.md#closure-lifetime-stress-check)。

## M9　迭代器、生成器与异步执行（已验收）

- [x] [共享 IR](crates/js-codegen/src/lower/emit.rs)新增 18 条支持指令。171 条寄存器指令中，31 条采用原生控制流或数值路径，7 条探测属性缓存，83 条调用 VM，50 条暂未支持。迭代器推进可在分配后触发 GC 轮询。
- [x] [生成器](crates/js-vm/src/interp/generator.rs)在调用时初始化参数，首次执行函数体时选择编译策略。普通 `yield` 恢复到下一条指令，`yield*` 可在原位置继续委托。`.next(value)`、`.throw()`、`.return()` 共用原有的寄存器、捕获变量、异常处理器和待完成的 `finally`。
- [x] [异步执行](crates/js-vm/src/interp/async_iter.rs)由 Promise 的反应记录持有可追踪的挂起帧。多次运行脚本或输入多行 REPL 后，仍可按任意顺序兑现或拒绝不同的 Promise。异步生成器按队列处理请求。
- [x] [同步转异步迭代器](crates/js-vm/src/builtins/iterator.rs)在同一次 Promise 反应中注册成功与失败处理器，消除 `for await...of` 多余的微任务。测试覆盖提前关闭、关闭时抛错、异步委托和迭代值被拒绝。
- [x] [AOT 元数据](crates/js-codegen/src/aot/image.rs)保留函数类别和参数初始化结束位置。挂起对象不保存机器码地址，链接调用结束后可以在同一引擎中通过字节码恢复。字节码沿用第 20 版，原生调用约定新增挂起状态，目标文件应使用配套版本重新生成。
- [x] [三种模式验证](scripts/test-modes.py)增加 25 个用例，共 88 个。核对结果、微任务执行后的全局状态、逐函数入口和缓存计数。12 万次 `yield` 的压力测试中，三种模式都经历年轻代回收并得到 `7200060001`。严格 GC 审计仍有栈地址候选，详见[验证记录](docs/release-checks.md#suspension-lifetime-stress-check)。

```bash
cargo build --locked -p js-cli --features jit
target/debug/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'function* values(){yield 1;yield* [20,21]}
   var sum=0;for(const n of values()) sum+=n;sum'
scripts/test-modes.py --fib30
scripts/check-release.py
```

**M9 边界**　Promise 的调度、迭代协议和执行帧的保存仍由 VM 管理。模块顶层 `await` 走模块执行器。构造函数帧、直接 eval、带展开参数的调用、显式资源管理等仍受[后端指令范围](docs/cranelift.md#opcode-coverage)限制。AOT 要求经典脚本中所有函数体都可编译。

**M9 验收记录**　Linux x86-64 上默认配置通过 1,422 项，全功能配置通过 1,490 项，各为 0 失败、1 忽略。以 M8 提交 `e627143` 为基线，解释器和 JIT 均修复了同一 `for await...of` 测试的严格与非严格变体。语言运行时分组实际执行 36,122 个，全部通过，跳过 8,353 个。其余分组状态不变。89,966 个实际执行的运行时变体中，73,394 个进入过 JIT 机器码，计数包含辅助脚本。AOT 单独链接验收。详见[完整报告](docs/reports/m9.json)和[验收说明](docs/release-checks.md)。

## M10　类与构造调用（已验收）

- [x] [共享 IR](crates/js-codegen/src/lower.rs)新增 30 条支持指令。171 条寄存器指令中，37 条走原生控制流或数值路径，7 条探测缓存，107 条调用 VM，20 条暂未支持。
- [x] [构造调度](crates/js-vm/src/interp/object_ops.rs)统一处理普通构造、派生构造、绑定函数和 Proxy。普通调用和构造调用共享同一函数的编译结果。支持 `new.target`、默认参数转发和包含展开参数的函数、方法及构造调用。
- [x] [VM 帧](crates/js-vm/src/frame.rs)承载构造器、`super()` 和实例初始化器。基类成功返回后才绑定派生类的 `this` 并初始化字段。异常展开会丢弃对应的返回动作。覆盖 800 层递归构造、600 层继承、400 层字段递归与超限后的引擎复用。
- [x] [类成员](crates/js-vm/src/interp/class_ops.rs)支持计算键、静态字段和代码块、私有字段、方法、访问器及 `#x in obj`。借用方法保留原定义环境。普通实例的自有数据属性可命中 IC，删除后能正确转到原型访问器。
- [x] [AOT 镜像](crates/js-codegen/src/aot/image.rs)保留类构造器标记。加载前验证标记组合、私有名常量、方法模板捕获索引，以及 `super()` 所读的寄存器范围和赋值状态。
- [x] [三种模式验证](scripts/test-modes.py)新增 44 例，共 132 例。检查返回值、异常位置、可观察副作用、各函数入口与缓存计数。覆盖基类抛错后重试、重复绑定、初始化器异常，以及链接结束并 GC 后调用实例方法。

```bash
cargo build --locked -p js-cli --features jit,aot
target/debug/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'class Base { #x; constructor(x){this.#x=x} read(){return this.#x} }
   class Counter extends Base { delta=2; read(){return super.read()+this.delta} }
   new Counter(...[40]).read()'
scripts/test-modes.py --fib30
scripts/check-release.py
```

**M10 当时的边界**　VM 管理实例分配、私有身份检查、原型查找与内建调用。直接 eval、带标签模板、正则字面量、显式资源管理和 ES 模块仍受[后端指令范围](docs/cranelift.md#opcode-coverage)限制。JIT 可按函数回退，AOT 要求经典脚本的所有函数体均可编译。

**M10 验收记录**　Linux x86-64 上默认配置通过 1,424 项，全功能配置通过 1,496 项，各为 0 失败、1 忽略。对照 M9 提交 `dbb5564`，解释器和 JIT 的 99,565 个运行时变体状态均无变化。89,966 个实际执行的变体中，86,066 个进入过 JIT 机器码，计数包含辅助脚本。10 万次派生类构造在三种模式下均返回 5,000,050,000，两个原生后端各命中 99,999 次公开字段读取。详见[完整报告](docs/reports/m10.json)和[验收说明](docs/release-checks.md#classes-and-construction)。

## M11　正则表达式与带标签模板（已验收）

- 正则组名和反向引用先解码 Unicode 转义，再校验标识符和重名。修复了 Test262 内建对象中 10 个未完成的变体。
- 每次执行正则字面量都创建独立的对象和 `lastIndex`。模板按 realm 和站点复用冻结对象，保留原始文本与转义结果。
- AOT 映像保留模板表，校验器拒绝长度不一致的模板和损坏的正则常量。三种模式新增 7 个对照用例。

## M12　直接 eval 与动态作用域（已验收）

- 普通及展开参数形式的直接 eval 都按调用位置恢复可见绑定。共享变量写回、私有名和被遮蔽的 eval 均由 VM 处理。
- `with` 动态读取名字时检查对象环境、`Symbol.unscopables` 和方法接收者。每个直接 eval 调用点必须有且只有一份合法的环境记录。
- 三种模式新增 15 个对照用例。运行时送入 eval 的新源码有独立的代码身份，AOT 调用方通过 VM 执行这些源码。

## M13　显式资源管理（已验收）

- `using` 和 `await using` 保留每个作用域的释放栈，按注册顺序的逆序处理。异步释放可在同一指令暂停多次，恢复时继续处理剩余资源。
- 三种模式新增 10 个对照用例，覆盖正常完成、提前返回、循环跳出、生成器关闭及 `SuppressedError` 合并。

## M14　ES 模块与异步加载（已验收）

- `run --module` 使用文件加载器。JIT 按模块和函数身份选取机器码，模块求值器管理实时绑定、导入请求和顶层等待。
- `Engine::compile_module_aot` 打包可发现的 JavaScript 依赖和解析结果。链接运行时从内嵌源码恢复模块声明，执行已保存的字节码及机器码。旧对象需用 `justscript_runtime_v3` 重新生成和链接。
- [四模块测试](scripts/test-aot.sh)在三种模式均得到 42。删除全部源文件后的 AOT 入口计数为 `[1, 1, 2, 1, 1]`。计算得到的路径只能访问包内模块，JSON 和文本模块尚未纳入 AOT 包。
- 校验器按执行语义读取两种迭代器关闭指令的唯一输入寄存器，修复了顶层 await 与 catch 解构组合的误拒绝。

## M15　系统性性能优化（已验收）

- 共享降低路径覆盖 171 条寄存器指令，43 条使用原生控制流或快路径，7 条经过属性缓存，121 条调用运行时。完整清单见[指令表](docs/cranelift.md#opcode-coverage)。
- 局部变量访问检查初始化、可变性与共享状态，数字转换保留负零和 NaN。函数缓存按内部代码身份查找。解释器对整数自增和自减执行溢出检查，超出范围后走通用路径。解释器仅保留最近一个正则字面量的不可变编译结果。
- [性能报告](docs/performance.md)给出可复现命令、基线与耗时分布。[发布验收](docs/release-checks.md)记录 165 个链接脚本、独立的模块测试、工作区测试和 Test262 逐项对照。机器可读结果见[完整报告](docs/reports/m15.json)。

**M15 验收记录**　默认配置通过 1,427 项，全功能配置通过 1,504 项，各为 0 失败、1 忽略。对照 M10 提交 `61a89e5`，解释器与 JIT 的 99,565 个运行时变体中，10 项从未完成变为通过，其余状态一致。89,966 个执行变体中有 89,930 个进入过 JIT 机器码，含辅助脚本。

## M16　GC、内存管理与长期运行稳定性（已验收）

- 空闲时批量回收不再使用的字节码、模板站点、模块元数据和 JIT 机器码。存活的函数与生成器保留所属代码，代码编号不复用。编译失败时可释放未被诊断持有的源码。
- 补齐同线程空闲引擎和正则字面量缓存的 GC 根。宿主跨执行持有结果时可使用 `RootedValue`，另提供 `Engine::memory_stats()` 和 `Engine::collect_garbage()`。
- 解释器复用已清空的局部变量、寄存器和参数缓冲区。JIT 与 AOT 合并连续局部读取和符合条件的整数更新，保留独立的指令预算、异常位置及溢出处理。AOT 对象与宿主需要一起重编译到 `justscript_runtime_v4`。
- [内存与性能报告](docs/memory.md)记录 5 万次短脚本提交、临时闭包压力、三种执行模式的测试方法及解释器回退项。[原始样本](docs/reports/m16-bench.json)和[完整验收](docs/reports/m16.json)可用于后续对照。

**M16 验收记录**　默认配置通过 1,433 项，全功能配置通过 1,512 项，各为 0 失败、1 忽略。165 个三模式脚本与模块图链接测试均通过。相对 M15，Test262 的 99,565 个运行时变体和两个前端组的状态均未变化。89,966 个执行变体中有 89,930 个进入过 JIT 机器码，含辅助脚本。

## M17　JIT 原生执行与寄存器访问（已验收）

- JIT 与链接 AOT 直接读写寄存器中的数值和布尔值，支持空值判断与七条整数位运算。171 条指令中，54 条有原生控制流或快路径，7 条经过属性缓存，110 条使用运行时。详见[指令表](docs/cranelift.md#opcode-coverage)。
- 进入机器码前检查寄存器数量，每次回调后重新获取寄存器地址。类型检查失败时保留原指令的预算、异常位置和转换顺序。[寄存器测试](crates/js-codegen/tests/registers.rs)覆盖别名写入、数组迁移、长度不足和预算耗尽。
- 解释器直接使用寄存器中的数字做加法和整数比较，复用常量池中的属性名。修复整数乘法丢失负零的问题。AOT 对象与宿主需要一起重编译到 `justscript_runtime_v5`。
- 相对 M16，15 轮交替测量中，JIT 数值循环、字段访问和数组循环耗时中位数分别下降 21.9%、13.2% 和 39.6%，链接 AOT 混合负载下降 14.0%。连续执行 5 万次短脚本时，JIT 峰值内存中位数从 14.3 MiB 增至 15.4 MiB。
- [测量与复现](docs/native-registers.md)包含数值边界对照、三种执行模式的计时与长期运行峰值内存。[原始样本](docs/reports/m17-bench.json)和[完整验收](docs/reports/m17.json)可用于后续对照。

**M17 验收记录**　默认配置通过 1,434 项，全功能配置通过 1,519 项，各为 0 失败、1 忽略。171 个三模式脚本与模块图链接测试均通过。相对 M16，Test262 的 99,565 个运行时变体和两个前端组的状态均未变化。89,966 个执行变体中有 89,930 个进入过 JIT 机器码，含辅助脚本。

## M18　函数调用、调用点缓存与原生函数间调用（已验收）

- JIT 与链接 AOT 在同一模块、同一执行域内，按调用方函数和字节码位置缓存最多四个目标。重复调用直接选择已编译入口，第五个目标和冷函数保留通用分派。每次调用重新读取闭包、接收者和捕获变量。回收代码并重排槽位时清空目标映射，保留存活函数的计数。
- 原生函数交接由宿主循环执行，递归使用 VM 栈。简单参数从调用方寄存器初始化。需要 `arguments`、剩余参数或转发实参的函数保留参数向量。短小的纯数值函数在实参、操作数和预算检查通过后使用紧凑栈帧。AOT 沿用 `justscript_runtime_v5`。
- [专项测试](crates/js-engine/tests/call_sites.rs)覆盖编译阈值、代理撤销、跨次执行、深递归、异常栈和指令预算。[调用统计](docs/cranelift.md#call-site-counters)可通过 CLI、嵌入接口和 Test262 报告读取。
- 相对 M17，首次调用即编译时，固定目标、双目标、方法和递归的 JIT 耗时中位数分别下降 42.5%、38.4%、12.8% 和 15.4%。使用默认阈值 16，反复调用驱动函数时，固定目标和双目标分别下降 37.4% 和 33.6%。链接 AOT 的调用专项与混合负载分别下降 46.8% 和 14.1%。
- 在同时启用 JIT 和 AOT 的构建中，解释模式数值循环和数组循环分别慢了 10.6% 和 7.0%，JIT 字段访问慢了 6.0%。默认构建的数值和数组循环未复现降速，正则负载慢了 2.0%。连续执行 3,000 段创建并调用临时闭包的脚本时，JIT 峰值内存中位数从 21.21 MiB 增至 21.30 MiB。
- [性能与复现](docs/native-calls.md)记录 15 轮交替对照、内存开销和 4,608 项 Node.js 数值核对。另附[原始样本](docs/reports/m18-bench.json)和[完整验收](docs/reports/m18.json)。

**M18 验收记录**　默认配置通过 1,434 项，全功能配置通过 1,527 项，各为 0 失败、1 忽略。179 个三模式脚本与模块图链接测试均通过。相对 M17 提交 `cc88e8c`，Test262 的 99,565 个运行时变体和两个前端组的状态均未变化。JIT 统计中有 698,485 次通过缓存直接交接，默认阈值下这批用例没有触发紧凑数值栈帧。

## M19　循环优化、类型特化与跨函数内联（已验收）

- 解释器合并相邻的局部读取、整数分支、更新和数值加法写回。JIT 与链接 AOT 在循环中检查整数加减的溢出，复用已命中的属性缓存执行可写字段更新和稠密数组元素累加。访问器、空洞、共享绑定和需要类型转换的值继续使用原有语义。
- 计数循环执行第一轮后，检查步长、上下界、累加器与剩余预算。满足条件时，Cranelift 用整数下标和浮点累加器按原顺序计算，退出时写回并执行最后一次条件判断。40 万轮求和中有 399,999 轮走这条路径。
- 跨函数内联支持循环内目标明确的短数值函数，也能识别条件表达式选出的两个目标。每次实参求值后重新核对函数身份、模块、执行域、调用缓存、栈深度和回收检查时机。固定和双目标的 20 万次调用分别内联了 193,748 和 193,746 次。普通调用仍可处理重绑定、代理和类型转换。
- [执行统计和限制](docs/cranelift.md#loop-optimizations)区分原生入口次数与内联次数。AOT 宿主接口更新为 `justscript_runtime_v6`，须同时重建旧目标文件和宿主。字节码版本仍为 20。
- 优先复测 M18 出现回退的三项负载。对比同时启用 JIT 和 AOT 的 M18 构建，解释模式数值循环和数组循环耗时中位数分别下降 18.3% 和 9.6%，JIT 字段更新下降 25.8%。这三项相对 M17 也分别下降 8.2%、2.7% 和 21.1%。
- JIT 首次调用即编译时，数值循环、固定目标与双目标调用相对 M18 分别减少 70.1%、24.6% 和 20.8% 的耗时。双目标用例在本阶段首版慢了 2.9%，跟踪局部变量两条赋值路径后消除了这项回退。链接 AOT 调用专项与混合负载分别下降 29.0% 和 14.2%。
- 仍有小幅回退。JIT 递归与正则负载分别慢了 1.6% 和 0.3%，默认解释器构建中的部分调用负载慢了至多 2.1%。连续运行 3,000 段临时闭包脚本时，JIT 峰值内存中位数增加 272 KiB。默认阈值的双目标调用在两轮复测中分别快了 2.6% 和 16.9%，共享主机上的波动较大。[性能与复现](docs/loop-optimizations.md)和[原始样本](docs/reports/m19-bench.json)保留两轮数据。

**M19 验收记录**　默认配置通过 1,434 项，全功能配置通过 1,536 项，各为 0 失败、1 忽略。191 个三模式脚本和模块图链接测试通过，997 组指令预算对照一致。相对 M17 和 M18，Test262 的 99,565 个运行时变体和两个前端组逐项状态均未变化。默认阈值下 Test262 触发了 257,179 次整数分支融合，其他新增路径由[专项测试](crates/js-engine/tests/optimizations.rs)及数值对照验证。详见[完整验收](docs/reports/m19.json)。

## M20　栈上替换与自适应编译（已验收）

- 在普通函数已执行的后向跳转上计数。达到阈值后，从已验证的目标指令转入 JIT，继续使用现有寄存器、捕获变量、异常处理栈和剩余预算。同一次调用只记一次。
- 默认阈值 16 下，单次调用 `sum(400000)` 触发一次栈上替换，397,951 轮使用原生寄存器累加，返回 `79999800000`。短循环保持解释执行。生成器、异步函数、超过 2,048 条指令的函数和超过 4,096 的阈值不启用这条路径。
- [切换测试](crates/js-engine/tests/tiering.rs)覆盖闭包读取、异常捕获和 finally。详见[切换规则](docs/adaptive-execution.md#tier-transitions)。

## M21　类型反馈与反优化（已验收）

- 每段原生执行用四个槽记录数值守卫失败的位置和次数。同一位置第八次失败时，在类型转换产生副作用前交还解释器，归还当前指令的预算，禁止本次调用再次切换。后续调用可继续使用编译结果。
- 实测对象的 `valueOf` 调用 7,000 次，没有重复转换。BigInt 和数值循环共 601 组预算，在阈值 1 和 16 下分别与 M19 的退出码、输出和错误栈逐项一致。此策略只处理数值路径，AOT 继续使用逐条回退。

## M22　SSA、公共子表达式和循环不变量（已验收）

- 对内联的纯数值函数按常量位模式、操作数顺序和运算符复用 SSA 值。AOT 打开 Cranelift 速度优化。15 条指令的循环可以将 `s+=a*b` 中的数值不变量外提，保留首尾两轮的寄存器语义。
- 30 万轮乘积累加，默认阈值下有 297,950 轮走专用路径。下标相关表达式和有副作用的转换保持原语义。解释器、两种 JIT 阈值和链接 AOT 均通过 6,912 项数值对照。

## M23　对象形状与多态属性缓存（已验收）

- 四形状缓存优先探测上次命中的槽。对 `s+=o.x`，确认普通对象、形状、自有数据属性和整数范围后，融合读取、加法和局部变量写回。
- 交替读取两种形状 20 万次，默认 JIT 命中融合路径 197,694 次。将字段改成 getter 后，测试验证读取次数和返回值。访问器、未命中和溢出保留常规路径。

## M24　分代回收、逃逸与分配优化（已验收）

- 沿用现有分代 GC，消除小回收标记时的记忆集复制，原地保留仍指向年轻代的记录并限制空闲容量。
- 对 `({p:x}).p` 和 `[x][0]` 做局部逃逸判断。严格匹配寄存器和属性键后可省去临时容器，保留输入值身份。10 万轮测试中默认 JIT 记录 195,904 次分配消除。逃逸对象仍分配，GC 压力用例也保留真实分配。
- 连续执行 3,000 段不同的临时闭包脚本，解释器峰值内存中位数由 14,744 降到 14,392 KiB，JIT 由 22,040 升到 22,092 KiB。

## M25　JIT 代码复用与启动耗时（已验收）

- 在同一引擎内，最近一次不超过 64 KiB、文件名与源码完全相同的脚本可复用存活字节码。最多 32 个弱引用槽查找原生入口。每次执行仍分配独立的代码标识，保留模板对象身份和独立计数。
- 阈值 1 下，连续 100 次 `Engine::run` 的编译尝试从 200 降到 2，耗时中位数从 73.258 降到 6.834 毫秒。该缓存不跨进程。REPL 每次使用不同文件名，100 次提交耗时从 69.317 升到 69.673 毫秒。

## M26　AOT 模块图和跨模块内联（已验收）

- 全图验证后解析具名导入的函数声明，对循环内短数值函数做内联。实参求值后检查实时绑定、模块身份、执行域、栈深度、回收时机和指令预算。动态导入与间接转出继续常规调用。
- [链接测试](scripts/test-aot.sh)删除源码后执行 30 次调用，在第 25 次后替换导出函数。实测内联 24 次，三模式均返回 42。宿主和目标文件须一起重建，运行时符号升级到 `justscript_runtime_v7`，字节码版本仍为 20。

## M27　ECMAScript 兼容性与 Test262（已验收）

- 将内置符号放到每个执行域的 Symbol 构造函数上，修正属性描述符、字符串转换和 `undefined` 描述。传入 Symbol 时抛出 TypeError。
- 与 M19 相比，42 个 Symbol 变体和 2 个 String 转换变体从失败变为通过，其余状态不变。两个前端组状态不变。解释器与 JIT 的 99,565 个运行时变体逐项一致，其中 86,339 通过、3,627 失败、9,599 跳过、0 未完成。详见[分类结果](docs/release-checks.md#test262-regression-results)。

## M28　综合性能与发布验收（已验收）

- 以 M19 的 `566d19d` 为基线，每轮预热后交替测量 15 次，保留两轮原始样本。默认 JIT 数值循环耗时中位数下降 74.2% 至 76.9%，固定目标调用下降 52.3% 至 53.3%，临时容器读取下降 79.6% 至 80.2%。
- 两轮都出现回退。默认 JIT 方法调用慢了 7.5% 至 9.0%，递归慢了 4.9% 至 5.5%，正则慢了 7.0% 至 7.7%。阈值 1 的数组循环慢了 13.6% 至 15.1%。链接 AOT 调用专项慢了 8.4% 至 8.7%，混合负载慢了 2.6% 至 2.8%。详见[测量与复现](docs/adaptive-execution.md#m28-measurements)和[原始数据](docs/reports/m28-bench.json)。
- [完整发布检查](docs/reports/m28.json)通过。默认配置 1,434 项通过，全功能配置 1,544 项通过，各有 1 项既有忽略，均为 0 失败。198 个三模式脚本和额外模块图链接检查通过。Test262 运行期间实际记录 14 次栈上替换和 103 次数值反优化。
- 沿用工作区版本 0.1.0，生成 Linux x86-64 本地归档 `target/dist/justscript-0.1.0-linux-x86_64.tar.gz`，包含 CLI、匹配源码、验收报告和 SHA-256 清单。解包后校验文件，并复测解释器、JIT 和重新链接的 AOT 宿主。公开发布与创建标签另行处理。
