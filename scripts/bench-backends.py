#!/usr/bin/env python3
"""Measure end-to-end CLI latency, including startup and JIT compilation."""
import argparse
import hashlib
import json
import platform
import statistics
import subprocess
import time
from pathlib import Path

CASES = {
    "numeric": ("function f(n){let s=0;for(let i=0;i<n;i++)s+=i;return s}f(400000)",
                "Number(79999800000.0)"),
    "fields": ("function f(n){let o={x:0};for(let i=0;i<n;i++)o.x=o.x+1;return o.x}f(300000)",
               "Integer(300000)"),
    "array": ("function f(n){let a=[0,1,2,3],s=0;for(let i=0;i<n;i++)s+=a[i&3];return s}f(300000)",
              "Integer(450000)"),
    "fixed": ("function add(a,b){return a+b}function f(n){let s=0;"
              "for(let i=0;i<n;i++)s=add(s,1);return s}f(200000)", "Integer(200000)"),
    "polymorphic": ("function inc(x){return x+1}function dec(x){return x-1}"
                    "function f(n){let s=42;for(let i=0;i<n;i++){let g=i&1?inc:dec;s=g(s)}"
                    "return s}f(200000)", "Integer(42)"),
    "closure": ("function make(x){return y=>x+y}function f(n){let a=make(1),b=make(2),s=0;"
                "for(let i=0;i<n;i++){let g=i&1?a:b;s=g(s)}return s}f(200000)", "Integer(300000)"),
    "method": ("class C{x=1;get(){return this.x}}function f(n){let o=new C(),s=0;"
               "for(let i=0;i<n;i++)s+=o.get();return s}f(100000)", "Integer(100000)"),
    "recursive": ("function fib(n){return n<2?n:fib(n-1)+fib(n-2)}fib(25)", "Integer(75025)"),
    "regexp": ("function f(n){let s=0;for(let i=0;i<n;i++)s+=/ab+c/.test('abbbc');return s}f(25000)",
               "Integer(25000)"),
}


def measure(binaries, mode, source, expected, samples, threshold=1):
    times = {name: [] for name in binaries}
    for i in range(samples + 1):
        order = list(binaries)
        if i % 2:
            order.reverse()
        for name in order:
            command = [binaries[name], "--mode", mode, "--jit-threshold", str(threshold),
                       "--max-steps", "30000000", "eval", source]
            start = time.perf_counter_ns()
            output = subprocess.check_output(command, text=True, timeout=60).strip()
            duration = (time.perf_counter_ns() - start) / 1e6
            if output != expected:
                raise SystemExit(f"{name} {mode} returned {output}, expected {expected}")
            if i:  # Warm the OS file cache with one untimed run per executable.
                times[name].append(round(duration, 3))
    medians = {key: statistics.median(values) for key, values in times.items()}
    result = {"median_ms": medians, "samples_ms": times}
    if "baseline" in medians:
        result["time_saved_percent"] = round(100 * (1 - medians["candidate"] / medians["baseline"]), 1)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, default=Path("target/release/justscript"))
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--samples", type=int, default=9)
    parser.add_argument("--jit-threshold", type=int, default=1)
    args = parser.parse_args()
    if args.jit_threshold < 1:
        parser.error("--jit-threshold must be positive")
    if args.samples < 1:
        parser.error("--samples must be positive")
    binaries = {"candidate": args.candidate.resolve()}
    if args.baseline:
        binaries["baseline"] = args.baseline.resolve()
    results = {}
    report = {"platform": platform.platform(), "samples": args.samples, "jit_threshold": args.jit_threshold,
              "binary_sha256": {k: hashlib.sha256(v.read_bytes()).hexdigest() for k, v in binaries.items()},
              "results": results}
    for name, (source, expected) in CASES.items():
        results[name] = {mode: measure(binaries, mode, source, expected, args.samples, args.jit_threshold)
                         for mode in ("interpret", "jit")}
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
