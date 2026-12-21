# M16 memory management and call overhead

The [integration tests](../crates/js-engine/tests/long_running.rs) exercise
a long-lived engine in interpreter and JIT modes. The [measurements](#measurements)
cover the REPL, fresh CLI invocations and a linked AOT host.

## Host ownership

The GC heap belongs to the current thread. Each engine registers a weak root
provider so its realms remain reachable when another engine on the thread
collects. The interpreter traces the pattern string in its RegExp literal cache.
The compiled matcher itself has no GC edges.

A host keeping a JS value across engine calls should create a root before
running more code. Root handles can be cloned and dropped in any order.

```rust
use js_engine::{Engine, RootedValue};

let mut engine = Engine::default_interpreter();
let saved = RootedValue::new(engine.run("(()=>42)").unwrap().value);
let stats = engine.collect_garbage();
assert!(saved.value().as_function().is_some());
assert!(stats.code_modules >= 1);
drop(saved);
```

`memory_stats()` reports registered bytecode modules, cumulative retired
modules, template sites, cached import metadata and compiled JIT functions
in this engine. A manual `collect_garbage()` requests a full collection and
prunes code between executions. It can also collect garbage belonging to
other engines on the same thread. Active interpreters and native callbacks
prevent a nested between-run collection.

## What the engine retains

- Each source snapshot has a fresh ID. Its compiled module or diagnostic
  owns the text. Failed compilations leave no permanent engine source list.
- A registered module shares an ownership marker with every function and
  suspended generator it defines. The GC drops those markers when it sweeps
  unreachable objects. Escaped functions, generators, host roots and module
  closures keep their defining code available across executions.
- Before a new interpreter starts, the engine checks how many registrations
  were added since its last maintenance pass. The threshold is the larger
  of 256 and half the current module count, rounded down. This covers many
  small submissions which individually finish before a regular GC poll.
- Pruning retires unused bytecode, the associated template and import
  metadata caches, and corresponding native entries and property caches.
  Compaction invalidates cached call targets because their slot indices
  may move. Each [call site](cranelift.md#call-site-caches) holds at most
  four targets and retains no JS values or executable code.
  Surviving JIT slots retain their counters and heat. `jit_stats()` only
  enumerates retained functions. Code identities are never recycled.
  Conservatively marked objects can survive additional passes.
- Returned and unwound frames can donate one cleared buffer per category
  for arguments, locals and registers. Each spare is limited to 256 elements.
  Suspended frames keep their own state. Calls within a module reuse the
  caller's bytecode handle. A callee takes its actual capture list directly.
- Two local loads can share a callback. A guarded in-place integer update
  can replace four callbacks and intermediate number probes. See the
  [fast paths](cranelift.md#reducing-vm-callbacks) and their
  [budget tests](../crates/js-vm/src/interp/native/tests.rs). Rebuild older
  linked objects and hosts for [the current runtime](aot.md#runtime-contract).

There is no global memory cap. Long-running single invocations still rely
on dispatch GC polling. Code retirement runs between executions. Live
globals, explicitly held values, interned strings, shapes and registered
symbols can continue to grow. A cached `import.meta` object can also keep
its own module alive if it references a function defined by that module.
The full collection can add latency at the batch boundary.

## Measurements

The [raw report](reports/m16-bench.json) contains the binary hashes, samples
and medians. The M15 reference binaries match the [M15 measurements](reports/m15-bench.json).
Both builds use the release profile with JIT and AOT enabled on Linux x86-64.

### Repeated submissions

The [REPL driver](../scripts/bench-repl.py) uses GNU time to measure peak
resident memory for one process per sample. Each submission has a unique
comment with 1,024 padding characters. Every line must return 42. The
closure workload creates an outer function and calls its returned closure.
The table reports medians of three runs, in MiB.

| Workload | Submissions | Interpreter M15 | Interpreter M16 | JIT M15 | JIT M16 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Short expression | 1,000 | 12.1 | 10.4 | 20.0 | 14.3 |
| Short expression | 8,000 | 30.1 | 10.4 | 80.3 | 14.3 |
| Temporary closures | 1,000 | 20.0 | 14.0 | 40.1 | 19.8 |
| Temporary closures | 4,000 | 50.9 | 14.1 | 124.9 | 19.8 |

In one additional run of 50,000 short submissions per mode the peak was
10.9 MiB in the interpreter and 14.3 MiB in the JIT.

### Batch latency

In a [separate run](reports/m16-latency.json) a Python client sent 16,385
short expressions per mode, one at a time, to the same REPL process with
JIT threshold one. It timed each write, flush and blocking read using
`time.perf_counter_ns()` and checked every reply. Excluding startup, the
64 requests immediately following multiples of 256 submissions include
maintenance. The remaining 16,320 requests provide the comparison.

| Mode | Ordinary median | Batch median | Largest observed batch request |
| --- | ---: | ---: | ---: |
| Interpreter | 0.026 ms | 0.797 ms | 0.839 ms |
| JIT | 0.353 ms | 1.653 ms | 1.899 ms |

These round trips include scheduling, pipe I/O, compilation, execution and
any reclamation work. Larger live heaps can have longer pauses.

### Execution time

The [CLI benchmark](../scripts/bench-backends.py) includes startup, parsing,
compilation and execution. The table uses 15 interleaved samples after a
warm-up, pinned to one logical CPU. Negative percentages indicate shorter
median times. The JIT threshold was one.

| Workload | Interpreter M15 → M16 (ms) | Change | JIT M15 → M16 (ms) | Change |
| --- | ---: | ---: | ---: | ---: |
| Numeric | 41.1 → 43.2 | +5.0% | 43.3 → 31.8 | −26.5% |
| Fields | 60.8 → 63.5 | +4.5% | 65.8 → 62.1 | −5.7% |
| Array | 53.2 → 54.2 | +1.8% | 63.5 → 55.6 | −12.4% |
| Method | 60.6 → 58.9 | −2.7% | 76.3 → 69.7 | −8.7% |
| Recursive | 111.1 → 104.2 | −6.2% | 126.4 → 116.0 | −8.2% |
| RegExp | 90.4 → 89.7 | −0.8% | 92.4 → 92.2 | −0.2% |

The interpreted numeric and field loops also ran slower in preliminary runs.
The interpreter array change and small RegExp differences are sensitive to
noise on this shared host. The measurements characterize these inputs only.

The separate [linked workload](performance.md#linked-aot) used the same
five checked cases as M15. The two hosts produced identical per-body call
and IC counts. Median time over 15 samples fell from 343.6 to 311.2 ms
(9.4%). Compilation and linking are excluded from the AOT timings.

### Reproduction

Keep the previous release CLI in `$BASE` and build the current tree.

```bash
cargo build --locked --release -p js-cli --features jit,aot
scripts/bench-repl.py --baseline "$BASE"
scripts/bench-repl.py --baseline "$BASE" --counts 1000 4000 --closures
scripts/bench-repl.py --counts 50000 --samples 1
scripts/bench-backends.py --baseline "$BASE" --samples 15
cargo test --locked -p js-engine --features jit,aot --test long_running
```

For the AOT experiment, use the [same script and linking procedure](performance.md#linked-aot)
in each source tree and its matching runtime. The complete release matrix
is described in [release checks](release-checks.md).
