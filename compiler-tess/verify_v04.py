#!/usr/bin/env python3
"""v0.4 bootstrap parity check (M13-M17).

Compares the bootstrap compiler's module-graph behaviour with the Rust
reference compiler on the shared `compiler/tests/v04_fixtures` corpus:

  * diagnostics: (code, file basename, 1-based line, column) must match;
  * `ok/*` programs must run with the expected stdout;
  * standard-library roots, `E3009` ambiguity and `tess stdlib` must agree;
  * `--stdlib-dir` must override `TESS_STDLIB` rather than merge with it.

Run from compiler-tess/verify.sh after build.sh.
"""

import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
FIXTURES = os.path.join(ROOT, "compiler", "tests", "v04_fixtures")
TESSC = os.path.join(ROOT, "compiler", "target", "debug",
                     "tessc.exe" if os.name == "nt" else "tessc")
TESS = os.path.join(HERE, "build", "tess.exe" if os.name == "nt" else "tess")
ROOT_A = os.path.join(FIXTURES, "stdlib", "root_a")
ROOT_B = os.path.join(FIXTURES, "stdlib", "root_b")
STDLIB_MAIN = os.path.join(FIXTURES, "stdlib", "main")

failures = []


def run(cmd, env=None):
    merged = dict(os.environ)
    if env:
        merged.update(env)
    return subprocess.run(cmd, capture_output=True, text=True, env=merged)


def diagnostics(exe, path, extra=None):
    cmd = [exe, "check", "--diagnostics=json"]
    if extra:
        cmd += extra
    cmd.append(path)
    out = run(cmd)
    rows = []
    for line in out.stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        doc = json.loads(line)
        span = doc.get("span", {})
        name = (span.get("file") or "").replace("\\", "/").rsplit("/", 1)[-1]
        rows.append((doc.get("code"), name,
                     span.get("start", {}).get("line"),
                     span.get("start", {}).get("column")))
    return sorted(rows)


def check_diagnostics(path, extra=None):
    rust = diagnostics(TESSC, path, extra)
    boot = diagnostics(TESS, path, extra)
    if rust != boot:
        failures.append("diagnostics differ for %s\n  rust: %s\n  tess: %s"
                        % (path, rust, boot))


def main():
    for name in ("tessc",):
        if not os.path.exists(TESSC):
            sys.stderr.write("missing reference compiler: %s\n" % TESSC)
            return 2
    if not os.path.exists(TESS):
        sys.stderr.write("missing bootstrap compiler: %s\n" % TESS)
        return 2

    # Relative-path file imports: diagnostics parity.
    ok_root = os.path.join(FIXTURES, "ok")
    err_root = os.path.join(FIXTURES, "err")
    for group, needles in ((ok_root, ("main.tess",)),
                           (err_root, ("main.tess", "usemod.tess"))):
        for entry in sorted(os.listdir(group)):
            for needle in needles:
                path = os.path.join(group, entry, needle)
                if os.path.exists(path):
                    check_diagnostics(path)

    # Standard-library roots (M17): diagnostics parity.
    stdlib_args = ["--stdlib-dir", ROOT_A, "--stdlib-dir", ROOT_B]
    for entry in sorted(os.listdir(STDLIB_MAIN)):
        path = os.path.join(STDLIB_MAIN, entry)
        check_diagnostics(path, stdlib_args)

    # Expected runtime output for the multi-file `ok` programs.
    expected = {
        "basic": "hello, Tess\n",
        "types": "20 7 5 1\n",
        "diamond": "6 7\n",
        "aliases": "10\n",
    }
    for name, want in expected.items():
        path = os.path.join(ok_root, name, "main.tess")
        out = run([TESS, "run", path])
        if out.returncode != 0 or out.stdout.replace("\r\n", "\n") != want:
            failures.append("run %s: exit=%d stdout=%r want %r\n%s"
                            % (name, out.returncode, out.stdout, want,
                               out.stderr[-400:]))

    # `tess stdlib` and CLI-over-env precedence.
    out = run([TESS, "stdlib", "--stdlib-dir", ROOT_A, "--stdlib-dir", ROOT_B])
    if out.returncode != 0 or "stdlib roots (2):" not in out.stdout:
        failures.append("tess stdlib roots: %r" % out.stdout)

    out = run([TESS, "stdlib", "--stdlib-dir", ROOT_A, "--stdlib-dir", ROOT_B,
               "std::fs"])
    if out.returncode != 0 or "builtin" not in out.stdout:
        failures.append("tess stdlib std::fs: %r" % out.stdout)

    out = run([TESS, "stdlib", "--stdlib-dir", ROOT_A, "--stdlib-dir", ROOT_B,
               "std::dup"])
    if out.returncode != 1 or "ambiguous" not in out.stdout:
        failures.append("tess stdlib std::dup: %r" % out.stdout)

    env = {"TESS_STDLIB": ROOT_B}
    out = run([TESS, "stdlib", "--stdlib-dir", ROOT_A, "std::dup"], env=env)
    if out.returncode != 0 or "root_a" not in out.stdout.replace("\\", "/"):
        failures.append("CLI should replace TESS_STDLIB: %r" % out.stdout)

    if failures:
        for failure in failures:
            sys.stderr.write(failure + "\n")
        return 1
    print("v0.4 bootstrap parity: diagnostics, run output and stdlib agree")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
