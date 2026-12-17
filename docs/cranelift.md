# Cranelift IR and the VM calling convention

The `ir` feature of `js-codegen` translates one register function at a time.
Both `jit` and `aot` enable it. The interpreter-only CLI has no Cranelift dependency.
Run the following commands from the workspace root.

```bash
cargo run --locked -p js-codegen --features ir --example ir -- '40 + 2'
cargo run --locked -p js-codegen --features ir --example ir -- 'function add(a,b){return a+b}' 1
cargo test --locked -p js-codegen --all-features
cargo test --locked -p js-vm --features native-tests --lib interp::native::tests
```

The [example](../crates/js-codegen/examples/ir.rs) accepts a script, a function
index (default `0` for the script) and an optional full target triple.
It prints CLIF without evaluating the script. Look for `fadd` in `add` and
`@0002` for instructions associated with bytecode PC 2.

## Translation

[JIT](../crates/js-codegen/src/jit/mod.rs) selects the host ISA with CPU
feature detection. [AOT](../crates/js-codegen/src/aot/mod.rs) uses
[target-lexicon and Cranelift ISA lookup](../crates/js-codegen/src/isa.rs).
An omitted engine target resolves to the host triple. Invalid or incomplete
names, unavailable architectures and ISA settings errors have distinct error
variants. Only architectures built into Cranelift are available.

1. [lower_function](../crates/js-codegen/src/lower.rs) verifies **every**
   function with `verify_module` before indexing operands. A verification
   failure preserves the full list of bytecode errors.
2. It checks all instructions of the selected function before emission.
   An unsupported opcode rejects that function, including when the opcode
   is unreachable. A diagnostic identifies the function index, name, PC,
   opcode and source span. With a source file it includes line and column.
3. The [emitter](../crates/js-codegen/src/lower/emit.rs) builds blocks for
   reachable PCs. A distinct entry block permits loops back to PC zero.
   A jump to `code.len()` returns `undefined`. Higher targets fail verification.
   CLIF source locations store bytecode PCs, which index the source map.
4. `cranelift_codegen::verify_function` checks the result against the selected
   ISA. Both drivers expose the resulting `ir::Function` through `lower`.
   The JIT defines executable code from that IR. The [AOT compiler](aot.md)
   defines the position-independent script body, a public entry wrapper and
   read-only runtime data in a Cranelift `ObjectModule`. The wrapper passes
   the body and data to the linked runtime through symbol relocations.

## JIT execution

With `js-engine/jit` and `ExecutionMode::Jit`, the VM prepares the same
frame and bindings it uses for interpretation. The [call path](../crates/js-vm/src/interp/call.rs)
marks a fresh frame for selection. The [dispatcher](../crates/js-vm/src/interp/dispatch.rs)
consumes this flag before fetching the first opcode. A loop targeting PC zero
cannot select the frame a second time.

[The cache](../crates/js-vm/src/jit.rs) belongs to the engine's persistent
bytecode store. The key is `(CodeId, function_index)`. A new script has a
new `CodeId` even if it reuses the source name. Calling a retained JS function
in a later execution uses the defining script's identity. The cache holds no
JS values or pointers into the GC heap.

- Script entry index 0 is eager. The default `jit_threshold` is 16 ordinary
  calls. Values 0 and 1 both select the first call. A cold invocation stays
  in the interpreter until it returns. The VM also handles construction,
  generator calls, async functions and ES modules.
- The first hot invocation compiles the selected body independently. A
  rejected opcode caches its reason and PC and the whole body runs in the VM
  from the first instruction. Even an interpreted caller can invoke a native
  callee. Invalid bytecode, ISA and code generation errors remain faults.
- [JitCompiler::compile_function](../crates/js-codegen/src/jit/mod.rs)
  declares, defines and finalizes an entry in a Cranelift `JITModule`. The
  engine retains the artifact for its lifetime. Dispatch holds a separate
  `Rc` across the entire native call and releases all cache borrows before
  entry. A callback can compile or invoke more functions in the same cache.
  Executable pages are released when the last owner drops. There is no
  eviction policy yet.
- A successful return uses the existing `complete_return` path, including
  callback return slots and top-level job draining. Errors propagate through
  the normal JS exception or engine fault path.

### Observing execution

Run `cargo test --locked -p js-engine --features jit --test jit` for
[engine-level coverage](../crates/js-engine/tests/jit.rs). In a JIT build,
`Engine::jit_stats()` returns a snapshot in first-call order. The CLI flag
`--jit-stats` prints counters on stderr at exit, including after a runtime
error. The following fields separate entire invocations from individual
operations.

