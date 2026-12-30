# JustScript

JustScript is a JavaScript engine written in Rust. It compiles source to
register bytecode and runs it in a VM with an optional JIT. You can run a file,
evaluate a string, use a persistent REPL or embed the engine in a Rust application.
The AOT compiler produces native objects that a Rust host can link and call.

| Mode | Current behavior |
| --- | --- |
| `interpret` (default) | Runs verified bytecode in the register VM. |
| `jit` | With the feature enabled, [Cranelift] runs supported scripts and hot functions as native code. Other functions use the interpreter. |
| `aot` | With the feature enabled, [emits a relocatable object](docs/aot.md) for a supported script without running it. |

See [MILESTONES.md](MILESTONES.md) for the implementation plan and
[release checks](docs/release-checks.md) for the verified scope of each backend.

## Quick start

Use Rust via rustup. The repository selects nightly in
[rust-toolchain.toml](rust-toolchain.toml). Run these commands from the workspace root.

```bash
cargo build --locked --workspace
target/debug/justscript info
target/debug/justscript eval '40 + 2'
printf 'const double = x => x * 2; double(21)\n' > target/example.js
target/debug/justscript run target/example.js --mode interpret
```

In interpreter and JIT modes, `eval` and `run` print the script completion value in the engine's debug
format, here `Integer(42)`. By default, files use the classic script grammar even
with an `.mjs` extension. Pass `run --module` to load a module graph.

```bash
echo 'export let n=41; export function inc(){n++}' > target/dep.mjs
echo 'import {inc} from "./dep.mjs"; inc(); (await import("./dep.mjs")).n' > target/main.mjs
target/debug/justscript run --module target/main.mjs
```

This prints `Integer(42)`. The CLI uses the filesystem loader. Hosts can
also use `Engine::run_module` with a [custom loader](docs/module-runtime.md).

## Interactive use

```bash
target/debug/justscript repl
```

The `>` prompt starts an entry. The `...` prompt asks for another line when
the parser needs more input. A complete entry runs as a script in the same
global environment. Send EOF (Ctrl-D on Unix) to exit.

```text
> let n = 40
undefined
> function add(x) {
...   return n + x
... }
undefined
> add(2)
42
> throw 1
Uncaught 1
    at <main> (<repl:4>:1:1)
> add(3)
43
```

Piped input suppresses prompts. Results go to stdout and diagnostics go to
stderr. A syntax error or uncaught exception ends the current entry and the
session continues. EOF with a partial entry prints its diagnostic once.

```bash
printf 'let n = 40\nn + 2\nthrow 1\nn + 3\n' | target/debug/justscript repl
```

The VM checks an instruction budget of 10,000,000 steps per run.
Use `--max-steps N` to change it. In the REPL each entry has its own budget.

## Backend features

### Run the JIT

```bash
cargo build --locked -p js-cli --features jit
target/debug/justscript info
target/debug/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'function add(a,b){return a+b} add("4",2); add(40,2)'
```

