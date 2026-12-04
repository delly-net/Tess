#!/usr/bin/env python3
"""Call tess_clib_add through ctypes.

The library is built from Tess source by compiler-tess (`build --lib`), so the
export uses the Tess cdylib ABI: it returns a TessStatus and writes the result
through a pointer. `Int` maps to `int64_t`, and overflow panics (status 1)
instead of wrapping.

Usage:
    python add_demo.py [path-to-library]
    TESS_CLIB_LIB=/path/to/tess_clib.so python add_demo.py

Exit code is 0 only when every case matches the expected result.
"""

from __future__ import annotations

import ctypes
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

CASES = [
    (2, 3, 5),
    (-4, 4, 0),
    (0, 0, 0),
]

# Tess checks integer overflow; INT64_MAX + 1 panics and maps to status 1.
OVERFLOW_CASE = (2**63 - 1, 1, 1)


def default_library() -> Path:
    if sys.platform == "win32":
        name = "tess_clib.dll"
    elif sys.platform == "darwin":
        name = "tess_clib.dylib"
    else:
        name = "tess_clib.so"
    return ROOT / "build" / "tess_clib" / name


def load_add(path: Path):
    if not path.is_file():
        raise SystemExit(
            f"error: library not found: {path}\n"
            "build it first: demo/clib/build.ps1 (Windows) or demo/clib/build.sh (Unix)"
        )
    loader = ctypes.WinDLL if sys.platform == "win32" else ctypes.CDLL
    library = loader(str(path))
    add = library.tess_clib_add
    add.argtypes = [ctypes.c_int64, ctypes.c_int64, ctypes.POINTER(ctypes.c_int64)]
    add.restype = ctypes.c_int32
    return add


def main(argv: list[str]) -> int:
    raw = argv[1] if len(argv) > 1 else os.environ.get("TESS_CLIB_LIB")
    path = Path(raw).resolve() if raw else default_library().resolve()
    add = load_add(path)

    failures = 0
    for a, b, expected in CASES:
        result = ctypes.c_int64(0)
        status = add(a, b, ctypes.byref(result))
        ok = status == 0 and result.value == expected
        print(
            f"tess_clib_add({a}, {b}) = {result.value}  {'OK' if ok else 'FAIL'}"
        )
        failures += 0 if ok else 1

    a, b, expected_status = OVERFLOW_CASE
    result = ctypes.c_int64(0)
    status = add(a, b, ctypes.byref(result))
    ok = status == expected_status
    print(
        f"tess_clib_add({a}, {b}) -> status {status} (panic: overflow)  "
        f"{'OK' if ok else 'FAIL'}"
    )
    failures += 0 if ok else 1

    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