| Rust field | Meaning |
| --- | --- |
| `calls`, `heat` | All observed calls and calls eligible for compilation |
| `compilation_attempts` | Attempts, including a cached rejection |
| `native_entries` | Calls into finalized machine code, including calls that throw |
| `interpreted_calls`, `fallbacks` | Entire invocations handled by the interpreter and counts by reason |
| `numeric_slow_paths` | Non-number probes handled by a single VM operation inside native code |

## Opcode coverage

[The admission policy](../crates/js-codegen/src/lower.rs) classifies each
[register opcode](../crates/js-bytecode/src/reg.rs). New opcodes default to
unsupported. Native instructions can call helpers to read and write VM values.

| Handling | Opcodes | Behavior |
| --- | --- | --- |
| Native | `Nop`, `Jump`, `JumpIfTrue`, `JumpIfFalse`, `JumpIfNullish`, `Return` | Direct control flow with VM truthiness and nullish tests |
| Native | `LdaConst` | Emit the exact Number bits, use the pool through the VM for other values |
| Native | `Add`, `Sub`, `Mul`, `Div`, `Neg`, `Pos`, `ToNumeric`, `Inc`, `Dec` | Guarded IEEE-754 binary64 operations |
| Native | `Eq`, `StrictEq`, `Lt`, `Le`, `Gt`, `Ge` | Ordered Number comparisons, including NaN behavior |
| Runtime | `LdaUndefined`, `LdaNull`, `LdaTrue`, `LdaFalse`, `Mov` | Load or copy a VM value |
| Runtime | `LdaLocal`, `StaLocal`, `InitLocal`, `RenewLocal` | Preserve lexical cells, initialization checks and strict writes |
| Runtime | `SetCompletionValue`, `SetCompletionUndefined`, `LoadCompletionValue` | Use the script frame's completion record |
| Runtime | `Mod`, `Exp`, `Not`, `BitAnd`, `BitOr`, `BitXor`, `BitNot`, `Shl`, `Shr`, `Ushr`, `Typeof`, `Void`, `NullishCoal`, `ToString` | Use existing JS operators |
| Runtime | `GetGlobal`, `SetGlobal`, `GetGlobalObject`, `SetGlobalObject`, `GetGlobalLexical`, `SetGlobalLexical`, `InitGlobalLexical`, `TypeofGlobal` | Use the active realm and prepared global bindings |
| Unsupported | `LdaRestArgs`, `LdaThis`, `LdaNewTarget`, `LdaSuperBase`, `LdaUpvalue`, `LdaFunction`, `SetFunctionName`, `StaUpvalue`, `InitUpvalue` | Function state and captures |
| Unsupported | `In`, `Instanceof`, `GetProp`, `GetNamedProp`, `SetProp`, `SetPropStrict`, `SetNamedProp`, `SetNamedPropStrict`, `DeleteProp`, `DeletePropStrict`, `DeleteNamedProp`, `DeleteNamedPropStrict`, `GetMemberRef`, `PrepareMemberRef`, `LdaRefKey` | Property checks and references |
| Unsupported | `SetSuperProp`, `GetSuperProp`, `DeleteSuperProp`, `ThrowCallTarget`, `DefineDataProperty`, `DefineObjectPropertyNamed`, `DefineObjectPropertyComputed`, `DefineMethod`, `DefineObjectMethod`, `SetObjectPrototype`, `DefineGetter`, `DefineSetter`, `DefineObjectGetter`, `DefineObjectSetter` | Super and property definition |
| Unsupported | `GetPrivate`, `SetPrivate`, `DefinePrivate`, `DefinePrivateMethod`, `DefinePrivateGetter`, `DefinePrivateSetter`, `DefinePrivateMethodTemplate`, `DefinePrivateGetterTemplate`, `DefinePrivateSetterTemplate`, `PrivateIn` | Private elements |
| Unsupported | `NewObject`, `NewArray`, `ArrayPush`, `ArrayExtend`, `ObjectKeys`, `CopyDataProperties`, `NewRegex` | Allocation and spread |
| Unsupported | `Call`, `CallMethod`, `CallDirectEval`, `CallWithArgumentList`, `CallDirectEvalWithArgumentList`, `CallMethodWithArgumentList`, `New`, `NewWithArgumentList`, `CallSuper`, `CallSuperWithArgumentList`, `PrepareSuperCall` | Calls and construction |
| Unsupported | `AbruptJump`, `Throw`, `Yield`, `YieldStar`, `Await`, `AsyncGeneratorAwaitReturn`, `TryBegin`, `TryEnd`, `FinallyEnd` | Abrupt control flow, handlers and suspension |
| Unsupported | `GetIterator`, `IterNext`, `IterStep`, `IterValue`, `IterCollect`, `IterClose`, `RequireObjectCoercible`, `GetAsyncIterator`, `AsyncIterNext`, `AsyncIterComplete`, `AsyncIterValue`, `AsyncIterClose` | Iterators and coercibility |
| Unsupported | `GetTemplateObject`, `GetImportMeta`, `DynamicImport`, `DynamicImportSource`, `DynamicImportDefer`, `EnterWith`, `LeaveWith` | Templates, modules and with scopes |
| Unsupported | `SetClassHeritage`, `SetClassInstanceInitializer`, `DefineClassFieldKey`, `LoadClassFieldKey`, `ActivateClassPrivateEnvironment`, `DeactivateClassPrivateEnvironment` | Classes |
| Unsupported | `GetName`, `GetNameForCall`, `SetName`, `SetNameStrict`, `PrepareNameRef`, `PrepareNameRefStrict`, `GetNameRef`, `PutNameRef`, `TypeofName`, `DeleteName`, `DeleteGlobal` | Dynamic names and deletion |
| Unsupported | `EnterDisposableScope`, `AddDisposableResource`, `DisposeResources` | Explicit resource management |

