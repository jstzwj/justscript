# Linking a JustScript AOT object

AOT compiles one classic script into a relocatable native object. The Rust
host supplies an engine, a realm and the runtime helpers. Compilation does
not install bindings, execute JS or require a running JIT.

## Build and run

Use the repository's Rust toolchain, Bash and the native linker for the host.
The example below was tested on x86-64 Linux. Run from the workspace root.

```bash
cargo build --locked -p js-cli --features aot
printf '40 + 2;\n' > target/answer.js
target/debug/justscript --mode aot run target/answer.js -o target/answer.o
scripts/link-aot.sh target/answer.o target/answer
target/answer
```

The last command prints `Integer(42)`. The executable can run after the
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
- The compiler accepts the [supported opcodes](cranelift.md#opcode-coverage)
  in a single script body. Numbers, strings, BigInts, branches, loops and
  local or global bindings are covered. ES modules, nested functions,
  function declarations, calls, property access and exception handlers are
  outside this subset. An unsupported opcode fails compilation even on an
  unreachable path. The AOT backend has no REPL or interpreter fallback.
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
`justscript_entry` as an external C function and invokes it through
`unsafe { engine.run_linked(justscript_entry) }`. The [link script](../scripts/link-aot.sh)
passes one object to the Rust linker with `-C link-arg`. Each object exports
the same entry name, so link only one per executable. Link trusted native
code built for the host by the same JustScript revision. The version check
on script metadata cannot establish the safety of native code.

## Runtime contract

On ELF, inspect the architecture, symbol bindings and relocations with
`readelf -h -sW -rW target/answer.o`.

| Symbol | Linkage | Purpose |
| --- | --- | --- |
| `justscript_entry` | Export | Accepts an opaque invocation pointer from `Engine::run_linked`. Returns 0 on success and 1 on error. |
| `justscript_runtime_v1` | Import | Resolved by [js-engine](../crates/js-engine/src/aot.rs). Receives the invocation, a byte pointer, its length and the native body pointer. |
| `justscript_body` | Local | The script's native code using the [shared VM ABI](cranelift.md#entry-and-callback-contract). |
| `justscript_script` | Local | [Versioned data](../crates/js-codegen/src/aot/image.rs) with the script, constants, register and binding layout, instructions and spans. |

The runtime restores and verifies the VM tables on each invocation. It
prepares globals and a rooted frame, then calls the native body directly.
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
```

The Rust tests inspect symbols and relocations, round-trip VM data, check for
compile-time side effects and exercise failures. The shell test removes each
input script before linking and checks results and exception locations.
