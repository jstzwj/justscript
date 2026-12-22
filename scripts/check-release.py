#!/usr/bin/env python3
"""Reproduce the JustScript release checks from the workspace root."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

BASE = "05d235545170848ba935f2b2f31bc8767b5f7a8f"
REVISION = Path("test262-revision.txt").read_text().strip()
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve()
CLI = TARGET / "debug/justscript"
# A sparse checkout must not turn missing tests into a successful comparison.
PROFILES = {
    "language-front-end/front-end": 44475,
    "language-runtime/runtime": 44475,
    "built-ins-runtime/runtime": 47031,
    "annexB/front-end": 1377,
    "annexB/runtime": 1377,
    "intl402/runtime": 6682,
}


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def sources():
    # Identify the exact candidate even when running before the release commit.
    digest = hashlib.sha256()
    files = output("git", "ls-files", "-co", "--exclude-standard", "--",
                   "Cargo.*", "benchmarks/native-calls.js", "crates", "scripts", "rust-toolchain.toml", "test262-revision.txt")
    for name in sorted(files.splitlines()):
        path = Path(name)
        if path.is_file():
            digest.update(name.encode() + b"\0" + hashlib.sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def run(log, *args, **kwargs):
    print(f"Checking {log.stem}", flush=True)
    with log.open("w") as stream:
        result = subprocess.run(args, stdout=stream, stderr=subprocess.STDOUT, **kwargs)
    require(result.returncode == 0, f"Failed, see {log}")


def cli(*args, stdin=None):
    result = subprocess.run([CLI, *args], text=True, input=stdin, capture_output=True,
                            check=True, timeout=30)
    return result.stdout, result.stderr


def local_checks(folder, quick):
    run(folder / "workspace.log", "cargo", "build", "--locked", "--workspace")
    tests = {}
    for name, flags in [("default", []), ("all", ["--all-features"])]:
        log = folder / f"tests-{name}.log"
        run(log, "cargo", "test", "--locked", "--workspace", *flags)
        counts = re.findall(r"test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored", log.read_text())
        require(counts and any(int(row[0]) for row in counts), f"No tests in {log}")
        tests[name] = dict(zip(("passed", "failed", "ignored"), [sum(map(int, col)) for col in zip(*counts)]))

    example = folder / "example.js"
    example.write_text("const double = x => x * 2; double(21)\n")
    for features in ("", "jit", "aot", "jit,aot"):
        run(folder / f"cli-{features or 'default'}.log", "cargo", "build", "--locked",
            "-p", "js-cli", "--features", features)
        info, _ = cli("info")
        for backend in ("jit", "aot"):
            state = "enabled" if backend in features else "disabled"
            require(f"{backend}: feature {state}" in info, info)
        require(cli("eval", "40 + 2")[0] == "Integer(42)\n", "eval failed")
        stdout, stderr = cli("run", example, "--mode", "interpret", "--timings")
        require(stdout == "Integer(42)\n" and re.search(
            r"timings setup_ns=\d+ frontend_ns=\d+ jit_ns=0 execution_ns=\d+", stderr),
            "run or interpreter timings failed")
        stdout, stderr = cli("repl", stdin="let n = 40\nn + 2\nthrow 1\nn + 3\n")
        require(stdout == "undefined\n42\n43\n" and "<repl:3>:1:1" in stderr, "REPL failed")
        if "jit" in features:
            stdout, stderr = cli("--mode", "jit", "--timings", "--jit-stats", "eval",
                                 "function sum(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}sum(400000)")
            require(re.search(r"timings setup_ns=\d+ frontend_ns=\d+ jit_ns=[1-9]\d* execution_ns=\d+", stderr),
                    "JIT timings missing")
            require(stdout.strip() == "Number(79999800000.0)" and "osr_entries=1" in stderr
                    and re.search(r"loop_iterations=39[0-9]{4}", stderr), f"OSR missing in {stderr}")
            stdout, stderr = cli("--mode", "jit", "--jit-stats", "eval",
                                 "function f(a,n){let s=0;for(let i=0;i<n;i++)s+=a[i&3];return s}"
                                 "f([0,1,2,3],300000)")
            require(stdout.strip() == "Integer(450000)" and re.search(
                    r"region_entries=1 region_iterations=29[0-9]{4}", stderr),
                    f"Guarded JIT loop missing in {stderr}")
            stdout, stderr = cli("--mode", "jit", "--jit-stats", "eval",
                                 "function f(n){let s=0,t=0;for(let i=0;i<n;i++){"
                                 "if(i&1)s+=2;else s-=1;t+=s}return s+t}f(60000)")
            require(stdout.strip() == "Integer(900000000)" and re.search(
                    r"trace_compilations=1 trace_compile_failures=0 trace_entries=1 trace_iterations=5[0-9]{4}", stderr),
                    f"Missing speculative branch loop in {stderr}")
            stdout, stderr = cli("--mode", "jit", "--jit-stats", "eval",
                                 "function route(o,x){return o.add(x)*2}let o={n:2,add(x){return this.n+x}};"
                                 "let s=0;for(let i=0;i<500;i++)s+=route(o,i);s")
            require(stdout.strip() == "Integer(251500)" and all(
                re.search(rf"\b{key}=[1-9]", stderr)
                for key in ("function_entries", "function_inlines", "frame_elisions", "shape_hits")),
                f"Missing optimized method calls in {stderr}")
            stdout, stderr = cli("--mode", "jit", "--jit-stats", "eval",
                                 "function f(n){let s=0n;for(let i=0;i<n;i++)s+=1n;return s}f(7000)===7000n")
            require(stdout.strip() == "Boolean(true)" and "deoptimizations=1" in stderr,
                    f"Numeric bailout missing in {stderr}")
            stdout, stderr = cli("--mode", "jit", "--jit-threshold", "1", "--jit-stats",
                                 "eval", 'function add(a,b){return a+b} add("4",2); add(40,2)')
            require(stdout == "Integer(42)\n" and "native=2 interpreted=0 numeric_slow_paths=1" in stderr
                    and "<main> calls=1 compile_attempts=1 native=1 interpreted=0" in stderr, f"JIT counters missing in {stderr}")
            stdout, stderr = cli("--mode", "jit", "--jit-threshold", "1", "--jit-stats",
                                 "eval", "function add(a,b){return a+b}let n=0;for(let i=0;i<21;i++)n=add(n,2);n")
            require(stdout == "Integer(42)\n" and re.search(
                    r"call_ic_hits=[1-9]\d* call_ic_misses=\d+ call_ic_fills=1 leaf_calls=[1-9]", stderr),
                    f"Unexpected call cache counts in {stderr}")
            require(re.search(r"inlined_calls=[1-9]", stderr), f"No calls inlined in {stderr}")
            stdout, stderr = cli("--mode", "jit", "--jit-stats", "eval",
                                 "var o={x:40}; for(let i=0;i<2;i++)o.x=o.x+1; o.x")
            require(stdout == "Integer(42)\n" and
                    "ic_load_hits=1 ic_store_hits=1 ic_dense_hits=0 ic_misses=3 ic_fills=3" in stderr,
                    f"Unexpected property cache counts in {stderr}")
    for index, source in enumerate(["40 + 2", "function add(a,b){return a+b}"]):
        log = folder / f"ir-{index}.log"
        run(log, "cargo", "run", "--locked", "-p", "js-codegen", "--features", "ir",
            "--example", "ir", "--", source, str(index))
        require("fadd" in log.read_text(), f"Missing addition in {log}")
    run(folder / "aot.log", "scripts/test-aot.sh")
    run(folder / "modes.log", "scripts/test-modes.py", *([] if quick else ["--fib30"]))
    tests["linked_cases"] = [line for line in (folder / "modes.log").read_text().splitlines()
                             if ", hits=" in line]
    require(tests["linked_cases"], "No linked comparisons ran")
    return tests


def summarize(path, backend, total):
    data = json.loads(path.read_text())
    require(data["test262_revision"] == REVISION, f"Revision mismatch in {path}")
    phase = "runtime" if path.stem == "runtime" else "parse"
    require(data["mode"] == phase, f"Wrong phase in {path}")
    if phase == "runtime" and backend != "baseline":
        require(data["backend"] == backend, f"Wrong runtime backend in {path}")
    rows = data["results"]
    counts = Counter(row["outcome"]["status"] for row in rows)
    stats = data["stats"]
    require(len(rows) == stats["total"] == total, f"Missing variants in {path}")
    require(sum(stats[key] for key in ("pass", "fail", "incomplete", "skip")) == total
            and all(stats[key] == n for key, n in counts.items()), f"Bad totals in {path}")
    if backend == "jit":
        counters = [row["jit"] for row in rows if "jit" in row]
        require(all("jit" in row for row in rows if row["outcome"]["status"] in ("pass", "fail")),
                f"Missing JIT data in {path}")
        stats["jit"] = {k: sum(r[k] for r in counters) for k in
                        ("native_entries", "osr_entries", "deoptimizations", "interpreted_calls", "numeric_slow_paths", "compilation_attempts",
                         "ic_load_hits", "ic_store_hits", "ic_dense_hits", "ic_misses", "ic_fills",
                         "call_ic_hits", "call_ic_misses", "call_ic_fills", "leaf_calls",
                         "inlined_calls", "loop_iterations", "integer_branches", "field_updates", "element_adds", "field_adds", "elided_allocations")}
        stats["jit"]["variants_with_native_entry"] = sum(r["native_entries"] > 0 for r in counters)
        stats["jit"]["variants_with_ic_hit"] = sum(
            r["ic_load_hits"] + r["ic_store_hits"] > 0 for r in counters)
        stats["jit"]["variants_with_call_ic_hit"] = sum(r["call_ic_hits"] > 0 for r in counters)
        require(all(r["leaf_calls"] + r["inlined_calls"] <= r["call_ic_hits"] + r["call_ic_fills"]
                    <= r["native_entries"] + r["inlined_calls"]
                    and r["call_ic_fills"] <= r["call_ic_misses"] for r in counters),
                f"Inconsistent call-site counters in {path}")
        require(stats["jit"]["native_entries"] > 0, f"No native code ran in {path}")
    # Fingerprint statuses by normalized path and variant, independent of the
    # checkout location and worker completion order.
    statuses = sorted((row["path"].split("/test/", 1)[-1], row["variant"], row["outcome"]["status"])
                      for row in rows)
    stats["status_sha256"] = hashlib.sha256(json.dumps(statuses).encode()).hexdigest()
    return stats


def check_profiles(folder):
    results = {}
    for profile, total in PROFILES.items():
        relative = profile + ".json"
        base = folder / "baseline" / relative
        results[profile] = {"baseline": summarize(base, "baseline", total)}
        modes = ["interpret", "jit"] if profile.endswith("/runtime") else ["interpret"]
        for mode in modes:
            path = folder / mode / relative
            results[profile][mode] = summarize(path, mode, total)
            log = folder / f"diff-{profile.replace('/', '-')}-{mode}.log"
            run(log, sys.executable, "scripts/diff-profile.py", base, path, "--show-flips", "20")
        if "jit" in modes:
            require(results[profile]["interpret"]["status_sha256"] ==
                    results[profile]["jit"]["status_sha256"],
                    f"Interpreter and JIT outcomes differ for {profile}")
    return results


def baseline(folder, root):
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        run(folder / "clone.log", "git", "clone", "--quiet", "--no-hardlinks", ".", tmp)
        run(folder / "checkout.log", "git", "checkout", "--detach", BASE, cwd=tmp)
        # Build the baseline using Cargo's default target directory.
        env = os.environ.copy()
        env.pop("CARGO_TARGET_DIR", None)
        run(folder / "baseline.log", "scripts/test262-matrix.sh", "all", root,
            folder / "baseline", cwd=tmp, env=env)


def test262(folder, root, parallel=False):
    def candidate(mode, profile):
        env = os.environ.copy()
        if parallel:
            # Cargo writes the same worker name for both feature sets.
            env["CARGO_TARGET_DIR"] = str(TARGET / f"check-{mode}")
        run(folder / f"{mode}.log", "scripts/test262-matrix.sh", profile, root,
            folder / mode, mode, env=env)

    with ThreadPoolExecutor(max_workers=3 if parallel else 2) as pool:
        reference = pool.submit(baseline, folder, root)
        if parallel:
            jit = pool.submit(candidate, "jit", "runtime")
        candidate("interpret", "all")
        if parallel:
            jit.result()
        else:
            candidate("jit", "runtime")
        reference.result()
    return check_profiles(folder)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--quick", action="store_true", help="skip the full Test262 runs")
    parser.add_argument("--parallel", action="store_true",
                        help="run workspace checks and Test262 builds concurrently in separate targets")
    parser.add_argument("--test262", type=Path, default=Path("test262/test262"))
    args = parser.parse_args()
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    folder = TARGET / "acceptance" / stamp
    folder.mkdir(parents=True)
    print(f"Reports in {folder}", flush=True)
    report = {"head": output("git", "rev-parse", "HEAD"), "source_sha256": sources(),
              "utc": stamp, "rustc": output("rustc", "-Vv"), "cargo": output("cargo", "-V"),
              "platform": output("uname", "-srm"), "quick": args.quick,
              "cargo_env": {key: os.environ[key] for key in
                            ("CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG",
                             "CARGO_INCREMENTAL", "CARGO_BUILD_JOBS") if key in os.environ}}
    if not args.quick:
        root = args.test262.resolve()
        require((root / "test").is_dir() and output("git", "-C", root, "rev-parse", "HEAD") == REVISION,
                f"Expected Test262 at {REVISION} in {root}")
        require(not output("git", "-C", root, "status", "--porcelain", "--", "test", "harness"),
                "The Test262 checkout has modified tests or harness files")
    run(folder / "bench-tests.log", sys.executable, "scripts/test-bench-regressions.py")
    if args.parallel and not args.quick:
        with ThreadPoolExecutor(max_workers=1) as pool:
            profiles = pool.submit(test262, folder, root, True)
            report["tests"] = local_checks(folder, False)
            report.update(baseline=BASE, test262_revision=REVISION,
                          parallel=True, profiles=profiles.result())
    else:
        report["tests"] = local_checks(folder, args.quick)
        if not args.quick:
            report.update(baseline=BASE, test262_revision=REVISION)
            report["profiles"] = test262(folder, root)
    require(sources() == report["source_sha256"], "Sources changed during validation")
    path = folder / "report.json"
    path.write_text(json.dumps(report, indent=2) + "\n")
    print(f"Checks passed. See {path}")


if __name__ == "__main__":
    main()