A probe accepts only `ValueData::Integer` or `ValueData::Number`. It reads
all inputs before modifying a destination that might alias one of them.
If any operand fails the probe, the [VM adapter](../crates/js-vm/src/interp/native.rs)
calls [Interpreter::step](../crates/js-vm/src/interp/dispatch.rs) exactly once
at the original PC. The VM implements string concatenation, BigInt, object
coercion and JavaScript exceptions. The generated code resumes at the next
instruction on success. A probe performs no coercion or observable effects.

## Entry and callback contract

[abi.rs](../crates/js-codegen/src/abi.rs) defines the host and the fixed-width
`#[repr(C)]` scratch area. Both functions use the target's default C calling
convention. The following signatures show the types at the machine boundary.

```c
typedef uint32_t (*Helper)(void *host, Scratch *s, uint32_t request,
                           uint32_t a, uint32_t b);
typedef uint32_t (*Entry)(void *host, Scratch *s, Helper helper);
```

- The caller must keep the exact verified module and its machine code alive.
  Before entry, install a fresh ordinary frame in the active realm. Use the
  existing `build_locals` with JS arguments and initialize registers to
  `undefined`. Perform script declaration instantiation before entering a
  global body. Generator/async resumption, constructors and handler routing
  are outside the ordinary entry contract.
- `host` owns access to the VM and module graph. Generated code only sees
  the scratch area and helper pointer. No Rust enum layout, cell address,
  heap pointer or host code address is embedded in CLIF.
- `Scratch` contains `remaining: u64`, `lhs: f64`, `rhs: f64`, `pc: u32`,
  `predicate: u32`, `result: u32` and `numeric_slow_paths: u64` in that order. Helper requests execute
  one instruction, probe two registers, write a Number or Boolean, or evaluate
  a branch predicate. The return value stays in register `result`.
  `UINT32_MAX` selects the implicit `undefined` result.
- Status `0` succeeds, `1` propagates a rooted JS throw, `2` reports a fault
  and `3` stops on budget exhaustion. Probe status `4` selects the VM path
  inside CLIF. Rust helper panics are caught at the C boundary in unwind
  builds. The host retains the original exception and uses `pc + 1` for the
  interpreter's stack convention. The caller routes the outcome before
  polling the GC. A failure never restarts the function.
- Every native instruction publishes its PC and decrements the shared
  budget before effects. A zero balance exits immediately. For VM operations,
  `step` charges the current instruction, so the adapter credits that step
  before entry and synchronizes the remaining count after reentry. JIT mode
  checks the same budget at each interpreted or native instruction, including
  nested calls. Interpreter-only runs retain sampled checks.
- [NativeScope](../crates/js-runtime/src/gc/heap.rs) defers collection while
  native frames or callbacks are active. All JS values stay in VM frames,
  binding cells or host-owned pending results. The existing VM root scan
  covers registers, locals and completion records. Helpers can reenter JS.
  They reacquire the top frame after a callback and check depth and next PC.
  The adapter requests a GC poll at the next outer dispatch boundary.
  Long native loops can therefore defer collection until return or budget exit.

The [ABI tests](../crates/js-vm/src/interp/native/tests.rs) run the same JIT
compiler directly with a prepared frame to check individual helper calls and
the exact PC at throws and budget exits.
