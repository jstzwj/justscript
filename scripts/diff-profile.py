#!/usr/bin/env python3
"""Transition-matrix diff between two js-test262 runtime JSON profiles.

Each profile's `results` is a list of `{path, variant, outcome:{status}}`.
Builds a (normalized-path, variant) -> status map for each, then reports the
per-(path,variant) transition counts over the UNION of both key sets
(baseline-only entries are NOT dropped). Optionally restricts to a sub-path
(`--dir built-ins/Number`) and/or reports a per-family breakdown.

Exit status is non-zero (1) if any in-scope regression is detected:
  pass -> fail, pass -> incomplete, pass -> skip, a baseline entry absent from
  new (GONE), or any duplicate (path, variant) row in either profile.
Useful as an acceptance gate.

Usage:
  scripts/diff-profile.py BASELINE.json NEW.json [--dir SUB] [--by-family]
"""
import argparse
import collections
import json
import sys


def norm_path(p: str) -> str:
    i = p.find("/test/")
    return p[i + 6 :] if i >= 0 else p  # keep the suffix after "/test/"


def load(path: str):
    """Return ``(map, duplicate_count)``. A duplicate ``(path, variant)`` makes
    the profile ambiguous (which row wins?), so the caller FAILS the gate on a
    non-zero count rather than silently picking the last row — a silent
    last-wins would let a profile/runner bug hide real regressions."""
    data = json.load(open(path))
    results = data["results"] if isinstance(data, dict) else data
    m = {}
    seen = set()
    dups = 0
    for e in results:
        key = (norm_path(e["path"]), e.get("variant", ""))
        if key in seen:
            print(f"WARN: duplicate (path, variant): {key}", file=sys.stderr)
            dups += 1
        seen.add(key)
        m[key] = e["outcome"]["status"]
    return m, dups


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("baseline")
    ap.add_argument("new")
    ap.add_argument("--dir", default="", help="restrict to entries whose path contains this substring")
    ap.add_argument("--by-family", action="store_true", help="per top-level-family breakdown")
    ap.add_argument("--show-flips", default="0", help="print up to N examples of each flip kind")
    args = ap.parse_args()

    base, base_dups = load(args.baseline)
    new, new_dups = load(args.new)
    # A profile with duplicate (path, variant) rows is ambiguous; the gate
    # cannot be trusted, so fail fast instead of last-wins.
    if base_dups or new_dups:
        print(
            f"FAIL: duplicate (path, variant) rows — baseline {base_dups}, "
            f"new {new_dups}. The profile is ambiguous; aborting the gate.",
            file=sys.stderr,
        )
        return 1

    sub = args.dir
    # UNION: baseline-only keys must enter the loop too, else a vanished test
    # is reported as 0 baseline-only.
    keys = set(base) | set(new)
    if sub:
        keys = {k for k in keys if sub in ("/" + k[0]) or sub in k[0]}

    trans = collections.Counter()
    base_only = collections.Counter()  # in baseline, absent in new
    new_only = collections.Counter()
    for k in sorted(keys):
        b = base.get(k)
        n = new.get(k)
        if b is None:
            new_only[n] += 1
            trans[("NEW", n)] += 1
        elif n is None:
            base_only[b] += 1
            trans[(b, "GONE")] += 1
        else:
            trans[(b, n)] += 1

    def status_counts(m):
        c = collections.Counter()
        for k in keys:
            if k in m:
                c[m[k]] += 1
        return c

    bc = status_counts(base)
    nc = status_counts(new)
    print(f"baseline (in-scope): {dict(bc)}")
    print(f"new      (in-scope): {dict(nc)}")
    print(f"entries in baseline only: {sum(base_only.values())} ; new only: {sum(new_only.values())}")
    print()
    print("transition matrix (before -> after):")
    for (b, n), cnt in sorted(trans.items()):
        flag = ""
        if b == "pass" and n == "fail":
            flag = "   <<< REGRESSION"
        elif b == "pass" and n == "incomplete":
            flag = "   <<< REGRESSION (pass->incomplete)"
        elif b == "pass" and n == "skip":
            flag = "   <<< REGRESSION (pass->skip)"
        elif b == "fail" and n == "pass":
            flag = "   +++ fixed"
        print(f"  {b:10s} -> {n:10s} : {cnt:6d}{flag}")

    if args.show_flips.isdigit() and int(args.show_flips) > 0:
        nshow = int(args.show_flips)
        for kind, label in [
            (("pass", "fail"), "REGRESSIONS (pass->fail)"),
            (("pass", "incomplete"), "REGRESSIONS (pass->incomplete)"),
            (("pass", "skip"), "REGRESSIONS (pass->skip)"),
            (("fail", "pass"), "FIXES (fail->pass)"),
        ]:
            examples = [k for k in sorted(keys) if (base.get(k), new.get(k)) == kind]
            print(f"\n{label} (first {nshow}):")
            for k in examples[:nshow]:
                print(f"  {k[1]:8s} {k[0]}")

    if args.by_family:
        print("\nper-family status (new profile):")
        fam = collections.Counter()
        fam_trans = collections.defaultdict(collections.Counter)
        for k in keys:
            rel = k[0]
            top = rel.split("/")[0]
            subfam = "/".join(rel.split("/")[:2]) if top == "built-ins" else top
            n = new.get(k)
            fam[subfam] += 1
            if n:
                fam_trans[subfam][n] += 1
        for f, total in sorted(fam.items()):
            sc = dict(fam_trans[f])
            print(f"  {f:40s} total={total:5d} {sc}")

    # Acceptance gate: regressions (pass->fail/incomplete/skip) or vanished
    # baseline entries are non-zero. pass->skip counts because a runner/harness
    # that newly SKIPS a previously-executed test would otherwise hide it.
    regressions = (
        trans[("pass", "fail")]
        + trans[("pass", "incomplete")]
        + trans[("pass", "skip")]
    )
    gone = sum(v for (b, n), v in trans.items() if n == "GONE")
    if regressions or gone:
        print(
            f"\nFAIL: {regressions} regression(s), {gone} baseline-only/gone entry/entries.",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
