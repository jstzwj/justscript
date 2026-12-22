#!/usr/bin/env python3
"""Compare process latency, check the M29 budgets and optionally sample CPU hotspots."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import runpy
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
CASES = runpy.run_path(str(ROOT / "scripts/bench-backends.py"))["CASES"]
# Use the threshold at which each regression was reported. Numeric and
# fixed are controls for the previous release's on-stack replacement gains.
WORKLOADS = {"method": 16, "recursive": 16, "regexp": 16, "array": 1,
             "numeric": 16, "fixed": 16, "fields": 1, "polymorphic": 16}
TARGETS = ("method", "recursive", "regexp", "array", "linked_calls")
CONTROLS = ("numeric", "fixed")
CALLS = (ROOT / "benchmarks/native-calls.js").read_text()
STATS = ("osr_entries", "deoptimizations", "inlined_calls", "loop_iterations",
         "integer_branches", "element_adds", "field_updates", "numeric_slow_paths")


def run(command, expected):
    start = time.perf_counter_ns()
    result = subprocess.run(command, capture_output=True, text=True, timeout=60)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    if result.returncode or result.stdout.strip() != expected:
        raise SystemExit(f"{command[0]} expected {expected}, received {result.stdout!r}\n{result.stderr}")
    return elapsed, result.stderr


def measure(commands, samples):
    times = {k: [] for k in commands}
    # One warmup per executable. Balance the position within each round.
    names = list(commands)
    for name in names:
        run(*commands[name])
    for i in range(samples):
        offset = i % len(names)
        for name in names[offset:] + names[:offset]:
            elapsed, _ = run(*commands[name])
            times[name].append(round(elapsed, 4))
    medians = {k: statistics.median(v) for k, v in times.items()}
    changes = {k: round(100 * (medians["candidate"] / medians[k] - 1), 2)
               for k in ("baseline", "previous") if k in medians}
    return dict(samples_ms=times, median_ms=medians, change_percent=changes)


def profile(command, expected, samples):
    phases = {}
    for _ in range(samples):
        _, text = run([command[0], "--timings", *command[1:]], expected)
        match = re.search(r"^timings setup_ns=(\d+) frontend_ns=(\d+) jit_ns=(\d+) execution_ns=(\d+)$",
                          text, re.M)
        if not match:
            raise SystemExit("candidate must support --timings")
        for key, ns in zip(("setup", "frontend", "jit", "execution"), match.groups()):
            phases.setdefault(key, []).append(int(ns) / 1e6)
    _, text = run([command[0], "--jit-stats", *command[1:]], expected)
    if not re.search(r"\bnative=[1-9]", text):
        raise SystemExit("no native JIT entry")
    return {"samples_ms": phases, "median_ms": {k: statistics.median(v) for k, v in phases.items()},
            "jit_stats": {k: sum(map(int, re.findall(rf"\b{k}=(\d+)", text))) for k in STATS}}


def hotspots(command, expected):
    # Profile only this process. Never mix sampled runs with elapsed times.
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "perf.data"
        run(["perf", "record", "-q", "-e", "cycles:u", "-c", "120000", "-o", path, "--",
             *command], expected)
        report = subprocess.check_output(
            ["perf", "report", "--stdio", "--no-children", "-s", "symbol", "-i", path],
            text=True, env=dict(os.environ, LC_ALL="C"), timeout=60)
        entries = re.findall(r"^\s*([\d.]+)%\s+\[.\]\s+(.+?)\s*$", report, re.M)
        if not entries:
            raise SystemExit("perf yielded no symbol samples")
        return [{"percent": float(p),
                 "symbol": "[unresolved]" if s.startswith("0x") else s.split("  ", 1)[0]}
                for p, s in entries[:10]]


def violations(results, limit):
    failed = []
    for name in (*TARGETS, *CONTROLS):
        ref = "previous" if name in CONTROLS else "baseline"
        med = results.get(name, {}).get("median_ms", {})
        if ref not in med:
            failed.append(f"{name} missing {ref}")
        elif med["candidate"] > med[ref] * (1 + limit / 100):
            failed.append(f"{name} over {ref} by {(med['candidate'] / med[ref] - 1)*100:.2f}%")
    return failed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, default=ROOT / "target/release/justscript")
    parser.add_argument("--baseline", type=Path, required=True, help="M19 combined CLI")
    parser.add_argument("--previous", type=Path, required=True, help="M28 combined CLI")
    for name in ("baseline", "previous", "candidate"):
        parser.add_argument(f"--{name}-aot", type=Path, help="linked native-calls.js release host")
    parser.add_argument("--node", help="optional Node.js executable")
    parser.add_argument("--qjs", help="optional QuickJS executable")
    parser.add_argument("--samples", type=int, default=15)
    parser.add_argument("--limit", type=float, default=3.0, help="allowed slowdown in percent")
    parser.add_argument("--check", action="store_true", help="fail on missing or slower targets")
    parser.add_argument("--perf", action="store_true", help="record Linux user CPU hotspots")
    args = parser.parse_args()
    if args.samples < 1 or not math.isfinite(args.limit) or args.limit < 0:
        parser.error("samples must be positive and limit must be finite and nonnegative")
    binaries = {k: getattr(args, k).resolve() for k in ("baseline", "previous", "candidate")}
    hosts = {k: getattr(args, k + "_aot") for k in binaries}
    if (args.check or any(hosts.values())) and not all(hosts.values()):
        parser.error("supply all three linked hosts for the AOT comparison and --check")
    hosts = {k: v.resolve() for k, v in hosts.items() if v}
    external = {}
    for name in ("node", "qjs"):
        path = getattr(args, name)
        if path:
            exe = shutil.which(path)
            if not exe:
                parser.error(f"cannot find {path}")
            external[name] = Path(exe).resolve()
    versions = {}
    for name, exe in external.items():
        # QuickJS prints its version in --help and exits with status 1.
        result = subprocess.run([exe, "--version" if name == "node" else "--help"],
                                text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=10)
        if result.returncode and not (name == "qjs" and result.stdout.startswith("QuickJS version")):
            parser.error(f"cannot identify {exe}")
        versions[name] = result.stdout.splitlines()[0]
    files = {**binaries, **external, **{k + "_aot": v for k, v in hosts.items()}}
    results = {}
    report = dict(platform=platform.platform(), samples=args.samples, limit_percent=args.limit,
                  cpu_affinity=sorted(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else None,
                  binary_sha256={k: hashlib.sha256(v.read_bytes()).hexdigest() for k, v in files.items()},
                  external_versions=versions, results=results)
    for name, threshold in WORKLOADS.items():
        source, expected = CASES[name]
        commands = {k: ([exe, "--mode", "jit", "--jit-threshold", str(threshold),
                         "--max-steps", "30000000", "eval", source], expected)
                    for k, exe in binaries.items()}
        numeric = re.fullmatch(r"(?:Integer|Number)\((\d+)(?:\.0)?\)", expected)
        if not numeric:
            raise SystemExit(f"unsupported reference result {expected}")
        for engine, exe in external.items():
            emit = "console.log" if engine == "node" else "print"
            commands[engine] = ([exe, "-e", f"{emit}(eval({json.dumps(source)}))"], numeric[1])
        row = measure(commands, args.samples)
        row.update(threshold=threshold, source=source, expected=expected,
                   profile=profile(*commands["candidate"], args.samples))
        if args.perf:
            row["hotspots"] = {k: hotspots(*commands[k]) for k in ("previous", "candidate")}
        results[name] = row
    if hosts:
        commands = {k: ([v, "--max-steps", "50000000"], "Integer(42)") for k, v in hosts.items()}
        row = measure(commands, args.samples)
        row.update(source=CALLS, expected="Integer(42)")
        row["aot_stats"] = {}
        for key, (command, expected) in commands.items():
            _, text = run([*command, "--stats"], expected)
            entries = re.search(r"aot native entries: (\[[0-9, ]+\])", text)
            calls = sum(map(int, re.findall(r"\binlined_calls=(\d+)", text)))
            if not entries or not calls or sum(json.loads(entries[1])) + calls != 400002:
                raise SystemExit(f"{key} host must run benchmarks/native-calls.js")
            row["aot_stats"][key] = {"entries": json.loads(entries[1]), "inlined_calls": calls}
        if args.perf:
            row["hotspots"] = {k: hotspots(*commands[k]) for k in ("previous", "candidate")}
        results["linked_calls"] = row
    report["violations"] = violations(results, args.limit)
    print(json.dumps(report, indent=2))
    if args.check and report["violations"]:
        sys.exit("\n".join(report["violations"]))


if __name__ == "__main__":
    main()
