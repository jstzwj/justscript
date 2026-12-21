#!/usr/bin/env python3
"""Measure Linux peak RSS for distinct submissions to a single JustScript realm."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import statistics
import subprocess
import tempfile


def run(binary, mode, count, workload):
    # Keep the input in a file to avoid timing Python's submission generation.
    with tempfile.TemporaryDirectory() as folder:
        source = Path(folder) / "input"
        report = Path(folder) / "time"
        with source.open("w") as output:
            for i in range(count):
                print(workload, "//", i, "a" * 1024, file=output)
        with source.open() as stream:
            result = subprocess.run(
                ["/usr/bin/time", "-f", "%M", "-o", report, binary,
                 "--mode", mode, "--jit-threshold", "1", "repl"],
                stdin=stream, capture_output=True, text=True, check=True, timeout=300)
        if result.stdout != "42\n" * count or result.stderr:
            raise SystemExit(f"unexpected {mode} output from {binary}: {result.stderr[:240]}")
        return int(report.read_text())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, default=Path("target/release/justscript"))
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--counts", nargs="+", type=int, default=[1000, 8000])
    parser.add_argument("--samples", type=int, default=3)
    parser.add_argument("--closures", action="store_true",
                        help="create a temporary closure in each submission")
    args = parser.parse_args()
    if min(args.counts + [args.samples]) < 1:
        parser.error("counts and samples must be positive")
    binaries = {"candidate": args.candidate.resolve()}
    if args.baseline:
        binaries["baseline"] = args.baseline.resolve()
    source = "((n)=>()=>n+2)(40)()" if args.closures else "40+2"
    rows = []
    for mode in ["interpret", "jit"]:
        for count in args.counts:
            samples = {key: [] for key in binaries}
            for i in range(args.samples):
                for key in list(binaries)[::1 if i % 2 == 0 else -1]:
                    samples[key].append(run(binaries[key], mode, count, source))
            rows.append({"mode": mode, "submissions": count, "peak_kib": samples,
                         "median_kib": {key: statistics.median(values)
                                        for key, values in samples.items()}})
    print(json.dumps({"platform": platform.platform(), "source": source, "results": rows,
                      "binary_sha256": {name: hashlib.sha256(path.read_bytes()).hexdigest()
                                        for name, path in binaries.items()}}, indent=2))


if __name__ == "__main__":
    main()
