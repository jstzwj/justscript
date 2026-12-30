#!/usr/bin/env python3
"""Compare identical scripts in the interpreter, JIT, linked AOT and Node.js.

Default measurements use seven timed batches after warmup. With --calls N,
measure a deterministic amount of work instead, optionally under Linux perf.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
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
TRACES = runpy.run_path(str(ROOT / "scripts/bench-traces.py"))
REGIONS = runpy.run_path(str(ROOT / "scripts/bench-regions.py"))
GROUPS = ("v7", "micro", "arrays", "loops", "objects", "functions")
MODES = ("interpret", "jit", "aot", "node", "jitless")
LIMIT = 120_000_000_000
MAIN = f"""#include <stdint.h>
extern int justscript_benchmark(uint64_t);
int main(void) {{ return justscript_benchmark(UINT64_C({LIMIT})); }}
"""
NODE = ('require("node:vm").runInThisContext('
        'require("node:fs").readFileSync(process.argv[1], "utf8"))')


def cases(group):
    if group == "micro":
        for name, args in REGIONS["CASES"].items():
            source = REGIONS["program"](*args).removesuffix(REGIONS["DRIVER"])
            yield name, source + "\nvar __case={run:runCase,TearDown:function(){}};\n"
    else:
        yield from TRACES["programs"](group)


def driver(group, calls):
    if calls is not None:
        return (f"\nfor(var __iter=0;__iter<{calls};__iter++) __case.run();"
                "\n__case.TearDown();console.log('DONE '+__iter);42;")
    return (TRACES["DRIVER"].replace("MINIMUM", "2" if group == "v7" else "19")
            .replace("WARM", "300" if group == "v7" else "1000"))


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def invoke(command, cpu=None):
    if cpu is not None:
        command = ["taskset", "-c", str(cpu), *command]
    start = time.perf_counter_ns()
    result = subprocess.run(command, capture_output=True, text=True, timeout=300)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    if result.returncode:
        raise RuntimeError(f"{command} failed ({result.returncode})\n"
                           f"{result.stdout[-300:]}\n{result.stderr[-1200:]}")
    return round(elapsed, 3), result.stdout, result.stderr


def samples(out):
    matches = re.findall(r"^MEASURE (.*)$", out, re.M)
    if len(matches) != 1:
        raise ValueError(f"Expected one MEASURE line in {out[-350:]}")
    first, warm, count, batches = json.loads(matches[0])
    if (len(batches) != 7 or first < 0 or warm < 0 or count < 1
            or any(ms < 180 or n < 1 for ms, n in batches)):
        raise ValueError(f"Invalid batch report {matches[0]}")
    return dict(first_ms=first, warm_ms=warm, warm_n=count, batches_ms_count=batches,
                median_ms=statistics.median(ms / n for ms, n in batches))


def measure(args, command, cpu, folder):
    path = folder / "perf.data"
    if args.stat:
        command = ["perf", "stat", "-x,", "-e", "instructions:u,cycles:u", "--", *command]
    if args.profile:
        command = ["perf", "record", "-q", "-c", "140000", "-e", "cycles:u",
                   "-o", path, "--", *command]
    wall, out, err = invoke(command, cpu)
    row = dict(wall_ms=wall)
    if args.calls is None:
        row.update(samples(out))
    elif re.findall(r"^DONE (.*)$", out, re.M) != [str(args.calls)]:
        raise ValueError(f"Unexpected result {command} {out[-400:]}")
    if args.stat:
        for counter in ("instructions", "cycles"):
            value = re.search(rf"^(\d+),,{counter}:u,", err, re.M)
            if not value:
                raise ValueError(f"Missing {counter} in perf output {err[-400:]}")
            row[counter] = int(value[1])
    if args.profile:
        report = invoke(["perf", "report", "-i", path, "--stdio", "--no-children",
                         "-s", "symbol"])[1]
        path.unlink()
        row["cycles_top"] = [line.strip()[:240].rstrip() for line in report.splitlines()
                             if re.match(r"\s*\d+\.\d+%", line)][:20]
        if not row["cycles_top"]:
            raise ValueError(f"No perf samples for {command}")
    return row


def run(args, index, cpu, group, name, source):
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        script = folder / "case.js"
        script.write_text(source + driver(group, args.calls))
        row = dict(group=group, cpu=cpu, source_sha256=digest(script), modes={})
        commands = {}
        for mode in args.modes:
            if mode in ("node", "jitless"):
                flags = ["--jitless"] if mode == "jitless" else []
                commands[mode] = [args.node, *flags, "-e", NODE, script]
            elif mode == "aot":
                obj, main, exe = (folder / file for file in ("case.o", "main.c", "case"))
                main.write_text(MAIN)
                row["compile_ms"] = invoke(
                    [args.cli, "--mode", "aot", "run", script, "-o", obj], cpu)[0]
                row["link_ms"] = invoke(
                    [args.cc, *args.ldflags, "-o", exe, main, obj, args.host,
                     "-lm", "-lpthread", "-ldl"], cpu)[0]
                commands[mode] = [exe]
            else:
                commands[mode] = [args.cli, "--mode", mode, "--max-steps", str(LIMIT),
                                  "run", script]
            row["modes"][mode] = []
        shift = index % len(args.modes)
        order = args.modes[shift:] + args.modes[:shift]
        for i in range(args.runs):
            for mode in order:
                try:
                    trial = measure(args, commands[mode], cpu, folder)
                except Exception as err:
                    raise RuntimeError(f"{group}/{name}, {mode}, run {i+1}") from err
                row["modes"][mode].append(trial)
            order.reverse()
        print(f"{group}/{name} complete", file=sys.stderr, flush=True)
        return name, row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/justscript")
    parser.add_argument("--host", type=Path, default=ROOT / "target/release/examples/libbench_host.a")
    parser.add_argument("--node", default="node")
    parser.add_argument("--cc", default="cc")
    parser.add_argument("--ldflags", nargs="*", default=[])
    parser.add_argument("--modes", choices=MODES, nargs="+", default=list(MODES[:-1]))
    parser.add_argument("--groups", choices=GROUPS, nargs="+", default=["v7"])
    parser.add_argument("--only", nargs="+")
    parser.add_argument("--cpus", type=int, nargs="+", help="one worker per logical CPU on Linux")
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--calls", type=int, help="fixed work, including setup and teardown")
    tools = parser.add_mutually_exclusive_group()
    tools.add_argument("--stat", action="store_true", help="count instructions and cycles")
    tools.add_argument("--profile", action="store_true", help="sample cycles by symbol")
    args = parser.parse_args()
    if (args.runs < 1 or (args.calls is not None and args.calls < 0)
            or ((args.stat or args.profile) and args.calls is None)):
        parser.error("use positive --runs and nonnegative --calls (required with perf)")
    cpus = args.cpus or [None]
    if any(len(seq) != len(set(seq)) for seq in (cpus, args.modes, args.groups)):
        parser.error("duplicate CPUs, modes or groups")
    jobs = [(group, name, text) for group in args.groups for name, text in cases(group)
            if not args.only or name in args.only]
    if args.only and (missing := set(args.only) - {name for _, name, _ in jobs}):
        parser.error(f"unknown workloads in the selected groups {sorted(missing)}")
    report = dict(platform=platform.platform(), modes=args.modes, calls=args.calls,
                  stat=args.stat, profile=args.profile, runs=args.runs, results={})
    if set(args.modes) - {"node", "jitless"}:
        report["cli_sha256"] = digest(args.cli.resolve())
    if "aot" in args.modes:
        report["archive_sha256"] = digest(args.host)
    if {"node", "jitless"}.intersection(args.modes):
        args.node = shutil.which(args.node)
        if not args.node:
            parser.error("missing Node.js")
        report["node_v8"] = invoke([args.node, "-p", "process.version+' / '+process.versions.v8"])[1].strip()
        report["node_sha256"] = digest(Path(args.node))

    def worker(j):
        for i in range(j, len(jobs), len(cpus)):
            yield run(args, i, cpus[j], *jobs[i])

    # Each worker runs all engines on its assigned CPU, one process at a time.
    with ThreadPoolExecutor(max_workers=len(cpus)) as pool:
        for results in pool.map(lambda j: list(worker(j)), range(len(cpus))):
            report["results"].update(results)
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
