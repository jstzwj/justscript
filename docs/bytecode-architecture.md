# Bytecode architecture

The compiler emits register bytecode. The interpreter executes it and provides
the reference semantics for both Cranelift backends. See
[the milestones](../MILESTONES.md) for native compilation work.

## From source to execution

1. [Engine::compile_named](../crates/js-engine/src/engine.rs) registers the
   source, parses a Script or Module, checks early errors and lowers the AST.
2. The [compiler](../crates/js-bytecode/src/compiler/mod.rs) creates a
   [BytecodeModule](../crates/js-bytecode/src/module.rs). It owns shared constants,
   the entry function `main`, nested functions and declaration metadata. Function
   index 0 selects the entry. Nested function indices start at 1.
3. [verify_module](../crates/js-bytecode/src/verify.rs) checks the module and
   every function before VM execution. Invalid bytecode produces an engine fault.
4. The [interpreter](../crates/js-vm/src/interp/dispatch.rs) dispatches
   instructions using the current call frame. Frequently executed instructions
   have a fast path. The same VM handles calls, exceptions, suspension and
   resumption.

## Instruction format

Use the `Instruction` and `Opcode` types exported at the root of `js-bytecode`.
They come from [reg.rs](../crates/js-bytecode/src/reg.rs). The older
`js_bytecode::opcode` module describes the retired stack instruction set.

Each instruction contains an opcode and four `u16` fields named `a`, `b`, `c`
and `d`. The opcode signature assigns each field a role. Unused fields must
be zero. The following examples use `r` for the current frame's registers.

| Instruction | Operation |
| --- | --- |
| `LdaConst a b` | Copy constant `b` to `r[a]`. |
| `Add a b c` | Apply JavaScript addition to `r[b]` and `r[c]` and write `r[a]`. |
| `GetNamedProp a b c` | Read the property named by constant `c` from `r[b]` into `r[a]`. |
| `JumpIfNullish a b` | Jump to instruction index `a` if `r[b]` is null or undefined. The register retains its value. |
| `Call a b c` | Call the function in `r[b]` with the next `c` registers as arguments. Write the return value to `r[a]`. |
| `New a b c` | Construct the function in `r[b]` with the next `c` arguments and write the result to `r[a]`. |
| `CallSuper a b c` | Construct `r[b+1]` with new target `r[b]`. Forward all incoming arguments for `c = 65535`, otherwise take `c` arguments from `r[b+2]` onward. |
| `IterValue a b c` | Read the value of iterator result `r[c]` into `r[a]`. The iterator record in `r[b]` tracks abrupt completion. |

The register verifier checks operand roles, table indices, branch targets,
argument ranges and register bounds. Its control-flow analysis checks that
each read has a definition on every incoming path. The module verifier also
checks handler entries, abrupt jump destinations, direct-eval metadata
and source-map lengths. At each closure creation site the verifier checks
the child's capture indices against the parent's local and upvalue tables.
These checks protect assumptions made by the interpreter's fast paths.

`BYTECODE_FORMAT_VERSION` tracks the in-memory format. Version 20 adds
`FinallyBegin` for nested finalizers. There is no stable
on-disk bytecode format.

## Frames and lifetime

A function's `register_count` determines the size of its
[call frame](../crates/js-vm/src/frame.rs) register file. Slots start as
`undefined`. The compiler reuses registers for temporary values, arguments
and resume results. Locals and captured binding cells preserve lexical
identity separately. A callee's `ret_dst` identifies the caller's return slot.

Each instruction has a parallel source span. Frames retain their defining
source, including across module calls. A future [source map migration](multi-module-source-map.md)
will combine source identity with file-local spans.

The engine shares a [persistent bytecode store](../crates/js-vm/src/persistent.rs)
and realm between runs. This lets a function declared in one REPL entry run
in a later entry. `CodeId` identifies retained bytecode within the engine.
`ModuleInstanceId` distinguishes module instances and `RealmId` distinguishes
realms. The [module loader](module-runtime.md) links live import and export
cells before evaluation. Live functions and generators retain the code
registration through an ownership marker. [Between-run maintenance](memory.md)
can remove entries after their final owner has been collected.

## Native backend contract

[JIT and AOT share one IR translator](cranelift.md). It verifies the entire
module, checks the selected function for unsupported opcodes and verifies
the generated Cranelift function for the target ISA. Numeric fast paths
[access primitive fields](cranelift.md#native-register-access) directly
in the VM register file. Each callback refreshes the register address. For dynamic
operands the [VM adapter](../crates/js-vm/src/interp/native.rs) executes a
single instruction with the original register file and binding cells.

The [JIT cache](../crates/js-vm/src/jit.rs) uses the same `CodeId` and
function index as the active frame. [VM dispatch](../crates/js-vm/src/interp/dispatch.rs)
makes one decision per script or function activation. For generators the
first body activation follows the synchronous parameter prologue. The
native path shares the interpreter's local cells, registers, return routing,
exception stack and budget. Cold functions keep executing in the VM.
The [engine tests](../crates/js-engine/tests/jit.rs) assert native entries,
operation slow paths and whole-function fallback counts independently.

Property loads and stores in compiled functions first probe a bounded
[inline cache](cranelift.md#property-inline-caches) at the original PC.
Objects must match an own slot and the current shape. Arrays must have a
live dense element. Generic VM operations handle misses and coercion.
Allocations can yield for a GC poll after writing the new value to the VM.

For `Call`, `CallMethod`, `New`, `CallSuper` and their argument-list
forms, generated code returns the call PC to the VM. Dispatch stages the
arguments and routes the result to the destination register. A forwarding
`CallSuper` uses the frame's arguments and still reads two registers for
`new.target` and the superclass. Verification checks both slots on every path.

[Class construction](cranelift.md#classes-and-construction) uses the VM
frame stack for ordinary constructors, base calls and field initializers.
On successful return, the callee's `ReturnAction` selects value delivery,
binding the derived receiver or discarding an initializer result.
Exception unwinding discards that action with the frame.

Each [closure](cranelift.md#closures) retains the cells it captures after
the defining frame returns. [Exception handling](cranelift.md#exception-handling)
uses the same frame stack in all three modes. A finalizer temporarily owns
the saved completion, source position and pending trace. Active frames and
suspended generators both trace the saved completion during collection.

The [suspension contract](cranelift.md#suspension-and-resumption) covers
generators, async functions and async iteration. The verifier checks
function kind, generator body entry and legal suspension sites. The saved
PC normally follows the instruction. Delegated yields can resume at
`YieldStar` itself. The generator or Promise reaction owns the saved state
until resumption, including across scripts in the same engine.

The [AOT compiler](aot.md) bundles a table of native entries with verified
instructions, constants, declarations, function layouts and source locations.
The linked runtime selects entries by the owning bytecode module and local
function index. The image includes template sites, direct-eval environments,
module requests and resolved edges. The verifier checks those tables before
execution. The register model for both iterator close instructions reads
only the iterator record in operand A.
The [Test262 profiles](test262-conformance.md) exercise the interpreter and JIT.
The [linked tests](../scripts/test-modes.py) compare the three backends on
classic scripts. The [link test](../scripts/test-aot.sh) also compares a module graph.
