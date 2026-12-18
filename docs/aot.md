# Linking a JustScript AOT object

AOT compiles one classic script into a relocatable native object. The Rust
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
  refuses to replace the input script, symbolic links or special files.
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
  RegExp literals and ES modules remain outside the subset.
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
`AotStats.entries` and `AotStats.property_ic`. Index zero is the script and
subsequent indices match bytecode functions. A resumed caller keeps its
original count. With `--stats`, the host prints
[property cache counters](cranelift.md#property-inline-caches) for each
function that performed a probe. The caches live for one invocation. The [link script](../scripts/link-aot.sh)
passes one object to the Rust linker with `-C link-arg`. Each object exports
the same entry name, so link only one per executable. Link trusted native
code built for the host by the same JustScript revision. The version check
on script metadata cannot establish the safety of native code.

## Runtime contract

**Recompile objects from earlier milestones.** M10 keeps bytecode format 20
and uses status 5 for calls, construction and `super()`. The image records
`class_constructor` on each body. An absent flag defaults to false for
older images. The verifier checks the constructor flags, private name
constants and the capture indices of private method and accessor templates.
Use the matching runtime.
The import remains `justscript_runtime_v2` and the exported
`justscript_entry` signature is unchanged. A metadata version mismatch
fails before the runtime enters the script.

On ELF, inspect the architecture, symbol bindings and relocations with
`readelf -h -sW -rW target/answer.o`.

| Symbol | Linkage | Purpose |
| --- | --- | --- |
| `justscript_entry` | Export | Accepts an opaque invocation pointer from `Engine::run_linked`. Returns 0 on success and 1 on error. |
| `justscript_runtime_v2` | Import | Resolved by [js-engine](../crates/js-engine/src/aot.rs). Receives the invocation, metadata pointer, byte length, entry table pointer and entry count. |
| `justscript_body` | Local | The script's native code using the [shared VM ABI](cranelift.md#entry-and-callback-contract). |
| `justscript_body_N` | Local | Native code for function index N, starting at 1. |
| `justscript_entries` | Local | Aligned array of linker-resolved body addresses in bytecode order. |
| `justscript_script` | Local | [Versioned data](../crates/js-codegen/src/aot/image.rs) with source, constants, declarations, parameter and local layouts, method, class constructor, generator and async flags, generator body entry, reference slots, capture names and descriptors, handler and jump tables, instructions and spans. |

The runtime restores and verifies the VM tables on each invocation. It
prepares globals and a rooted frame, then selects the script entry. During
[ordinary calls](cranelift.md#ordinary-calls-and-recursion) the VM selects
linked code only for this script's `CodeId`. A function installed earlier in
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

The linked host has no need to parse the source or generate code. VM helpers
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
