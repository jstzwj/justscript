# M5 release checks

The M5 candidate passed the three-mode checks on x86-64 Linux with Rust
1.102.0-nightly. The [machine-readable report](reports/m5.json) records the
Git HEAD, a SHA-256 digest of the code and test scripts, tool versions,
platform, build settings and per-profile results. The reference is the M4
interpreter at `624add6cb7e7f9af027468dee004471e78253f9d`. The candidate was
tested in a separate checkout with the M5 changes applied before commit.
Use `source_sha256` to distinguish it from the reference.

## Reproduce the checks

Run from the workspace root with the repository's Rust toolchain, Git, Bash,
Python 3 and the host linker. The quick check needs no Test262 data.

```bash
scripts/check-release.py --quick
```

The full check also needs the M4 commit in the local Git history and a complete
Test262 checkout. To set up an empty checkout location and run it, use

```bash
git clone https://github.com/tc39/test262.git test262/test262
git -C test262/test262 checkout --detach "$(cat test262-revision.txt)"
scripts/check-release.py
```

Use `--test262 /path/to/test262` for an existing checkout. The script checks
the Git revision and local changes under `test` and `harness`. It builds the
reference in a temporary clone and runs the candidate in the working tree.
Each run gets a UTC directory under `target/acceptance` or the configured
`CARGO_TARGET_DIR/acceptance`. Keep its `report.json`, logs, per-variant JSON
and transition matrices together. On failure the command stops with a nonzero
exit status and retains the diagnostic logs. The checks do not tag or publish
packages.

## Execution coverage

| Check | Result |
| --- | --- |
| Default workspace | 1,418 passed, 0 failed, 1 ignored |
| All features | 1,459 passed, 0 failed, 1 ignored |
| CLI | Default, JIT, AOT and combined builds passed. Verified backend info, file evaluation, inline evaluation, REPL recovery and both IR examples. |
| JIT | The README example compiled `add` once and entered it twice. String addition used one VM slow path. The calling script ran in the interpreter. |
| Linked AOT | The Rust host ran after the source file was removed. It returned 42 and preserved exception and budget diagnostics. |
| Three modes | 12 linked cases matched their expected completion or exception and the final global state in all three modes. |

The existing ignored test is `verify::disasm_probe::dump`.
The following additional optimized test run passed 16 JIT tests, four
engine mode tests and the isolated worker protocol test.

```bash
cargo test --locked --release -p js-engine -p js-test262 --all-features \
  --test modes --test jit --test runtime_modes
```

[The linked driver](../scripts/test-modes.py) generates a distinct object
for each script and passes it to the Rust linker. The [mode tests](../crates/js-engine/tests/modes.rs)
run the same source in separate realms. Each supported JIT script must enter
native code exactly once with no whole-script fallback. The AOT host calls
`justscript_entry` through `Engine::run_linked`. A post-execution probe reads
the global counter in the same realm, even after an exception.

- The successful cases cover arithmetic, signed zero, NaN, overflow beyond
  i32, string conversion, a lone UTF-16 surrogate, BigInt, nullish coalescing,
  a short-circuited side effect and a loop.
- Mixing BigInt and Number throws `TypeError` at `case.js:2:1` after one
  increment. Reading an uninitialized lexical binding throws `ReferenceError`
  at the same position with the prior assignment intact. Both checks compare
  the full rendered stack across all three executions.
- Object creation, a function call and a try/catch body cause whole-script
  fallback in JIT and explicit compile errors in AOT. The tests check
  `NewObject`, `Call` and `TryBegin` independently. See [opcode coverage](cranelift.md#opcode-coverage).
- The interpreter and JIT preserve the exception frame in `math.js:2:9`
  and caller in `caller.js:2:1`. AOT currently rejects nested functions
  and calls, so this two-file stack test covers the two execution modes that
  support it. See the [module support table](module-runtime.md#boundaries).

`Engine::run` returns `Result` and `Engine::execute` wraps the same failures in
`ExecutionOutcome::Failed`. A syntax error is `Compile`, an uncaught JS error
is `Exception`, and step exhaustion is `Fault`. A host resolution failure
is `Module` at the loader boundary. Selecting AOT for a value-returning API
produces a fault. Use the [object API](aot.md#rust-api) for compilation.

## Test262 regression results

The [fixed revision](../test262-revision.txt) is
`64ff467c0c1d60c077995bb7c5f93a9d8cc8ade1`. The following counts were the
same for the M4 baseline and M5 interpreter. The four runtime rows were
also unchanged in JIT mode.

| Profile and phase | Variants | Pass | Fail | Incomplete | Skip |
| --- | ---: | ---: | ---: | ---: | ---: |
| Language front-end | 44,475 | 44,475 | 0 | 0 | 0 |
| Language runtime | 44,475 | 36,120 | 2 | 0 | 8,353 |
| Built-ins runtime | 47,031 | 46,068 | 157 | 10 | 796 |
| Annex B front-end | 1,377 | 1,377 | 0 | 0 | 0 |
| Annex B runtime | 1,377 | 761 | 516 | 0 | 100 |
| Intl402 runtime | 6,682 | 3,334 | 2,998 | 0 | 350 |

[The comparison](../scripts/diff-profile.py) keys each row by normalized
path and variant. All 99,565 runtime variant statuses matched the baseline
for each backend. The release gate rejects any pass becoming a failure,
incomplete or skip, any lost or duplicated row, wrong revision, wrong
backend or missing profile coverage. The prior failures, incomplete tests
and skips remain visible. This check measures regressions in the
[five separate profiles](test262-conformance.md).

The two language failures are the strict and sloppy variants of
[`ticks-with-sync-iter-resolved-promise-and-constructor-lookup.js`](https://github.com/tc39/test262/blob/64ff467c0c1d60c077995bb7c5f93a9d8cc8ade1/test/language/statements/for-await-of/ticks-with-sync-iter-resolved-promise-and-constructor-lookup.js).
All ten incomplete built-in variants report an invalid named capture group
in RegExp compilation. The largest built-in failure groups are Symbol (42)
and TypedArrayConstructors (26). Annex B accounts for 426 language and 90
built-in failures in its own profile. The largest Intl402 failure groups are
Temporal (764), DateTimeFormat (454) and NumberFormat (408).

### Observed JIT activity

| Runtime profile | Executed variants | Variants entering native code | Native entries | Interpreted calls | Numeric slow paths |
| --- | ---: | ---: | ---: | ---: | ---: |
| Language | 36,122 | 553 | 629 | 204,192 | 163 |
| Built-ins | 46,235 | 4,294 | 489,742 | 7,121,608 | 381,628 |
| Annex B | 1,277 | 43 | 43 | 34,576 | 2 |
| Intl402 | 6,332 | 62 | 62 | 158,396 | 0 |

The runner uses the default JIT threshold of 16. Counters include the
worker's harness scripts. A single variant may execute many interpreted
calls and native entries. Of the 89,966 executed variants, 4,952 entered
native code at least once. AOT coverage is limited to the separately linked
scripts above. The Test262 harness needs functions, calls and module loading
outside the current AOT subset.
