#!/usr/bin/env sh
# Build the Tess cdylib demo on Linux/macOS:
#   build/tess_clib/tess_clib.so    (Linux)
#   build/tess_clib/tess_clib.dylib (macOS)
#
# The library is written in Tess (src/add.tess) and compiled by the repository's
# self-hosted compiler. No C source is compiled here.
#
# Usage: ./build.sh [--clean]
# Compiler selection: $TESS_EXE / $TESS, then compiler-tess/build/tess
# (or tess.exe under MSYS).
set -eu

cd "$(dirname "$0")"
root=$(pwd)
repo=$(CDPATH= cd "$root/../.." && pwd)

clean=0
for arg in "$@"; do
    case "$arg" in
        --clean) clean=1 ;;
        -h|--help)
            echo "usage: $0 [--clean]"
            exit 0
            ;;
        *)
            echo "error: unknown argument: $arg" >&2
            exit 2
            ;;
    esac
done

tess_bin="${TESS_EXE:-${TESS:-}}"
if [ -z "$tess_bin" ]; then
    for candidate in "$repo/compiler-tess/build/tess" "$repo/compiler-tess/build/tess.exe"; do
        if [ -x "$candidate" ]; then
            tess_bin="$candidate"
            break
        fi
    done
fi
if [ -z "$tess_bin" ]; then
    echo "error: Tess compiler not found; build it first: compiler-tess/build.sh (or set TESS_EXE)" >&2
    exit 2
fi
if [ ! -x "$tess_bin" ]; then
    echo "error: Tess compiler is not executable: $tess_bin" >&2
    exit 2
fi

# Always start from a clean directory. compiler-tess 0.4.2 leaves a stray
# "<package> " directory when `-o` already exists (its cmd mkdir helper adds a
# trailing space, then falls back to mkdir -p). Building into a non-existent
# directory avoids that and keeps --clean/rebuilds reliable.
if [ -d build ]; then
    rm -rf build
fi

"$tess_bin" build --lib --manifest tess.toml -o build

case "$(uname -s)" in
    Darwin) output="build/tess_clib/tess_clib.dylib" ;;
    *)      output="build/tess_clib/tess_clib.so" ;;
esac

echo "built $output with $tess_bin"
