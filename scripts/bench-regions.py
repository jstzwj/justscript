#!/usr/bin/env python3
"""Compare warmed JIT loop throughput with M29 and optionally Node.js."""
import argparse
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
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CASES = runpy.run_path(str(ROOT / "scripts/bench-backends.py"))["CASES"]
TARGETS = {"fields", "array", "fixed", "method"}
DRIVER = """
(function(){
    var start = Date.now(), warm = 0, samples = [];
    do { runCase(); warm++; } while (warm < 20 || Date.now() - start < 1000);
    for (var i = 0; i < 7; i++) {
        var begin = Date.now(), count = 0, elapsed;
        do {
            runCase();
            count++;
            elapsed = Date.now() - begin;
        } while (elapsed < 180);
        samples.push([elapsed, count]);
    }
    console.log(JSON.stringify(samples));
})();
"""


def program(source, expected):
    # Each current case ends with one call following the function declarations.
    definitions, _, call = source.rpartition("}")
    value = re.fullmatch(r"(?:Integer|Number)\((\d+(?:\.0)?)\)", expected)
    if not definitions or not call or not value:
        raise ValueError(f"Unsupported case {source}")
    return (definitions + "}\nfunction runCase(){if ((" + call + ") !== " + value[1] +
            ") throw new Error('bad result')}\n" + DRIVER)


def measure(engine, binary, path):
    if engine == "node":
        cmd = [binary, "-e", 'require("node:vm").runInThisContext('
               'require("node:fs").readFileSync(process.argv[1], "utf8"))', path]
    else:
        cmd = [binary, "--mode", "jit", "--max-steps", "120000000000", "run", path]
    out = subprocess.check_output(cmd, text=True, timeout=90)
    batches = json.loads(out.splitlines()[0])
    if len(batches) != 7 or any(ms < 180 or n < 1 for ms, n in batches):
        raise ValueError(f"Invalid sample from {engine}: {batches}")
    return dict(batches_ms_count=batches, median_ms=statistics.median(ms / n for ms, n in batches))


def counters(binary, source, expected):
    p = subprocess.run([binary, "--mode", "jit", "--jit-stats", "--max-steps", "30000000",
                        "eval", source], capture_output=True, text=True, timeout=30, check=True)
    if p.stdout.strip() != expected:
        raise ValueError(f"Unexpected result {p.stdout}")
    return {key: sum(map(int, re.findall(rf"\b{key}=(\d+)", p.stderr)))
            for key in ("region_entries", "region_iterations", "inlined_calls", "osr_entries")}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True, help="M29 release CLI with JIT")
    parser.add_argument("--candidate", type=Path, default=ROOT / "target/release/justscript")
    parser.add_argument("--node", help="optional Node.js executable")
    args = parser.parse_args()
    binaries = dict(baseline=args.baseline.resolve(), candidate=args.candidate.resolve())
    report = dict(platform=platform.platform(), results={})
    if hasattr(os, "sched_getaffinity"):
        report["affinity"] = sorted(os.sched_getaffinity(0))
    if args.node:
        binary = shutil.which(args.node)
        if not binary:
            parser.error(f"Cannot find {args.node}")
        binaries["node"] = Path(binary)
        report["node_v8"] = subprocess.check_output(
            [binary, "-p", "process.version+' / '+process.versions.v8"], text=True).strip()
    report["binary_sha256"] = {k: hashlib.sha256(v.read_bytes()).hexdigest()
                               for k, v in binaries.items()}
    with tempfile.TemporaryDirectory() as work:
        path = Path(work) / "case.js"
        order = list(binaries)
        for name, (source, expected) in CASES.items():
            stats = counters(binaries["candidate"], source, expected)
            if name in TARGETS and not stats["region_iterations"]:
                raise SystemExit(f"{name}: candidate did not enter a JIT region")
            path.write_text(program(source, expected))
            row = {key: measure(key, binaries[key], path) for key in order}
            row["one_shot_counters"] = stats
            row["time_saved_percent"] = round(
                100 * (1 - row["candidate"]["median_ms"] / row["baseline"]["median_ms"]), 2)
            report["results"][name] = row
            order = order[1:] + order[:1]
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
