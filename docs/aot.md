# Linking a JustScript AOT object

AOT compiles a classic script or JavaScript module graph into a relocatable native object. The Rust
host supplies an engine, a realm and the runtime helpers. Compilation does
not install bindings, execute JS or require a running JIT.

## Build and run

Use the repository's Rust toolchain, Bash and the native linker for the host.
The example below was tested on x86-64 Linux. Run from the workspace root.

```bash
cargo build --locked -p js-cli --features aot
printf 'function add(a,b){return a+b} add(40,2);\n' > target/answer.js
target/debug/justscript --mode aot run target/answer.js -o target/answer.o
scripts/link-aot.sh target/answer.o target/answer
target/answer --stats
```

The last command prints `Integer(42)` and reports `aot native entries: [1, 1]`
on stderr. The executable can run after the
original script and object have been removed. For an inline script, use
`target/debug/justscript --mode aot eval '40 + 2' -o target/answer.o`.

- `-o` or `--output` is required. The compiler prints the target triple, file
  path and byte count on stderr. It writes a temporary file in the output
  directory and renames it on success. The directory must exist. The CLI
  refuses to replace the input script, a resolved dependency, symbolic links or special files.
- `--target` accepts a full triple and defaults to the host. Only 64-bit
  targets enabled in the Cranelift build with compatible object relocations
  are available. The link script always builds for the host. Cross-linking
  requires a matching Rust target, runtime and linker.
