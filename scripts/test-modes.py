#!/usr/bin/env python3
"""Compile each classic script and link it into the three-mode Rust test."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

# Each row gives source, completion (or exception and position) and the final
# global counter. -1 means no counter should have been installed.
CASES = {
    "arithmetic": ("40+2", "number:42", -1),
    "signed-zero": ("-0", "number:-0", -1),
    "nan": ("0/0", "number:NaN", -1),
    "overflow": ("2147483647 + 1", "number:2147483648", -1),
    "string": ('"4"+2', "string:[52, 50]", -1),
    "utf16": (r'"\uD800"+"a"', "string:[55296, 97]", -1),
    "bigint": ("41n+1n", "bigint:42", -1),
    "nullish": ("null ?? 42", "number:42", -1),
    "branch": ("var hits=0; false && hits++; hits===0", "Boolean(true)", 0),
    "loop": ("var hits=0; for(let i=0;i<7;i++) hits+=i; hits*2", "number:42", 21),
    "throw": ("var hits=0; hits++;\n1n+2; hits++;", "TypeError:2:1", 1),
    "tdz": ("var hits=5;\nx; let x=1;", "ReferenceError:2:1", 5),
}


def main():
    subprocess.run(["cargo", "build", "--locked", "-p", "js-cli", "--features", "aot"], check=True)
    cli = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "debug/justscript"
    with tempfile.TemporaryDirectory() as tmp:
        for name, (source, expected, hits) in CASES.items():
            # Cargo tracks link arguments by name, so each object has a unique path.
            obj = Path(tmp).resolve() / f"{name}.o"
            (obj.parent / "case.js").write_text(source, encoding="utf-8")
            subprocess.run([cli, "--mode", "aot", "run", "case.js", "-o", obj],
                           cwd=tmp, check=True)
            build = subprocess.run([
                "cargo", "rustc", "--locked", "-p", "js-engine", "--features", "jit,aot",
                "--test", "modes", "--message-format=json-render-diagnostics", "--",
                "--cfg", "justscript_linked", "-C", f"link-arg={obj}",
            ], stdout=subprocess.PIPE, text=True, check=True)
            artifacts = (json.loads(line) for line in build.stdout.splitlines())
            binary, = [a["executable"] for a in artifacts if a.get("executable")
                       and a["target"]["name"] == "modes"]
            test = subprocess.run(
                [binary, "--exact", "linked_script_matches_both_vm_modes"],
                cwd=tmp, stdout=subprocess.PIPE, text=True, timeout=30,
                env=dict(os.environ, EXPECTED_RESULT=expected, EXPECTED_HITS=str(hits)),
            )
            if test.returncode or "test result: ok. 1 passed" not in test.stdout:
                raise SystemExit(f"{name} failed or did not run\n{test.stdout}")
            print(f"{name}: {expected}, hits={hits}", flush=True)


if __name__ == "__main__":
    main()
