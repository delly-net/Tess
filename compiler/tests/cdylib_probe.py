#!/usr/bin/env python3
"""M22G cdylib probe (replaces the removed C consumer).

Usage: python cdylib_probe.py <math|point> <library>
"""

import ctypes
import sys


class TessStrView(ctypes.Structure):
    _fields_ = [
        ("data", ctypes.POINTER(ctypes.c_uint8)),
        ("len", ctypes.c_int64),
    ]


class TessSliceView(ctypes.Structure):
    _fields_ = [
        ("data", ctypes.POINTER(ctypes.c_int64)),
        ("len", ctypes.c_int64),
    ]


class Point(ctypes.Structure):
    _fields_ = [("x", ctypes.c_int64), ("y", ctypes.c_int64)]


def load(path):
    return ctypes.WinDLL(path) if sys.platform == "win32" else ctypes.CDLL(path)


def probe_math(library):
    status = ctypes.c_int32

    library.tess_math_add.argtypes = [
        ctypes.c_int64,
        ctypes.c_int64,
        ctypes.POINTER(ctypes.c_int64),
    ]
    library.tess_math_add.restype = status
    library.tess_math_greet.argtypes = [
        TessStrView,
        ctypes.POINTER(ctypes.c_void_p),
    ]
    library.tess_math_greet.restype = status
    library.tess_math_always_ok.argtypes = [
        ctypes.c_int64,
        ctypes.POINTER(ctypes.c_int64),
    ]
    library.tess_math_always_ok.restype = status
    library.tess_math_always_err.argtypes = [ctypes.POINTER(ctypes.c_int64)]
    library.tess_math_always_err.restype = status
    library.tess_math_boom.argtypes = [ctypes.POINTER(ctypes.c_int64)]
    library.tess_math_boom.restype = status
    library.tess_abi_version.argtypes = []
    library.tess_abi_version.restype = ctypes.c_uint32
    library.tess_abi_info.argtypes = []
    library.tess_abi_info.restype = TessStrView
    library.tess_abi_last_error.argtypes = []
    library.tess_abi_last_error.restype = TessStrView
    library.tess_abi_string_view.argtypes = [ctypes.c_void_p]
    library.tess_abi_string_view.restype = TessStrView
    library.tess_abi_string_release.argtypes = [ctypes.c_void_p]
    library.tess_abi_string_release.restype = None

    # Internal Tess functions and runtime members must stay hidden.
    for hidden in ("tess_fn_add", "tess_str_new"):
        try:
            getattr(library, hidden)
        except AttributeError:
            pass
        else:
            raise AssertionError("internal symbol exported: %s" % (hidden,))

    result = ctypes.c_int64(0)
    if library.tess_math_add(2, 3, ctypes.byref(result)) != 0 or result.value != 5:
        raise AssertionError("tess_math_add")

    name_bytes = b"abc"
    name_buffer = (ctypes.c_uint8 * len(name_bytes)).from_buffer_copy(name_bytes)
    text = ctypes.c_void_p()
    if library.tess_math_greet(TessStrView(name_buffer, 3), ctypes.byref(text)) != 0:
        raise AssertionError("tess_math_greet status")
    view = library.tess_abi_string_view(text)
    greeting = bytes(bytearray(view.data[i] for i in range(view.len)))
    library.tess_abi_string_release(text)
    if greeting != b"Hello, 3!":
        raise AssertionError("greet bytes: %r" % (greeting,))

    if (
        library.tess_math_always_ok(42, ctypes.byref(result)) != 0
        or result.value != 42
    ):
        raise AssertionError("tess_math_always_ok")
    if library.tess_math_always_err(ctypes.byref(result)) != 3:
        raise AssertionError("tess_math_always_err")
    if library.tess_abi_last_error().len == 0:
        raise AssertionError("tess_abi_last_error")
    if library.tess_math_boom(ctypes.byref(result)) != 1:
        raise AssertionError("tess_math_boom")
    if library.tess_abi_version() != 1:
        raise AssertionError("tess_abi_version")

    info = library.tess_abi_info()
    payload = bytes(bytearray(info.data[i] for i in range(info.len)))
    if not payload or b"t" not in payload:
        raise AssertionError("tess_abi_info payload")


def probe_point(library):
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

    point = Point(20, 22)
    result = ctypes.c_int64(0)
    if library.tess_point_sum(ctypes.byref(point), ctypes.byref(result)) != 0:
        raise AssertionError("tess_point_sum status")
    if result.value != 42:
        raise AssertionError("tess_point_sum result")

    items = (ctypes.c_int64 * 4)(1, 2, 3, 4)
    if (
        library.tess_point_sum_slice(
            TessSliceView(items, 4), ctypes.byref(result)
        )
        != 0
    ):
        raise AssertionError("tess_point_sum_slice status")
    if result.value != 10:
        raise AssertionError("tess_point_sum_slice result")


def main() -> int:
    if len(sys.argv) != 3:
        sys.stderr.write("usage: cdylib_probe.py <math|point> <library>\n")
        return 2
    mode, path = sys.argv[1], sys.argv[2]
    library = load(path)
    if mode == "math":
        probe_math(library)
    elif mode == "point":
        probe_point(library)
    else:
        sys.stderr.write("unknown probe mode: %s\n" % (mode,))
        return 2
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except AssertionError as error:
        sys.stderr.write("cdylib probe failed: %s\n" % (error,))
        sys.exit(1)