- The compiler checks the [supported opcodes](cranelift.md#opcode-coverage)
  in the script and every function. Ordinary declarations, function values,
  default arguments, calls and recursion work within that subset. Object
  and array literals, ordinary method calls, getters, setters, property
  loads, stores and deletion use the shared runtime. Closures, throws,
  `try`/`catch`/`finally`, `new`, `instanceof`, spread calls and
  [classes](cranelift.md#classes-and-construction) are supported. Constructors,
  initializers and methods each use their own linked body. Iteration includes
  `for...of`, `for await...of`, array destructuring, `yield`, `yield*`,
  async functions and async generators. Direct eval, tagged templates,
  RegExp literals, explicit resource management and module requests use
  shared VM operations. Newly evaluated strings run as separate code.
  A single unsupported opcode rejects the object even on an unreachable
  path. The AOT compiler has no REPL or per-body interpreter fallback.
- The host accepts `--max-steps N` for the entire invocation. To check the
  recursive `fib(30)` example in an optimized host, run
  `scripts/test-modes.py --fib30` from the workspace root.
- **An object contains the input name and complete source text** in its
  read-only data for diagnostics. Treat the object and linked executable as
  containing the original script.

## Rust API

Enable the `aot` feature on `js-engine`. Use the compilation API regardless
of the engine's execution mode.

```rust
use js_engine::{Engine, EngineError};

fn build() -> Result<Vec<u8>, EngineError> {
    let engine = Engine::default_interpreter();
    engine.compile_aot("answer.js", "40 + 2;")
}
```

For an existing `CompiledModule`, call `engine.emit_object(&compiled)`.
Set `EngineConfig::target_triple` to override the default returned by
`engine.aot_target()`. Front-end errors produce `EngineError::Compile`.
Invalid targets, unsupported operations and code generation errors produce
`EngineError::Fault`. The value-returning `Engine::run` and `Engine::execute`
report a fault if configured with `ExecutionMode::Aot`.

The [example host](../crates/js-engine/examples/aot_host.rs) declares
`justscript_entry` as an external C function. Use
`unsafe { engine.run_linked(justscript_entry) }` to obtain the result.
Use `run_linked_with_stats` to obtain the result and a vector of invocation
counts, including on failure. The example calls `run_linked_profiled` to get
`AotStats.entries`, `AotStats.property_ic`, `AotStats.call_ic` and
`AotStats.optimizations`. Index zero is the script or root
module body. Each module contributes one contiguous range of function slots. A resumed caller keeps its
original count. With `--stats`, the host prints
[property counters](cranelift.md#property-inline-caches) and
[call-site counters](cranelift.md#call-site-counters) for the functions
that performed those probes. Both caches live for one invocation.
The [optimization counters](cranelift.md#loop-optimizations) include
`inlined_calls` on the callee. Add those calls to its physical entry count
to count compiled activations.
A compiled caller can select a same-module entry from the linked table
on the first call. The runtime owns these caches. The [link script](../scripts/link-aot.sh)
passes one object to the Rust linker with `-C link-arg`. Each object exports
the same entry name, so link only one per executable. Link trusted native
code built for the host by the same JustScript revision. The version check
on script metadata cannot establish the safety of native code.

## Module packages

Use `Engine::compile_module_aot(entry, loader)` or
`justscript --mode aot run --module main.mjs -o main.o`. Each module
contributes its top-level body followed by its own functions. The object
stores canonical keys and resolved specifiers. For example, two imports of
one file share one live set of bindings. AOT supports JavaScript sources
and the dependencies discovered by the loader, including literal dynamic
imports. Computed requests are restricted to packaged modules. The linked
host reparses embedded sources for module declarations and uses the saved
bytecode for execution. A missing module cannot be fetched from disk.

`emit_object` on a single compiled module does not collect dependencies.
Use the loader API for imports. The [integration test](../scripts/test-aot.sh)
deletes all module sources before linking and checks the per-body counters.

### Cross-module inlining

For a direct named import of a function declaration in the same bundle,
the compiler can inline a short numeric function at a fixed call site in
a loop. It checks the actual callable after argument evaluation. Changing
a live export, replacing the callable with a wrapper or reaching a poll can
send the call through normal dispatch. The [link test](../scripts/test-aot.sh)
switches the target during the loop and runs the object after removing the
sources. See [adaptive execution](adaptive-execution.md).

## Runtime contract

**Use a current host for new objects.** Version 10 appends temporary access
to frame-local slots to [`Scratch`](cranelift.md#entry-and-callback-contract).
Version 9 introduced a table of precompiled loop bodies. Version 8 added
requests for a loop update with its next test and for an indexed addition.
The exported `justscript_entry` signature is unchanged. The host retains
runtime imports v7 through v9 and accepts bytecode images 20 through 22.
New objects reference v10 and use image version 22. A host without v10
will reject the import at link time. Recompile M19 and older objects.

On ELF, inspect the architecture, symbol bindings and relocations with
`readelf -h -sW -rW target/answer.o`.

| Symbol | Linkage | Purpose |
| --- | --- | --- |
| `justscript_entry` | Export | Accepts an opaque invocation pointer from `Engine::run_linked`. Returns 0 on success and 1 on error. |
| `justscript_runtime_v10` | Import | Resolved by [js-engine](../crates/js-engine/src/aot.rs). Receives the invocation, metadata pointer, byte length, entry table and count, then loop table and count. |
| `justscript_loops` | Local | Links a function slot and bytecode header to each precompiled loop entry. |
| `justscript_loop_S_H` | Local | Native loop body for slot S and header H, when a guarded plan is available. |
| `justscript_body` | Local | The entry body using the [shared VM ABI](cranelift.md#entry-and-callback-contract). |
| `justscript_body_N` | Local | Native code for table slot N, starting at 1. |
| `justscript_entries` | Local | Aligned array of linker-resolved body addresses in bytecode order. |
| `justscript_script` | Local | [Versioned data](../crates/js-codegen/src/aot/image.rs) with source, constants, declarations, parameter and local layouts, method, class constructor, generator and async flags, generator body entry, reference slots, capture names and descriptors, handler and jump tables, instructions and spans. |

The runtime restores and verifies the VM tables on each invocation. It
prepares globals and a rooted frame, then selects the script entry. During
[ordinary calls](cranelift.md#ordinary-calls-and-recursion) the VM selects
linked code only for bytecode modules in this invocation. A function installed earlier in
the same realm can run in the interpreter and call a linked function back.
The native table lives only for this invocation. An escaped instance
keeps its methods, private elements and captured variables alive through GC.
Private identities belong to each runtime evaluation of the class.
Functions retained by the realm keep their bytecode for future execution. Each closure holds
its own references to shared binding cells. The object file records only
the indices needed to resolve those cells at run time. A closure used in
a later script uses the engine's normal execution mode. The original linked
entry table can be released at the end of the invocation.
[Suspended generators and async functions](cranelift.md#suspension-and-resumption)
keep their VM state and bytecode. During the linked invocation their
resumptions reuse the existing entry count and property caches. If a later
script resumes one after the table is gone, the VM can continue with the
interpreter. Promise jobs run on the engine's queue.

A classic script executes directly from its image. Module packages reparse
embedded sources for link metadata. Direct eval parses newly supplied
strings in the VM. No JIT is required for linked execution. VM helpers
use the original bytecode PC for individual dynamic operations and source
locations. The host's `EngineConfig::max_steps` controls execution. The
invocation is synchronous. The object must keep its code and data live and
must never retain the invocation pointer. JS values and errors remain in the
Rust host. For example, `1n + 2` compiles successfully and raises a
`TypeError` at invocation.

## Verification

```bash
cargo test --locked -p js-codegen -p js-engine -p js-cli --features aot --test aot
scripts/test-aot.sh
scripts/test-modes.py --fib30
```

The Rust tests inspect symbols and relocations, round-trip VM data, check for
compile-time side effects and exercise failures. The shell test removes each
input script before linking and checks results, exception locations and
budget exhaustion in a callee. The linked comparisons check per-function
entry and cache counts, full exception stacks and effects across all three modes.
