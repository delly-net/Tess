#!/usr/bin/env python3
"""M22F/M22S shared-object probes (replace the removed C consumers).

Usage:
  python shared_probe.py exports  <library>
  python shared_probe.py marker   <library>
  python shared_probe.py dynprobe <library>
  python shared_probe.py lazy     <library>
"""

import ctypes
import os
import sys


def load(path, lazy=False):
    if sys.platform == "win32":
        return ctypes.WinDLL(path)
    mode = os.RTLD_LAZY if lazy else os.RTLD_NOW
    return ctypes.CDLL(path, mode=mode | os.RTLD_LOCAL)


def probe_exports(library):
    add = library.tess_fn_add
    add.argtypes = [ctypes.c_long, ctypes.c_long]
    add.restype = ctypes.c_long
    print("RESULT %d" % (add(20, 22),))
    try:
        library.tess_fn_secret
    except AttributeError:
        print("HIDDEN missing")
    else:
        print("HIDDEN visible")
        raise AssertionError("tess_fn_secret must stay hidden")


def probe_marker(library):
    slot = ctypes.c_void_p.in_dll(library, "marker_slot")
    function = ctypes.cast(library.tess_fn_marker, ctypes.c_void_p)
    print("MATCH %s" % ("yes" if slot.value == function.value else "no",))


def probe_dynprobe(library):
    probe = library.tess_fn_dynprobe
    probe.argtypes = []
    probe.restype = ctypes.c_long
    print("RESULT %d" % (probe(),))


def probe_lazy(library):
    fn = library.lazy_add
    fn.argtypes = []
    fn.restype = ctypes.c_int
    if fn() != 42:
        raise AssertionError("lazy_add result")


def main() -> int:
    if len(sys.argv) != 3:
        sys.stderr.write(
            "usage: shared_probe.py <exports|marker|dynprobe|lazy> <library>\n"
        )
        return 2
    mode, path = sys.argv[1], sys.argv[2]
    library = load(path, lazy=(mode == "lazy"))
    if mode == "exports":
        probe_exports(library)
    elif mode == "marker":
        probe_marker(library)
    elif mode == "dynprobe":
        probe_dynprobe(library)
    elif mode == "lazy":
        probe_lazy(library)
    else:
        sys.stderr.write("unknown probe mode: %s\n" % (mode,))
        return 2
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except AssertionError as error:
        sys.stderr.write("shared probe failed: %s\n" % (error,))
        sys.exit(1)
