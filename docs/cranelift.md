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
   failure preserves the full list of bytecode errors. When compiling
   multiple functions, the JIT can reuse this check for the last immutable
   module via a weak `Rc` identity. A replacement allocation must pass
   verification again.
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
   The JIT uses Cranelift's single-pass allocator for first-tier script
   entries with at least 512 instructions. Other entries use the default
   allocator. The [AOT compiler](aot.md)
   verifies the module once and defines one position-independent body per
   function, including the script. Its public wrapper passes a relocated
   entry table and read-only metadata to the linked runtime.

## JIT execution

With `js-engine/jit` and `ExecutionMode::Jit`, the general entry path prepares
the same frame and bindings as the interpreter. The [call path](../crates/js-vm/src/interp/call.rs)
marks a fresh frame for selection. The [dispatcher](../crates/js-vm/src/interp/dispatch.rs)
consumes that request before fetching the first opcode. A loop targeting PC zero preserves the
original invocation count. A separate back-edge countdown can request
[on-stack replacement](adaptive-execution.md#tier-transitions) for a running frame.

[The cache](../crates/js-vm/src/jit.rs) belongs to the engine's persistent
bytecode store. The key is `(CodeId, function_index)`. A new script has a
new `CodeId` even if it reuses the source name. Calling a retained JS function
in a later execution uses the defining script's identity. The cache retains
no JS values. Shape identity tokens are compared as integers.

- Script and module entries at index 0 are eager. The default `jit_threshold` is 16
  activations. Values 0 and 1 both select the first activation. An ordinary
  or async call counts immediately. Generator bodies count on first execution.
  Suspendable bodies retain their selected tier across resumptions.
  An eligible ordinary function can enter native code at a taken back edge.
  Ordinary calls and construction share the same entry for a given body.
  Constructors and module functions use the same threshold. A closure
  that escapes module evaluation keeps its defining bytecode identity.
- The first hot invocation compiles the selected body or reuses a live
  artifact for the same immutable bytecode and function index. A
  rejected opcode caches its reason and PC and the whole body runs in the VM
  from the first instruction. Even an interpreted caller can invoke a native
  callee. Invalid bytecode, ISA and code generation errors remain faults.
- [JitCompiler::compile_function](../crates/js-codegen/src/jit/mod.rs)
  declares, defines and finalizes an entry in a Cranelift `JITModule`. The
  engine retains the artifact while the associated bytecode is live.
  [Between-run maintenance](memory.md) retires unused entries and counters. Dispatch holds a separate
  `Rc` across the entire native call and releases all cache borrows before
  entry. A callback can compile or invoke more functions in the same cache.
  Executable pages are released when the last owner drops. There is no
  eviction policy yet.
- A [second tier](jit-traces.md) samples eligible loop headers and may
  compile a separate optimized control-flow graph. Its feedback, code
  and bailout counters belong to the individual function in the engine.
  The baseline remains available on every entry. Each optimized loop
  runs synchronously with no calls or GC points in its machine code.
- The [function compiler](jit-functions.md) uses the live call cache to
  embed short callees and uses shape guards for property access. It can
  also compile indexed arguments inside larger loops. During each such
  invocation, the cache stays borrowed and helpers cannot reenter JS.
  A failed guard discards staged writes and resumes ordinary lowering.
  [Optimized calls](jit-values.md) exchange 64-bit words. The public VM
  representation and linked entry contract remain unchanged.
- Ordinary returns deliver a value to the caller's destination. The
  `complete_return` path also handles callback slots, construction, async
  completion and top-level job draining. Errors propagate through the normal
  JS exception or engine fault path.

### Observing execution

Run `cargo test --locked -p js-engine --features jit --test jit` for
[engine-level coverage](../crates/js-engine/tests/jit.rs). In a JIT build,
`Engine::jit_stats()` returns a snapshot in first-call order. The CLI flag
`--jit-stats` prints counters on stderr at exit, including after a runtime
error. The following fields separate entire invocations from individual
operations.

| Rust field | Meaning |
| --- | --- |
| `calls`, `heat` | Observed activations and those eligible for compilation |
| `compilation_attempts` | First-tier attempts, including a cached rejection |
| `compilation_time` | Wall time spent creating the compiler and compiling both tiers, excluding reuse |
| `native_entries` | Invocations that enter machine code, including calls that throw. Resuming a caller adds no entry. |
| `interpreted_calls`, `fallbacks` | Entire invocations handled by the interpreter and counts by reason |
| `osr_entries` | Subset of native entries that began in the interpreter |
| `deoptimizations` | Exits back to the interpreter after a failed speculation in either JIT tier |
| `type_samples` | Eligible numeric observations at loop headers |
| `trace_compilations`, `trace_compile_failures` | Successful and failed numeric loop compilations |
| `trace_entries`, `trace_iterations` | Calls to specialized code and full trips committed there |
| `trace_stores` | Dense array writes committed by [numeric loops](jit-arrays.md). Discarded writes and ordinary property cache probes are excluded. |
| `trace_deopts`, `trace_widenings` | Subset of deoptimizations from the second tier and those invalidating an integer specialization |
| `function_compilations`, `function_compile_failures` | Installed whole functions and compiler errors for functions or argument expressions |
| `function_entries`, `function_bailouts` | Completed optimized calls and unsuccessful attempts that leave the ordinary entry intact |
| `function_inlines`, `frame_elisions` | Nested calls folded into this body and entries that avoid creating this function’s VM frame |
| `resident_calls` | Subset of `frame_elisions` completed while the native caller remained active, recorded on the callee |
| `forwarded_calls` | Successful `this.method.apply(this, arguments)` transfers counted on the wrapper. A subset of `frame_elisions` that can overlap with `resident_calls` |
| `shape_hits` | Own or inherited data reads using a learned layout on a successful optimized execution |
| `prototype_hits` | First-tier named reads that reused a guarded prototype path, included in `ic_load_hits` |
| `method_calls` | Combined lookup and call operations that completed inside native code, counted on the caller |
| `polymorphic_inlines` | Subset of `function_inlines` selected by a two-target guard in the optimizing tier |
| `argument_compilations`, `argument_entries`, `argument_bailouts` | Installed loop argument expressions, successful runs and guard failures |
| `shared_code_hits` | Installs of live machine code from another script identity |
| `numeric_slow_paths` | Non-number probes on the numeric slow path |
| `property_ic` | Property loads, stores and cache misses by function, described below |
| `call_ic` | Probes, installations and numeric leaf calls originating in this function. See [call-site counters](#call-site-counters). |
| `optimizations` | Inlined activations of this body and successful loop optimizations within it. See [loop optimizations](#loop-optimizations). |

## Property inline caches

First-tier JIT and AOT emit a property helper request at each eligible bytecode PC.
The [helper](../crates/js-codegen/src/abi.rs) probes the
[inline cache](../crates/js-vm/src/property_ic.rs) before invoking the
ordinary VM opcode. A successful probe reads the current slot or writes
through the GC barrier. A miss uses an uncached prototype or array length
check or executes the original VM opcode. Each path charges the same step.
The interpreter keeps its existing property paths.

JIT feedback belongs to a single engine, script `CodeId`, function index
and bytecode PC. AOT uses the same rules in a fresh table for each linked
invocation. An object file contains no cache state or process addresses.

- **Own data properties.** Each site stores up to four pairs of shape and
  property key, with the slot index for each. The name in a static access
  is fixed by the instruction. A computed string key must match the cached
  content. Computed keys over 128 UTF-8 bytes use generic lookup. Once the
  four entries are filled, additional layouts take the VM path. The runtime's
  [shape tree](../crates/js-runtime/src/object/shape.rs) is permanently
  rooted and non-moving. Entries retain only its integer identity, the slot
  and any computed name. The probe checks the receiver, shape and descriptor
  again on every access. Stores require a writable data descriptor.
- **New fields.** An existing shape transition for the exact key can
  create a default data slot, including the first slot of an empty object.
  Before writing, the helper checks absence on the receiver and inspects
  up to four live prototypes. A setter, non-writable inherited descriptor,
  unsupported prototype or longer unresolved walk requires VM dispatch.
  A successful transition contributes one store hit.
- **Dense arrays.** Each site can also cache the dense element path. Every
  use checks the current array, canonical index, bounds and hole marker.
  Indices can vary between hits. Array length changes, holes, sparse storage
  and accesses such as `a["01"]` use VM semantics. The cache never saves
  an element pointer. Constructor history on a real array is compatible
  with these checks. A direct read of its own length data descriptor
  counts as an uncached lookup. Length writes still use the VM.
- **Inherited data.** A named site can learn four [prototype paths](jit-object-access.md)
  independently of its own slots. The receiver and any intermediate
  prototype must match a shape that lacks this key or have an empty
  property table. A hit follows the current links up to two levels, checks
  every object and reads the current descriptor. The holder can use a
  guarded slot or a fresh dictionary lookup. The first read counts as a
  miss and a fill. Later hits contribute to `ic_load_hits`.
- **Observable operations.** The probe never converts an object key or
  invokes a getter. Accessors, deeper prototype chains, proxies, symbols
  and other unsupported receivers go through the VM.
  This preserves method receivers, throwing conversions and strict writes.
  All cache borrows end before user code can run. Compound assignments use
  the VM's prepared key so the conversion happens only once.

| CLI or linked host counter | Meaning |
| --- | --- |
| `ic_load_hits`, `ic_store_hits` | Cached slot, prototype path, dense element and shape transition hits |
| `ic_dense_hits` | Subset of those hits served by dense array elements |
| `ic_misses` | Uncached probes, including cold or uncached reads, array length and failing operations |
| `ic_fills` | New shape and key entries, prototype paths or dense guards |

## Opcode coverage

[The admission policy](../crates/js-codegen/src/lower.rs) classifies each
[register opcode](../crates/js-bytecode/src/reg.rs). The match is exhaustive. All 172
instructions have a lowering rule. There are 54 native control-flow or
fast-path instructions, 7 cached property operations and 111 runtime
operations. A native fast path can still call a helper on a guard miss.

| Handling | Opcodes | Behavior |
| --- | --- | --- |
| Native | `Nop`, `Jump`, `JumpIfTrue`, `JumpIfFalse`, `JumpIfNullish`, `Return` | Direct control flow, Boolean and nullish tests, VM fallback for other truthiness tests |
| Native | `Call`, `CallMethod`, `CallWithArgumentList`, `CallMethodWithArgumentList` | Dispatch a fixed or spread call and resume at the next PC |
| Native | `New`, `NewWithArgumentList`, `CallSuper`, `CallSuperWithArgumentList` | Dispatch a constructor and resume after instance initialization |
| Native | `LdaConst` | Emit exact Number bits outside literal runs. Other loads use the VM constant pool. |
| Native | `Add`, `Sub`, `Mul`, `Div`, `Neg`, `Pos`, `ToNumeric`, `Inc`, `Dec` | Guarded IEEE-754 binary64 operations |
| Native | `Eq`, `StrictEq`, `Lt`, `Le`, `Gt`, `Ge` | Ordered Number comparisons, including NaN behavior |
| Cached | `GetNamedProp`, `SetNamedProp`, `SetNamedPropStrict`, `GetProp`, `SetProp`, `SetPropStrict`, `GetMemberRef` | Guarded property loads and stores with VM fallback |
| Runtime | `NewObject`, `NewArray`, `AppendArrayLiteral`, `ArrayPush`, `ArrayExtend`, `CopyDataProperties` | Allocation, array construction and object spread |
| Runtime | `DefineDataProperty`, `DefineObjectPropertyNamed`, `DefineObjectPropertyComputed`, `DefineObjectMethod`, `DefineObjectGetter`, `DefineObjectSetter`, `SetObjectPrototype` | Define properties, methods, accessors and the prototype |
| Runtime | `LdaThis`, `PrepareMemberRef`, `LdaRefKey`, `In`, `DeleteProp`, `DeletePropStrict`, `DeleteNamedProp`, `DeleteNamedPropStrict` | Receivers, key conversion, membership and deletion |
| Native | `LdaUndefined`, `LdaNull`, `LdaTrue`, `LdaFalse` | Write the primitive tag and any Boolean payload outside literal runs |
| Runtime | `LdaFunction`, `SetFunctionName` | Create a function with the VM's code identity and apply name inference |
| Native | `LdaLocal`, `StaLocal`, `Mov` | Register copies and guarded inline bindings |
| Runtime | `InitLocal`, `RenewLocal` | Preserve lexical cells, initialization checks and strict writes |
| Runtime | `SetCompletionValue`, `SetCompletionUndefined`, `LoadCompletionValue` | Use the script frame's completion record |
| Native | `BitAnd`, `BitOr`, `BitXor`, `BitNot`, `Shl`, `Shr`, `Ushr` | Guarded i32 operations, with unsigned results above i32 range widened to binary64 |
| Runtime | `Mod`, `Exp`, `Not`, `Typeof`, `Void`, `NullishCoal`, `ToString` | Use existing JS operators |
| Runtime | `GetGlobal`, `SetGlobal`, `GetGlobalObject`, `SetGlobalObject`, `GetGlobalLexical`, `SetGlobalLexical`, `InitGlobalLexical`, `TypeofGlobal` | Use the active realm and prepared global bindings |
| Native | `AbruptJump`, `FinallyEnd` | Exit to VM completion routing and resume at a verified target or leave the frame |
| Runtime | `LdaUpvalue`, `StaUpvalue`, `InitUpvalue` | Read, write or initialize a shared binding cell |
| Runtime | `PrepareNameRef`, `PrepareNameRefStrict`, `GetNameRef`, `PutNameRef` | Preserve the binding resolved before a compound assignment |
| Runtime | `TryBegin`, `TryEnd`, `FinallyBegin` | Install handlers and save or restore a pending completion |
| Runtime | `Throw`, `ThrowCallTarget` | Raise a JavaScript exception through the VM |
| Runtime | `Instanceof` | Test prototype membership or invoke the custom handler |
| Native | `Yield`, `YieldStar`, `Await`, `AsyncGeneratorAwaitReturn`, `AsyncIterClose` | Publish the suspension PC and return to the VM for state transfer |
| Runtime | `GetIterator`, `IterNext`, `IterStep`, `IterValue`, `IterCollect`, `IterClose` | Synchronous iteration, rest collection and completion-aware close |
| Runtime | `GetAsyncIterator`, `AsyncIterNext`, `AsyncIterComplete`, `AsyncIterValue` | Async and wrapped sync iterators with a separate await |
| Runtime | `LdaRestArgs`, `RequireObjectCoercible`, `ObjectKeys` | Rest parameters, destructuring checks and key enumeration |
| Runtime | `LdaNewTarget`, `LdaSuperBase`, `PrepareSuperCall` | Resolve the active new target, method home object or constructor pair |
| Runtime | `SetSuperProp`, `GetSuperProp`, `DeleteSuperProp`, `DefineMethod`, `DefineGetter`, `DefineSetter` | Super and property definition |
| Runtime | `GetPrivate`, `SetPrivate`, `DefinePrivate`, `DefinePrivateMethod`, `DefinePrivateGetter`, `DefinePrivateSetter`, `DefinePrivateMethodTemplate`, `DefinePrivateGetterTemplate`, `DefinePrivateSetterTemplate`, `PrivateIn` | Private elements |
| Runtime | `SetClassHeritage`, `SetClassInstanceInitializer`, `DefineClassFieldKey`, `LoadClassFieldKey`, `ActivateClassPrivateEnvironment`, `DeactivateClassPrivateEnvironment` | Classes |
| Runtime | `NewRegex`, `GetTemplateObject` | Create a fresh matcher object or retrieve the frozen template site |
| Native | `CallDirectEval`, `CallDirectEvalWithArgumentList` | Call with the lexical environment at this PC |
| Runtime | `GetImportMeta`, `DynamicImport`, `DynamicImportSource`, `DynamicImportDefer` | Module host requests and import metadata |
| Runtime | `EnterWith`, `LeaveWith`, `GetName`, `GetNameForCall`, `SetName`, `SetNameStrict`, `TypeofName`, `DeleteName`, `DeleteGlobal` | Dynamic name lookup, receiver selection and deletion |
| Runtime | `EnterDisposableScope`, `AddDisposableResource` | Track resources and their disposal methods |
| Native | `DisposeResources` | Hand control to the VM until all disposers have completed |

The local access helpers only read initialized inline cells and only write
mutable initialized inline cells. The VM handles shared bindings, temporal
dead zones and immutable writes.

## Native register access

The [emitter](../crates/js-codegen/src/lower/emit/register.rs) accesses the
VM's initialized register array. Each register is a 16-byte transparent
[`Value`](../crates/js-runtime/src/value/mod.rs) with a `repr(u8)` variant
tag at byte zero. The active Boolean, i32 and f64 payloads begin at offsets
1, 4 and 8 respectively. Compile-time assertions check the offsets, stride
and absence of destructors. The linked ABI depends on these values.

- The verifier bounds register indices. At every entry the generated code
  also checks the actual slice length against the function's register count.
  A short slice faults before charging an instruction or writing a register.
- A tag check precedes each payload read. The code never reads enum padding
  or dereferences a JS heap handle. It reads both operands before writing a
  destination, including when the destination aliases either source.
- Numeric constants, arithmetic, comparisons, numeric `Mov`, unary plus and
  `ToNumeric` can use the register array without callbacks. For computed
  Number results, converting to i32 and back must preserve the f64 bits
  exactly to allow compact storage. This keeps negative zero, NaN and values
  outside i32 range in floating-point form. Boolean branches and nullish
  tests inspect tags directly.
- Arithmetic and comparisons can reuse numeric constants from the two
  preceding instructions. The scan stops at a different opcode, a
  non-numeric constant, an incoming jump, an unwind or resume target, or
  the end of a literal helper. Each original load still publishes its PC,
  charges its step and writes the register. A budget exit therefore
  exposes the values of exactly the completed instructions.
- A failed arithmetic or comparison guard executes the original VM opcode
  once at its charged PC. The VM handles concatenation, BigInt, coercion,
  reentry and exceptions. Bitwise operations require i32 inputs and otherwise
  delegate to the ordinary opcode, including for non-integral Numbers.
  Their misses are separate from the arithmetic `numeric_slow_paths` counter.
- Register pointers expire at every callback. Before returning to native
  code the [helper](../crates/js-codegen/src/abi.rs) reacquires the slice,
  checks its length and publishes the new address. Every native return
  clears the pointer. Values stay rooted in the VM throughout.

The [ABI tests](../crates/js-codegen/tests/registers.rs) include a
callback-free arithmetic and branch sequence, relocated and short register
arrays, and a budget exit just before a write. See [M17 results](native-registers.md)
for performance and correctness measurements.

## Reducing VM callbacks

Two consecutive `LdaLocal` instructions can share one callback. The helper
charges the second load only after the first succeeds. It publishes the
second PC before checking the remaining budget. An exception at either load
keeps the original location. Incoming edges to the second instruction still
have their own block.

A local load, in-place `ToNumeric`, increment or decrement, and store back
to the same slot can also use one callback. It checks the remaining budget
and requires a mutable, initialized inline i32 binding. The helper updates
the local and the register after checking overflow. A failed guard leaves
both untouched and executes the original sequence with its normal charging
and coercions. This path is shared by JIT and linked AOT.

## Literal construction

The emitter groups up to 64 consecutive instructions into one helper call
for literal construction and iterator allocation. A group can contain
iterator acquisition and advancement, rest collection, literal loads,
register moves, allocation, closure creation and data property definitions.
It must contain an allocation or at least eight instructions. Incoming branch
and unwind targets and the start of a generator body start a new group.
Suspension instructions, resumable calls and cached accesses keep their own
sites. This bounds IR growth for large tables of object literals.

The generated code charges the first instruction. The helper publishes each
subsequent PC and charges it before executing that instruction. Exceptions
and budget exhaustion stop the group immediately at the failing PC. On a
successful group containing allocations the VM accounts for all of them at
once. If a GC poll is due, `Scratch.pc` identifies the last instruction in the
group and dispatch resumes at the next instruction after the poll.

## Ordinary calls and recursion

For resumable bodies, the entry switch accepts PC zero, the instruction after
a call or an allocating group, [suspension targets](#suspension-and-resumption)
and [unwind targets](#exception-handling). Other entry PCs fault. The VM uses the original receiver for `CallMethod`, including inherited methods.
Generated code charges the call once. For an eligible hot `Call`,
`CallMethod` or `New`, a JIT helper can complete an optimized callee while
the caller remains on the native stack. The caller continues at the next
PC or polls after publishing the result. Calls that need dispatch return
status `5` with the call site in `Scratch.pc`.
The [adapter](../crates/js-vm/src/interp/native.rs) saves the next PC and
selected code on the caller frame. The native scope ends before resolving
the callee. A single iterative loop can then run the callee's native entry
and resume the caller, without another visit to the general dispatcher.
Each segment enters through the [host ABI](#entry-and-callback-contract).

### Call-site caches

For fixed-argument `Call` and `CallMethod`, the [fast path](../crates/js-vm/src/interp/native/direct.rs)
checks the current callable, realm, code and module instance. A
[site](../crates/js-vm/src/call_ic.rs) belongs to a caller body and bytecode
PC. It holds at most four distinct compiled bodies. A fifth body uses
[ordinary dispatch](../crates/js-vm/src/interp/call.rs) and leaves those
four available. Cold JIT targets go through tier selection, so the compilation
threshold and the first native entry have their usual meaning.

- A hit identifies code by `CodeId` and function index. The VM reads the
  current closure, captures, method receiver and home object for this call.
  A property read can still change the target or throw before this step.
- A cache entry contains a slot and preparation flags. It retains no JS
  values or machine code pointers. The JIT takes an owning reference for
  immediate execution. Between-run compaction clears slot mappings and keeps
  counters for surviving code. AOT slots live in the current linked table.
- For simple parameters the VM can copy the values from the caller's
  registers straight into locals. An optimized [forwarding wrapper](jit-hot-paths.md)
  can pass a borrowed slice to an already compiled method. Other uses of
  rest, forwarded arguments and an `arguments` object keep the full
  argument vector. An initialized inline
  `this` binding can satisfy the existing `LdaThis` request directly.
- Bound functions, proxies, builtins, generators, async
  functions, spread and direct eval use general dispatch. The same applies
  across modules or realms, to sloppy receiver boxing and to methods on
  function objects, which may need static initializer setup. The
  [constructor path](jit-values.md#native-calls) checks the current
  prototype separately and falls back to VM construction on a miss.

Ordinary calls retain full VM frames for roots, stack traces and unwinding.
A recursive call does not nest a machine stack frame. Return writes the
destination register before resumption. An internal transfer consumes the
usual dispatch polling tick. The loop stops at a GC boundary, a suspension,
an exception, or the frame that entered this step. A reentrant host callback
can therefore drive its own JS work without resuming an outer caller.

### Native method calls

In JIT mode a receiver load can be followed by one field read and a
method lookup. The emitter combines these operations with a zero-argument
call or one local argument. The helper reads the argument after the method
lookup and charges every bytecode separately. A cold call or a failed
target check hands the populated registers and call PC to dispatch.
[The function compiler](jit-object-access.md) can also branch between
two inlined targets and merge their returns. A third target takes the
original entry.

### Compact numeric frames

At a conditional call with two eligible numeric bodies, the JIT loads
the arguments once and uses one `InlinePair` request. Each arm packs the
function index in 24 bits and the bytecode cost in eight bits. The VM
checks the actual target after argument evaluation. The reply selects the
arm and indicates whether a collection poll is due. Publish the result and
resume PC before polling. Unsupported targets or arguments use the original
call. This optimization leaves the four-entry call cache unchanged.

The JIT can also combine a local binding write with two reads when the
first read reloads the binding. A bitwise AND, OR or XOR followed by a
branch preserves its integer result. Only ordered comparisons qualify as
counted loop bounds. Fresh per-iteration bindings retain their own cells
when captured.

On installation the cache checks for a straight-line prefix ending in
`Return` within eight instructions. The limit is four parameters and
eight registers. Every input must be a numeric literal, a parameter or a
register already proven numeric. Only moves, numeric conversions and simple
arithmetic are allowed. There are no nested calls, handlers, object access
or writes to bindings. The check also excludes functions that need argument
storage, a function name binding or an eval environment.

On every invocation the VM checks exact arity, Number arguments, depth,
polling distance and enough remaining steps for the entire prefix. The
callee then uses the same compiled body with initialized local register
storage and borrows the rooted caller arguments. A failed guard uses a full
frame so a conversion can invoke JS and a short budget reports the exact
failing instruction. Both entries charge the same bytecode steps.

### Call-site counters

`JitStats.call_ic` and `AotStats.call_ic` attribute activity to the caller.
The callee counts physical entries and inlined activations separately.

| Rust field | CLI and host field | Meaning |
| --- | --- | --- |
| `hits` | `call_ic_hits` | An installed target ran directly or inline |
| `misses` | `call_ic_misses` | An eligible probe had no match, including cold and fifth targets |
| `fills` | `call_ic_fills` | A miss installed a compiled target and ran it immediately |
| `leaf_calls` | `leaf_calls` | A direct transfer completed with a compact numeric frame |

Hits plus fills count successful probes. A [JIT loop region](jit-regions.md)
can cover many inlined activations with one probe. Use the callee's
`native_entries` for physical entries and `inlined_calls` for logical calls
served by inlining. The miss count includes fills.
Calls excluded before probing, including calls at a polling boundary,
contribute no probe. See the [regression tests](../crates/js-engine/tests/call_sites.rs)
and [measurements](loop-optimizations.md).

### Loop optimizations

The [shared matchers](../crates/js-bytecode/src/fusion.rs) describe short
instruction sequences. The interpreter can combine adjacent local reads,
comparisons, updates and additions while retaining each original entry PC.
It checks the budget and polling distance before combining instructions.
Both native backends can complete common frame operations through the
host's binding API without reentering the dispatcher. JIT code can combine
a load of a local, captured value or `this` with a named property read
using `LoadNamed`. The helper charges both PCs separately and records the
property PC before any getter can run.

The JIT also recognizes [guarded loops](jit-regions.md) with a straight-line
numeric body. `JitStats.region_entries` counts successful admissions and
`region_iterations` counts the trips completed inside them. The CLI reports
both with `--jit-stats`. Each region checks its inputs at the header, executes
a Cranelift loop without host calls, commits its two destinations and resumes
at the header. Property cache counters cover only actual probes. Linked
objects can also carry precompiled [numeric loop bodies](aot.md#runtime-contract).
For current measurements across all three modes, see [M37](execution-performance.md).

Native lowering also identifies ranges covered by backward branches.
Within those ranges, checked i32 addition and subtraction can use the
original Number path on overflow. Multiplication retains floating-point
semantics for signed zero.

The `LoopStep` request can combine an integer local update, back edge
and next comparison into one callback. It requires eight remaining steps
after the first load. It leaves counted reductions on their own path.
`IndexedAdd` combines an integer local, constant mask and bitwise AND,
OR or XOR with a guarded dense load, addition and store. It requires five
additional steps. Both requests validate live operands before committing
any state. See [M29 profiles](performance-regressions.md).

At the back edge of a [counted reduction](../crates/js-codegen/src/lower/emit/optimize.rs),
the first iteration has already run. The [VM](../crates/js-vm/src/interp/native/loops.rs)
checks live bindings, direction, the exclusive i32 stop and enough steps for
every remaining iteration plus the exit test. The basic reduction costs
13 instructions per trip. The 15-instruction form can compute an invariant
numeric operand once and leave the last trip to ordinary code to restore
its temporary register. The generated loop carries an i32 index and f64 accumulator
in SSA and performs the original operations in order. It commits both
locals once and continues at the four-instruction test.

The [inliner](../crates/js-codegen/src/lower/emit/inline.rs) looks back up to
16 instructions for a function load or a declared global at a fixed `Call`.
It also follows a local assignment and recognizes two loads joined by a
conditional expression. It checks up to 32 candidates and emits at most
eight bodies per caller, counting each conditional arm separately.
The same numeric proof used by compact frames supplies the arithmetic prefix.
After argument evaluation the runtime checks the live callable against the
installed target, including realm and module identity. An accepted call
charges the callee steps and both polling ticks. The caller executes the
arithmetic directly and stores the result. A refused guard leaves ordinary
call dispatch available at the same PC without repeating argument effects.

`JitStats.optimizations` and `AotStats.optimizations` count successful work.

| Field | Counted event |
| --- | --- |
| `inlined_calls` | Callee activation completed inside the caller |
| `loop_iterations` | Trip through the scalar reduction |
| `integer_branches` | Fused local reads, integer comparison and conditional branch |
| `field_updates` | Checked writable own field update, including trips committed together by the JIT |
| `element_adds` | Warm dense integer load followed by checked addition and local store |
| `field_adds` | Warm own data field followed by checked addition and local store |
| `elided_allocations` | Immediate literal projections completed without allocating a container |

The last six counters belong to the function containing the sequence.
Property cache totals still include the individual fused accesses.

## Classes and construction

For a spread call, iterator bytecode collects the arguments before dispatch.
A method keeps the receiver used during property lookup. `new` and `super()`
use the same [constructor preparation](../crates/js-vm/src/interp/object_ops.rs)
as `Reflect.construct`. It resolves bound targets, Proxy traps and builtins.
A derived constructor forwards `new.target` and leaves allocation to the base.
This avoids a second observable read of `newTarget.prototype`.

The VM pushes a base constructor frame and runs its field initializer before
the first constructor instruction. The initializer has a separate frame and
its return value is ignored. When the base returns successfully from a
`super()` call, the VM binds the resulting object to the derived `this` cell
and runs derived initializers. A repeated call can run the base again but
fails at the second binding. If the base throws, the VM drops the pending
binding action with that frame. A catch can retry `super()` safely.

Each class evaluation creates fresh private identities. The VM resolves
a private name against the method's captured environment and checks the
receiver at execution time. Borrowing a method leaves its private identities
and home object intact. Computed field keys are evaluated at class definition
and shared by that class's initializers. Public own data properties on
ordinary instances can use the [property IC](#property-inline-caches).
Private access and inherited accessors use the VM helpers.

## Closures

[`LdaFunction`](../crates/js-vm/src/interp/class_ops.rs) resolves each capture
in the active frame. A local slot is promoted to a shared
[binding cell](../crates/js-runtime/src/value/binding.rs) on first capture.
A transitive capture inherits the parent's existing cell. Closures created
on different calls share machine code and have separate environments.
Siblings can share a variable. `RenewLocal` gives each loop iteration fresh
bindings and arrows retain the lexical `this` binding.

The VM enforces temporal dead zones, initialization and immutable writes.
[The frame scanner](../crates/js-vm/src/interp/mod.rs) traces local and
captured cells as well as saved completions. The runtime also traces the
cells retained by reachable functions. An escaped closure can run in a
later script in the same engine, including after a linked invocation ends.

## Exception handling

The [compiler](../crates/js-bytecode/src/compiler/stmt.rs) emits `TryBegin`
with a handler table index. A handler records the catch PC, thrown-value
register and optional finally PC. `TryEnd` removes it on normal exit.
The entry switch includes all catch and finally PCs, destinations of
`AbruptJump`, and the instruction after each `FinallyEnd`. Duplicate targets
share a block. A continuation keeps the invocation's existing entry count.

- An explicit throw, a failing VM helper or a callee can transfer control to
  [the same unwinder](../crates/js-vm/src/interp/dispatch.rs). It pops frames
  until it finds a handler. A catch receives the thrown value and retains
  its finally obligation. Faults and exhausted step budgets bypass catches.
- On return, the VM skips catch-only handlers and enters each enclosing
  finally in turn. A break or continue carries a destination and the number
  of protected regions it must leave.
- `FinallyBegin` saves the incoming completion on the handler stack. Each
  nested finalizer has its own record. Normal exit restores that record
  with `TryEnd`, then `FinallyEnd` continues the saved return, throw or jump.
  An abrupt exit drops the record it crosses. A resumed throw recovers the
  original PC and previously unwound frames. A replacement throw starts
  its own trace.
- The same handler stack moves with a suspended generator in all three modes.
  Generated code yields to the dispatcher before changing frames. JavaScript
  exceptions never unwind the native C calling convention.

## Suspension and resumption

The VM owns every live register, lexical cell, iterator record and handler.
The native entry switch accepts the generator body entry after synchronous
parameter initialization and the continuation PCs below. A suspended frame
holds no machine stack or executable address. The dispatcher charges the
suspending instruction once and leaves native code before any frame moves.

| Operation | Continuation |
| --- | --- |
| `Yield` | Resume after the yield. Write the next input to the yield destination, or route an injected throw or return through saved handlers. |
| `YieldStar` | Re-enter the same PC while delegating. Use the existing iterator and any settled delegate result. Advance only when delegation completes. |
| `Await` | A Promise job delivers the settled value to the destination or routes the rejection to the unwinder. |
| `AsyncGeneratorAwaitReturn` | Await the return expression before completing the active async-generator request. |
| `AsyncIterClose` | Await an iterator's return result when present. Keep an original body throw if close also fails. Continue after the close. |

[Generator state](../crates/js-vm/src/interp/generator.rs) moves between
the generator object and a VM frame. The VM runs default and destructuring
parameter code at the call site. Only the first body activation selects
a tier. Resuming a cold generator stays cold even if another instance
compiles the function. A native resumption resolves the saved code identity
and function index against the live JIT cache or linked table. A later
script can resume an escaped AOT generator in the interpreter.

For [async functions](../crates/js-vm/src/interp/async_iter.rs), the
[Promise reaction](../crates/js-runtime/src/object/promise.rs) owns a
single-use continuation. The GC visits its frame while the Promise is
pending and while the reaction is queued. Independent `Engine::run` calls
can settle pending Promises in any order. Async generators keep the
active request separate from queued requests. Fulfilment of a yielded
value completes that request and leaves the body suspended until the next
request. Module evaluation and top-level await use the module driver.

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
  Before first entry, install a fresh frame in the active realm. Use the
  existing `build_locals` with JS arguments and initialize registers to
  `undefined`. Perform script declaration instantiation before entering a
  global body. On resumption use the verified PC and saved VM frame.
  The host manages handlers, constructor frames and active capture cells.
- `host` owns access to the VM and module graph. The generated code
  receives a helper pointer and [temporary register access](#native-register-access)
  through `Scratch`. Shared cells and heap objects remain opaque.
- Runtime v8 retains the v7 layout and uses a C-layout `Scratch` containing `remaining: u64`,
  `numeric_slow_paths: u64`, `pc: u32`, `predicate: u32`, `result: u32`,
  `register_count: u32`, `registers: *mut Value`, `inputs: LoopInputs`,
  then six u64 counters in order `loop_iterations`, `integer_branches`,
  `field_updates`, `element_adds`, `field_adds` and `elided_allocations`. The C-layout `LoopInputs` contains
  `start: i32`, `stop: i32`, `accumulator: f64` and `operand: f64`. The
  JIT host appends space for 16 scalar inputs. A successful `BeginRegion`
  initializes that space before any generated load. Linked v8 objects use
  only the original prefix and emit neither JIT region request. The
  result stays in register `result`. `UINT32_MAX` selects the implicit
  `undefined` result.
- Linked v9 and v10 also share the scalar snapshot. The v10 host appends
  a local slot pointer and count after the call-site hint and method-call
  counter. Generated code guards the slot index, representation and binding
  state before copying a value. A compact activation may expose no locals.
  The host refreshes both register and local views on helper return and
  clears them when the entry exits. See [the ABI](../crates/js-codegen/src/abi.rs)
  and [the object format](aot.md#runtime-contract).
- Status `0` succeeds, `1` propagates a rooted JS throw, `2` reports a fault
  and `3` stops on budget exhaustion. Status `4` declines a guarded
  optimization before effects. Status `5` requests a call. Status `6` returns to the outer
  dispatcher for a GC poll after a completed literal group. Status `7`
  asks the VM to route a charged `FinallyEnd` or `AbruptJump`. Status `8`
  requests a potentially suspending instruction in the VM dispatcher.
  Status `9` returns a JIT frame to the interpreter at the current PC
  before the numeric operation has had any effects.
  Rust helper panics are caught at the C boundary in unwind
  builds. The host retains the original exception and uses `pc + 1` for the
  interpreter's stack convention. The caller routes the outcome before
  polling the GC. A failure after an observable effect never restarts the
  function. A refused compact numeric frame can retry with the original
  arguments and budget because it can have no observable effects.
- Native instructions publish their PC and charge the shared budget before
  effects. A proven sequence may charge multiple steps together when it
  can complete. A short budget retains individual PC checks. For VM operations,
  `step` charges the current instruction, so the adapter credits that step
  before entry and synchronizes the remaining count after reentry. JIT and
  linked AOT check the same budget at each interpreted or native instruction, including
  nested calls. Interpreter-only runs retain sampled checks.
- [NativeScope](../crates/js-runtime/src/gc/heap.rs) defers collection while
  native frames or callbacks are active. All JS values stay in VM frames,
  binding cells or host-owned pending results. The existing VM root scan
  covers registers, locals and completion records. Helpers can reenter JS.
  They reacquire the top frame after a callback and check depth and next PC.
  Ordinary calls expose rooted, suspended callers to the usual GC polls.
  Pure native returns advance the normal countdown. Returns after VM work
  request a poll at the next outer dispatch boundary.
  In the outermost dispatch, object, array and closure allocation advances the GC
  countdown. The result is rooted in a register before the generated code
  yields. After a poll the caller resumes at the following PC. Other native
  loops can still defer collection until a call, return or budget exit.

The [ABI tests](../crates/js-vm/src/interp/native/tests.rs) run the same JIT
compiler directly with a prepared frame to check individual helper calls and
the exact PC at throws and budget exits.

## Dynamic scope, resources and modules

A direct eval carries a verified snapshot of the visible bindings at its
call PC. The dispatcher checks the callee identity, then handles both fixed
and spread arguments through the same path as the interpreter. Dynamically
compiled code has its own identity. An AOT caller can evaluate new source
in the VM. The `with` helpers consult the active object environment on
each lookup, including receiver and `Symbol.unscopables` checks.

`DisposeResources` exits the native frame with status 8. A pending async
disposer can resume the same PC multiple times. The frame owns the remaining
stack of resources and the pending completion. On completion the dispatcher
continues at the next PC or propagates the exception. The same mechanism
handles exits through a return, a loop transfer or generator close.

The [module driver](module-runtime.md) links bindings, schedules top-level
await and resolves import requests. Generated code runs the body of each
module and its functions. The [linked host](aot.md) uses the packaged
dependency graph. See [benchmarks](performance.md) for measured costs.