This prints `Integer(42)` on stdout. The statistics on stderr show two
native entries for `add`, a single compilation attempt and one numeric
slow path for the string argument. The script itself enters native code once.
Generated code resumes after a call, including when the callee ran in the
interpreter. Repeated calls between compiled functions in the same module
can use a [call-site cache](docs/cranelift.md#ordinary-calls-and-recursion).

JIT and linked AOT share [native register access](docs/cranelift.md#native-register-access).
Numeric operations can read and write VM registers directly. The VM handles a failed numeric guard at its original bytecode location.
Repeated failures at one site can return the current JIT frame to the
interpreter with its remaining step budget.

A [second JIT tier](docs/jit-traces.md) specializes numeric loops with
branches and indexed array accesses. It uses observed input types, carries
values across basic blocks and can resume the interpreter at the first
uncommitted iteration. [Dense numeric loops](docs/jit-arrays.md) can update
a counter in the condition, reuse a compound assignment key and commit
up to two array writes together. Inspect `trace_iterations`, `trace_stores`,
`trace_deopts` and `trace_widenings` with `--jit-stats`.

The [optimizing function compiler](docs/jit-functions.md) also handles
hot functions with branches, object fields and calls. A site with one
or two stable targets can [inline method bodies](docs/jit-object-access.md)
and skip allocating a VM frame. The [optimized calling convention](docs/jit-values.md)
keeps numbers in 64-bit registers. Eligible calls can return to the same
native caller without a trip through the dispatcher. A call site can
[share a guard between two numeric targets](docs/jit-hot-paths.md).
Eligible wrappers such as `return this.f.apply(this, arguments)` can
pass the caller's arguments directly to an optimized method. Inspect
`function_entries`, `function_inlines`, `frame_elisions`, `resident_calls`,
`forwarded_calls` and `shape_hits` with `--jit-stats`.

With `--mode jit`, `run`, `eval` and `repl` try to compile each script entry
immediately. The default call threshold is 16. Eligible long loops can
switch from the interpreter to native code during the first call.
A generator counts once when its body starts on the first `.next()`.
Use `--jit-threshold 1` to compile on the first call. Repeated calls to
the same function share code and counters across REPL submissions. Repeated
scripts with identical names and text can share compiled code while keeping
their own counters and template identities.
Rust hosts can set `EngineConfig::jit_threshold` and read `Engine::jit_stats()`.
The [JIT guide](docs/cranelift.md#jit-execution) explains fallback reasons,
code lifetime and the instruction budget.

The interpreter remains the default. Use `justscript info` to see which
features the binary includes.

### Measure a script

```bash
target/debug/justscript --mode jit --timings eval 'function f(x){return x+2}f(40)'
```

For classic scripts, `--timings` prints engine setup, frontend, JIT compilation
and remaining execution time in nanoseconds on stderr. It leaves the result
on stdout. The [performance guide](docs/performance-regressions.md) explains
how to compare releases, profile CPU hotspots and check for regressions.

### Inspect calls between compiled functions

```bash
target/debug/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'function add(a,b){return a+b}let n=0;for(let i=0;i<21;i++)n=add(n,2);n'
```

This returns `Integer(42)`. The `<main>` line reports `call_ic_hits=19`,
`call_ic_misses=2`, `call_ic_fills=1` and `leaf_calls=1`. The first call
compiles `add`. The second installs the target and uses a compact numeric
frame. The next 19 calls run the addition inline in the caller. The `add`
line reports `calls=21`, `native=2` and `inlined_calls=19`. Linked AOT
hosts expose the same optimization counters through `--stats`.

### Inspect a counted loop

```bash
target/debug/justscript --mode jit --jit-stats eval \
  'function sum(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}sum(400000)'
```

This returns `Number(79999800000.0)`. At the default threshold, `sum` enters native
code once during the loop (`osr_entries=1`). After checking the live locals
and remaining budget, the JIT runs `loop_iterations=397951` with the index
and sum in registers. See [adaptive execution](docs/adaptive-execution.md)
for eligibility, fallbacks and measurements.

### Inspect property caching

```bash
target/debug/justscript --mode jit --jit-stats eval \
  'var o={x:40}; for(let i=0;i<2;i++)o.x=o.x+1; o.x'
```

The result is `Integer(42)`. The loop has one read site and one write site.
Both miss on the first iteration and hit on the second. The final `o.x`
has its own site, so the totals are `ic_load_hits=1`, `ic_store_hits=1`,
`ic_misses=3` and `ic_fills=3`.

JIT and linked AOT use the same [inline caches](docs/cranelift.md#property-inline-caches)
for own data properties, named reads through up to two ordinary prototypes
and dense array elements. A hit still reads the current value. Accessors
and proxies use the VM. Pass `--stats` to a linked host for aggregate counts.
In JIT mode, inspect `prototype_hits`, `method_calls` and
`polymorphic_inlines` with `--jit-stats`.

### Run an escaping closure and an exception handler

```bash
target/debug/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'function make(x){return n=>x+=n} const next=make(39);
   try {throw next(1)} catch(e) {next(2)} finally {next(1)}'
```

The closure keeps `x` alive after `make` returns. The catch computes 42.
The finally advances the cell to 43 and completes normally, so the script
prints `Integer(42)`. The script and `make` each enter machine code once,
and the closure enters three times. See [closures and exception handling](docs/cranelift.md#closures).

### Resume a generator or an async function

```bash
target/debug/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'function* values(){yield 1;yield* [20,21]}
   var sum=0;for(const n of values()) sum+=n;sum'
```

This prints `Integer(42)`. The script and `values` each enter native code
once. Each yield saves the current execution state in the VM. The next
iteration resumes the same invocation.

An async function can wait for a Promise that settles in a later REPL
entry. The engine drains queued jobs after computing each script result.
The following example prints `0`, `0`, then `42`.

```bash
printf '%s\n' \
  'var hits=0,release;async function f(){let x=40;hits=x+await new Promise(r=>release=r)} f();0' \
  'release(2);0' 'hits' | target/debug/justscript --mode jit --jit-threshold 1 repl
```

See [suspension and resumption](docs/cranelift.md#suspension-and-resumption)
for `for await...of`, async generators, exceptions and code lifetime.

### Construct a derived class

```bash
target/debug/justscript --mode jit --jit-threshold 1 --jit-stats eval \
  'class Base { #x; constructor(x){this.#x=x} read(){return this.#x} }
   class Counter extends Base { delta=2; read(){return super.read()+this.delta} }
   new Counter(...[40]).read()'
```

This prints `Integer(42)`. The default derived constructor forwards the
arguments to `Base`. The VM initializes `delta` after the base constructor
returns. Both constructors and the two `read` methods enter native code.
See [classes and construction](docs/cranelift.md#classes-and-construction).

### Compile and link an AOT script

Run these commands from the workspace root on a host with Bash and a native linker.

```bash
cargo build --locked -p js-cli --features aot
printf '40 + 2;\n' > target/answer.js
target/debug/justscript --mode aot run target/answer.js -o target/answer.o
scripts/link-aot.sh target/answer.o target/answer
target/answer
```

The compiler reports the target triple and output path on stderr. Only the
linked [host](crates/js-engine/examples/aot_host.rs) runs the script and prints
`Integer(42)`. The object contains the source text for diagnostics and requires
the matching JustScript runtime. Objects can contain a script or a JavaScript module graph.
All 172 [register opcodes](docs/cranelift.md#opcode-coverage) have lowering
rules. Runtime helpers implement operations such as RegExp literals, tagged
templates, direct eval and resource disposal. New objects require a host with
`justscript_runtime_v10`. The current host also accepts v7, v8 and v9 objects.

To package the module files from the quick start, run

```bash
target/debug/justscript --mode aot run --module target/main.mjs -o target/main.o
scripts/link-aot.sh target/main.o target/module-host
target/module-host --stats
```

The loader bundles JavaScript dependencies it can discover at compile time.
A computed import can only load a module already in the package.
See the [AOT guide](docs/aot.md) for the API and limitations.

### Check recursive calls

```bash
scripts/test-modes.py --fib30
```

This runs the linked comparisons and adds an optimized run of `fib(30)`.
All three modes must return `832040`. With first-call JIT compilation, both
native backends must count one script entry and 2,692,537 calls to `fib`.
The driver allows 100,000,000 steps for the comparison. For a manual run,
pass `--max-steps 100000000` to the CLI or linked host. The default budget
of 10,000,000 is too small for this recursive example.

### Inspect Cranelift IR

Both native features share an IR translator. To inspect a script or one of
its functions without running it, pass the script and an optional function
index. Index 0 selects the script and nested functions start at 1.

```bash
cargo run --locked -p js-codegen --features ir --example ir -- '40 + 2'
cargo run --locked -p js-codegen --features ir --example ir -- 'function add(a,b){return a+b}' 1
```

The [Cranelift guide](docs/cranelift.md) lists supported opcodes, the VM
calling convention and tests that run generated code in isolation.

## Architecture

```text
JavaScript source → tokens → AST and early errors → register bytecode
                                                         ↓
                                                bytecode verifier
                                                ↙               ↘
                        interpreter ↔ runtime and GC      verified Cranelift IR
                                           ↑                     ↓
                                           └──── JIT code or linked AOT code
```

| Crate | Responsibility |
| --- | --- |
| [js-syntax](crates/js-syntax) | Source identities, spans, tokens and AST types. |
| [js-lexer](crates/js-lexer) | ECMAScript tokenizer. |
| [js-diagnostics](crates/js-diagnostics) | Structured diagnostics and source rendering. |
| [js-parser](crates/js-parser) | Parsing, early errors and REPL input completeness. |
| [js-runtime](crates/js-runtime) | Values, objects, shapes, binding cells, realms and garbage collection. |
| [js-bytecode](crates/js-bytecode) | AST compiler, register instruction definitions, verifier and disassembler. |
| [js-vm](crates/js-vm) | Interpreter, call frames, built-ins, regular expressions and Promise jobs. |
| [js-codegen](crates/js-codegen) | Shared Cranelift IR translator, JIT compiler, AOT object writer and native calling convention. |
| [js-engine](crates/js-engine) | Embedding API, execution modes, module loading and linking. |
| [js-cli](crates/js-cli) | `justscript` binary with `run`, `eval`, `repl` and `info`. |
| [js-test262](crates/js-test262) | Test262 front-end and runtime conformance runner. |

The [bytecode architecture](docs/bytecode-architecture.md) describes the
instruction format and the contract shared by execution backends.

### Diagnostics and execution failures

`Engine::run` returns a `Result`. `Engine::execute` exposes the same failures
through `ExecutionOutcome`. The four `EngineError` variants are as follows.

- `Compile` contains parser, early-error or bytecode diagnostics with source locations.
- `Module` covers host resolution, loading, linking and unsupported module operations.
- `Exception` carries an uncaught JavaScript value, throw site and JavaScript call stack.
- `Fault` reports an engine or backend failure with source and stack information when available.

Bytecode maps instruction positions to source spans. Each runtime frame keeps
its defining source. See the [multi-module source map plan](docs/multi-module-source-map.md).

## Tests

```bash
cargo test --locked --workspace
cargo test --locked --workspace --all-features
cargo test --locked -p js-engine --features jit --test jit
scripts/test-aot.sh
scripts/test-modes.py
```

Run `scripts/check-release.py --quick` for the workspace tests, CLI build
matrix, README examples, JIT counters and linked three-mode comparisons.
The checks use Python 3, Bash, Git and the host Rust linker.

For the M37 checks, use a clean checkout of the
[upstream fixes revision](scripts/test262-fixes-revision.txt) at
`test262/test262`. The [original pin](test262-revision.txt) is still
accepted for historical comparisons.

```bash
scripts/test262-matrix.sh language-front-end
scripts/check-release.py --aot-test262
```

The [Test262 matrix](docs/test262-conformance.md) checks parsing and runtime
separately across language, built-ins, Annex B and ECMA-402. On Linux with
`ld.lld`, the command above also links each AOT test. Omit `--aot-test262`
to run the interpreter and JIT matrices and the smaller set of standalone
linked programs. See the [release report](docs/release-checks.md) for scope.

## Long-running engines

The engine reclaims unused bytecode and JIT artifacts between batches of
executions. To keep a returned JS value alive across collections, wrap it
in `js_engine::RootedValue` before running more code. The [memory guide](docs/memory.md)
explains host roots, automatic maintenance, `Engine::collect_garbage()` and
`Engine::memory_stats()`. JIT counters cover retained code.

## Performance measurements

```bash
cargo build --locked --release -p js-cli --features jit,aot
scripts/bench-backends.py --samples 15
scripts/bench-repl.py --counts 1000 8000
```

The [benchmark](scripts/bench-backends.py) checks each result and measures
end-to-end CLI latency in interpreter and first-call JIT modes. Pass
`--baseline /path/to/previous/justscript` to interleave two builds.
For warmed JIT throughput, compare two release builds with
`scripts/bench-regions.py --baseline /path/to/m29/justscript --node node`.
The optional Node.js run uses the same scripts and correctness checks.
For the ten V8 v7 workloads, run
`scripts/bench-traces.py --cli target/release/justscript --require-traces`
and `scripts/bench-traces.py --node node`. Add `--group loops` to measure
branching, indexed reads and stores separately. Use
`--group arrays --require-traces` to verify optimized writes in countdown,
paired output and compound assignment loops.
Use `--group functions --require-resident` with the CLI to check that
each function workload completes calls inside native code after setup.
Use `--group objects --require-functions` to check inherited reads,
chained method calls and two-target inlining separately.
To compare the interpreter, JIT and linked AOT with Node.js on the same
inputs, see [M37 measurements and profiles](docs/execution-performance.md).
The report separates microbenchmarks from the much larger remaining gap on
the v7 suite and includes commands for sampling native symbols.

See [M36 numeric arrays and allocator measurements](docs/jit-arrays.md),
[M35 object access and dynamic calls](docs/jit-object-access.md),
[M34 polymorphic calls, RayTrace and RegExp](docs/jit-hot-paths.md),
[M33 calling convention and performance](docs/jit-values.md),
[M32 function and method measurements](docs/jit-functions.md),
[M31 adaptive JIT measurements](docs/jit-traces.md),
[M30 guarded JIT loops](docs/jit-regions.md),
[M29 regression checks and profiles](docs/performance-regressions.md),
[M20–M28 adaptive execution and release measurements](docs/adaptive-execution.md),
[M19 loops and inlining](docs/loop-optimizations.md),
[M18 function calls](docs/native-calls.md), [M17 native register access](docs/native-registers.md) and
[M16 memory measurements](docs/memory.md#measurements) for the workloads and limitations.

[Cranelift]: https://github.com/bytecodealliance/wasmtime/tree/main/cranelift
