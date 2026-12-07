#!/usr/bin/env python3
"""M11 consumer fixture: borrowed struct and slice parameters via ctypes.

Usage: python cdylib_consumer_struct.py <path-to-point-library>

Replaces the removed C consumer (v0.5 M24). Covers borrowed ``&Point`` and
``TessSliceView`` parameters plus a 10^5 slice round-trip loop.
"""

import ctypes
import sys


class TessSliceView(ctypes.Structure):
    _fields_ = [
        ("data", ctypes.POINTER(ctypes.c_int64)),
        ("len", ctypes.c_int64),
    ]


class Point(ctypes.Structure):
    _fields_ = [
        ("x", ctypes.c_int64),
        ("y", ctypes.c_int64),
    ]


def main() -> int:
    if len(sys.argv) != 2:
        sys.stderr.write("usage: cdylib_consumer_struct.py <library>\n")
        return 2

    path = sys.argv[1]
    if sys.platform == "win32":
        library = ctypes.WinDLL(path)
    else:
        library = ctypes.CDLL(path)

    status = ctypes.c_int32

    library.tess_point_sum.argtypes = [
        ctypes.POINTER(Point),
        ctypes.POINTER(ctypes.c_int64),
    ]
    library.tess_point_sum.restype = status

    library.tess_point_sum_slice.argtypes = [
        TessSliceView,
        ctypes.POINTER(ctypes.c_int64),
    ]
    library.tess_point_sum_slice.restype = status

    point = Point(2, 3)
    result = ctypes.c_int64(0)
    if library.tess_point_sum(ctypes.byref(point), ctypes.byref(result)) != 0:
        raise AssertionError("tess_point_sum status")
    if result.value != 5:
        raise AssertionError("tess_point_sum result")

    values = (ctypes.c_int64 * 3)(4, 5, 6)
    view = TessSliceView(values, 3)
    if library.tess_point_sum_slice(view, ctypes.byref(result)) != 0:
        raise AssertionError("tess_point_sum_slice status")
    if result.value != 15:
        raise AssertionError("tess_point_sum_slice result")

    for _ in range(100000):
        if library.tess_point_sum_slice(view, ctypes.byref(result)) != 0:
            raise AssertionError("slice loop status")
        if result.value != 15:
            raise AssertionError("slice loop result")

    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except AssertionError as error:
        sys.stderr.write("python struct consumer failed: %s\n" % (error,))
        sys.exit(1)
