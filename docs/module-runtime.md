# Module Runtime

The interpreter, JIT and linked AOT host share module linking and evaluation.
Use `justscript run --module path/to/entry.mjs` to select the module grammar.

## Boundaries

| Backend | Static modules | Dynamic `import()` in a classic script |
| --- | --- | --- |
| Interpreter | `Engine::run_module` resolves and evaluates the graph with a host loader. | Supply a loader to `run_script_with_loader` or `execute_script_with_loader`. |
| JIT | Each module body enters compiled code. Functions use the normal heat threshold. | The compiled caller delegates loading and Promise jobs to the VM. |
| AOT | Use `compile_module_aot` and link the resulting object. | The opcode is supported. A standalone script object has no external loader. |

AOT mode on the value-returning engine APIs still reports a module error.
Compilation and linked execution are separate operations. A package records
resolved edges and source text for static and discoverable dynamic JavaScript
dependencies. The embedded loader has no filesystem access. On invocation it
reconstructs module metadata by parsing the embedded sources and reuses the
verified bytecode and native entry table. JSON and text modules are outside
the package format.

The [mode tests](../crates/js-engine/tests/modes.rs) cover host APIs and
cross-file exceptions. The [link test](../scripts/test-aot.sh) removes the
sources and checks live bindings, a cycle, dynamic imports, import metadata,
top-level await and native invocation counts.

The implementation follows the same compile-time/runtime separation used by
the bytecode architecture:

```text
ModuleLoader resolve/load
  -> SourceMap + parse Module goal
  -> CompiledModule { Program, BytecodeModule }
  -> ModuleGraph / RuntimeModule
  -> link + instantiate shared binding cells
  -> dependency-ordered bytecode evaluation
```

`ModuleLoader` is the host boundary. `MemoryModuleLoader` provides deterministic
embedding/tests; `FileModuleLoader` canonicalizes filesystem paths before the
graph cache sees them. The engine never concatenates sources and never asks the
VM to resolve paths.

Each runtime module moves through `Unlinked`, `Linking`, `Linked`, `Evaluating`,
`EvaluatingAsync`, `Evaluated`, or `Errored`. Direct binding cells retain TDZ
and mutability state; import cells are immutable indirect references. This
keeps exporter updates live without allowing assignment through an import.

VM functions carry both a function-table index and a bytecode-module index.
This is required when an imported function is called by another module: its
constants, nested functions, source map and closure descriptors all belong to
the defining bytecode module.

## Implemented

- graph resolve/load/cache with canonical filesystem identities;
- module-goal parse, Early Errors and bytecode compilation;
- named/default imports and local exports;
- named re-exports and star resolution for named imports;
- shared live binding cells, lexical TDZ and immutable import/const writes;
- cyclic graph linking and synchronous dependency evaluation;
- module-instantiation-time function initialization;
- sorted Module Namespace Exotic Objects with live export cells, null
  prototype behavior at the object boundary, and rejected writes/deletes;
- cross-module function calls, closures and per-frame source rendering;
- structured resolve, load, link and unsupported-feature errors,
- Test262 module entries, relative `_FIXTURE.js` loading, resolution-negative
  classification, isolated realms and async `$DONE` observation;
- FIFO Promise reaction jobs, `Promise.resolve/reject`, constructor,
  `then`/`catch`, async function promises and the `Await` bytecode opcode;
- top-level await for synchronously drainable Promise graphs;
- `import defer` namespace triggers that skip eager dependency evaluation and
  evaluate the deferred graph on the first observable namespace operation,
- dynamic `import()`, including deferred imports and source-phase errors,
- typed module identities and JSON or text modules with a host loader.

## Next

- true suspended async module execution for Promises that remain pending after
  the current job queue, including spec DFS async-parent ordering;
- thenable assimilation, Promise combinators and unhandled rejection tracking;
- package support for synthetic JSON and text modules and optional external
  resolution of computed requests from a linked host,
- the remaining namespace internal methods (`[[DefineOwnProperty]]`, symbol
  keys and complete descriptors) once the common object descriptor layer is
  implemented;
- full `$262` host API, additional harness includes, agents and detach support.

The current event loop is deliberately single-threaded and synchronously
driven. A top-level await whose Promise is still pending after the available
FIFO jobs produces a pending-module error. Deferred namespace
evaluation uses the same interpreter and instantiated cells, but async
deferred dependencies still need the full suspended-module DFS algorithm.
