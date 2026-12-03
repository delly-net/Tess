#!/usr/bin/env python3
"""M11 consumer fixture: exercise a Tess cdylib through Python ``ctypes``.

Usage: python cdylib_consumer.py <path-to-math-library>

Covers scalar exports, borrowed strings, ownership of returned strings,
structured errors, the panic boundary and a 10^5 string round-trip loop.
Exits non-zero on the first failed assertion.
"""

import ctypes
import sys


class TessStrView(ctypes.Structure):
    _fields_ = [
        ("data", ctypes.POINTER(ctypes.c_uint8)),
        ("len", ctypes.c_int64),
    ]


def main() -> int:
    if len(sys.argv) != 2:
        sys.stderr.write("usage: cdylib_consumer.py <library>\n")
        return 2

    path = sys.argv[1]
    if sys.platform == "win32":
        library = ctypes.WinDLL(path)
    else:
        library = ctypes.CDLL(path)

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

    library.tess_math_always_err.argtypes = [ctypes.POINTER(ctypes.c_int64)]
    library.tess_math_always_err.restype = status

    library.tess_math_boom.argtypes = [ctypes.POINTER(ctypes.c_int64)]
    library.tess_math_boom.restype = status

    library.tess_abi_version.argtypes = []
    library.tess_abi_version.restype = ctypes.c_uint32

    library.tess_abi_string_view.argtypes = [ctypes.c_void_p]
    library.tess_abi_string_view.restype = TessStrView

    library.tess_abi_string_release.argtypes = [ctypes.c_void_p]
    library.tess_abi_string_release.restype = None

    library.tess_abi_last_error.argtypes = []
    library.tess_abi_last_error.restype = TessStrView

    result = ctypes.c_int64(0)
    if library.tess_math_add(2, 3, ctypes.byref(result)) != 0 or result.value != 5:
        raise AssertionError("tess_math_add")

    name_bytes = b"abc"
    name_buffer = (ctypes.c_uint8 * len(name_bytes)).from_buffer_copy(name_bytes)
    name = TessStrView(name_buffer, len(name_bytes))
    text = ctypes.c_void_p()
    if library.tess_math_greet(name, ctypes.byref(text)) != 0:
        raise AssertionError("tess_math_greet status")
    view = library.tess_abi_string_view(text)
    if view.len != 9:
        raise AssertionError("tess_abi_string_view length")
    greeting = bytes(bytearray(view.data[i] for i in range(view.len)))
    if greeting != b"Hello, 3!":
        raise AssertionError("tess_abi_string_view bytes: %r" % (greeting,))
    library.tess_abi_string_release(text)

    if library.tess_math_always_err(ctypes.byref(result)) != 3:
        raise AssertionError("tess_math_always_err status")
    if library.tess_abi_last_error().len == 0:
        raise AssertionError("tess_abi_last_error empty")

    if library.tess_math_boom(ctypes.byref(result)) != 1:
        raise AssertionError("panic boundary status")

    if library.tess_abi_version() != 1:
        raise AssertionError("tess_abi_version")

    for _ in range(100000):
        loop_text = ctypes.c_void_p()
        if library.tess_math_greet(name, ctypes.byref(loop_text)) != 0:
            raise AssertionError("loop greet status")
        loop_view = library.tess_abi_string_view(loop_text)
        if loop_view.len != 9:
            raise AssertionError("loop view length")
        library.tess_abi_string_release(loop_text)

    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except AssertionError as error:
        sys.stderr.write("python consumer failed: %s\n" % (error,))
        sys.exit(1)
