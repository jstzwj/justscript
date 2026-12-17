# JustScript 里程碑

对照 [README](README.md) 的三种执行模式与命令行用法。基线为 2026-12-17 的 `d31959e`，验证环境为 Linux x86-64、Rust 1.102.0-nightly。

**M0 至 M4 已通过验收。** 默认使用解释器。CLI 和嵌入式引擎可选择 Cranelift JIT，也能将支持的脚本编译为可链接的 AOT 目标文件。下一步是 M5，比较三种模式并完成发布验收。

## 目标与顺序

| 里程碑 | 当前状态 | 交付结果 | 依赖 |
| --- | --- | --- | --- |
| M0 构建与回归测试 | 已验收 | 工作区测试通过，四种构建配置可验证 | 无 |
| M1 命令行与文档 | 已验收 | README 示例可复现，REPL 能连续求值 | 可与 M0 并行 |
| M2 共享原生编译基础 | 已验收 | 已验证的字节码生成有效 IR，运行时调用约定有测试 | M0 的构建修复 |
| M3 JIT | 已验收 | 在进程内执行机器码，未覆盖的函数可回到解释器 | M2 |
| M4 AOT | 已验收 | 产出可链接的本机目标文件，宿主能调用导出入口 | M2，可与 M3 并行 |
| M5 发布验收 | 待开展 | 三种模式的结果、诊断、测试证据与文档一致 | M0 至 M4 |

首版沿用现有的**寄存器式虚拟机**。原生后端先覆盖本机目标和普通脚本，明确列出支持的操作。跨平台编译、独立可执行文件、全部指令原生化和完整 ECMAScript 兼容性可独立推进。M5 的验收范围为实施建议。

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

**默认策略**　脚本入口首次运行即尝试编译，普通函数第 16 次调用时编译。构造调用、生成器、异步函数和 ES 模块保留在 VM 中。可通过 `EngineConfig::jit_threshold` 调整阈值，通过 `Engine::jit_stats()` 获取累计统计。[JIT 文档](docs/cranelift.md#jit-execution) 定义了各项计数与生命周期。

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

M0 的四种 CLI 构建均通过。默认工作区通过 1,414 项，全功能通过 1,446 项，各失败 0 项、忽略 1 项。用固定修订号重跑解释器的 `language-runtime` 和 `built-ins-runtime`，与 M1 的 91,506 个变体逐项比较，状态变化为 0。已有失败和未完成项见 M1 表格。JIT 验收范围为上述专项测试，完整 Test262 JIT 运行仍属于 M5。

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

四种 CLI 构建均通过。默认工作区通过 1,414 项，全功能通过 1,454 项，各失败 0 项、忽略 1 项。AOT 当前仅覆盖[指令表](docs/cranelift.md#opcode-coverage)支持的单入口经典脚本，不支持 ES 模块、嵌套函数和调用。每个宿主链接一份可信目标文件并使用同版本运行时。目标文件保留完整源码用于诊断。跨平台链接和三种模式的系统对比未计入 M4。

## M5　验证三种模式并发布

- [ ] 将同一组脚本交给解释器、JIT 和链接后的 AOT 入口，比较完成值、可观察副作用、异常类型、文件位置及 JS 调用栈。分别报告原生覆盖、解释回退和明确拒绝的用例。
- [ ] 验证 `Engine::run` 和 `Engine::execute` 维持 `Compile / Module / Exception / Fault` 四类错误。覆盖跨文件异常栈。对宿主模块加载和动态导入，按模式列明支持范围，参考[模块运行时](docs/module-runtime.md)和[多模块源码定位](docs/multi-module-source-map.md)。
- [ ] 固定 [Test262 修订号](test262-revision.txt)，用 [matrix 脚本](scripts/test262-matrix.sh) 重新建立解释器基线。按[五个独立分组](docs/test262-conformance.md)记录通过、失败、未完成和跳过，用 [diff-profile.py](scripts/diff-profile.py) 比较运行时报告。当前 [runner](crates/js-test262/src/runner.rs) 默认使用解释器，JIT 覆盖需要额外接入与记录。
- [ ] 将 M0 构建矩阵、README 示例、REPL 会话、JIT 原生入口计数和 AOT 链接示例纳入自动化回归。随版本保存提交号、工具链、平台和测试报告。

**验收**　能在全新检出的仓库中复现文档示例，支持范围内三种模式的可观察结果一致。与同一修订号的基线逐项比较，原本通过的运行时用例没有变为失败、未完成或跳过。历史 [Test262 快照](docs/test262-conformance.md) 和[性能记录](docs/perf-plan-2026-08-17.md) 仅供参考，本次 M0 和 M1 的验证范围见上文。
