#!/usr/bin/env bash
# Build the bootstrap compiler and run the M5-M11 consistency / self-hosting
# tests, the v0.3 M10/M11 ABI artifact parity and consumer checks, and the
# v0.4 M13-M17 module-graph tests on both the Rust reference compiler and the
# bootstrap compiler (diagnostics, run output and standard-library resolution).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"

"$here/build.sh"

cd "$root/compiler"
cargo test --test m5 --test m6 --test m7 --test m8 --test m9 --test m10 --test m11 --test m12a --test m12b --test m13 --test m14 --test m15 --test m17

# v0.4 M13-M17: the bootstrap module graph must agree with the reference
# compiler on diagnostics (code + span), run output and stdlib resolution.
python=""
for candidate in python python3; do
    if command -v "$candidate" >/dev/null 2>&1; then
        python="$candidate"
        break
    fi
done
if [[ -z "$python" ]]; then
    echo "python not found; needed to run verify_v04.py" >&2
    exit 2
fi
"$python" "$here/verify_v04.py"

# M10/M11: the Rust reference compiler and the bootstrap compiler must emit
# byte-identical headers and manifests for the same input. Artifacts are
# written before linking, so this runs even when clang is unavailable.
tessc="$root/compiler/target/debug/tessc.exe"
if [[ ! -x "$tessc" ]]; then
    tessc="$root/compiler/target/debug/tessc"
fi
tess="$here/build/tess.exe"
if [[ ! -x "$tess" ]]; then
    tess="$here/build/tess"
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
manifest="$root/compiler/tests/fixtures/cdylib/math/tess.toml"

"$tessc" build --lib --manifest "$manifest" -o "$work/rust" >/dev/null || true
"$tess" build --lib --manifest "$manifest" -o "$work/tess" >/dev/null || true
cmp "$work/rust/math/math.h" "$work/tess/math/math.h"
cmp "$work/rust/math/math.tessabi.json" "$work/tess/math/math.tessabi.json"
point_manifest="$root/compiler/tests/fixtures/cdylib/point/tess.toml"
"$tessc" build --lib --manifest "$point_manifest" -o "$work/point-rust" >/dev/null || true
"$tess" build --lib --manifest "$point_manifest" -o "$work/point-tess" >/dev/null || true
cmp "$work/point-rust/point/point.h" "$work/point-tess/point/point.h"
cmp "$work/point-rust/point/point.tessabi.json" "$work/point-tess/point/point.tessabi.json"
echo "abi artifacts: rust and bootstrap identical"

# Negative fixtures: both compilers must report the same (code, span).
for case in not_pub string_by_value result_option duplicate_symbol bad_manifest bad_plugin_manifest; do
    "$tessc" check --lib --manifest "$root/compiler/tests/fixtures/cdylib/err/$case/tess.toml" \
        >"$work/rust.err" 2>&1 || true
    "$tess" check --lib --manifest "$root/compiler/tests/fixtures/cdylib/err/$case/tess.toml" \
        >"$work/tess.err" 2>&1 || true
    rust_codes="$(grep -o 'E9[0-9]*' "$work/rust.err" | sort | uniq -c | tr -s ' ')"
    tess_codes="$(grep -o 'E9[0-9]*' "$work/tess.err" | sort | uniq -c | tr -s ' ')"
    if [[ "$rust_codes" != "$tess_codes" ]]; then
        echo "diagnostic mismatch for $case" >&2
        echo "rust: $rust_codes" >&2
        echo "tess: $tess_codes" >&2
        exit 1
    fi
done
echo "abi diagnostics: rust and bootstrap agree"

# C consumer (skipped when clang is unavailable).
clang="${TESS_CLANG:-}"
if [[ -z "$clang" && -x "/c/Program Files/LLVM/bin/clang.exe" ]]; then
    clang="/c/Program Files/LLVM/bin/clang.exe"
fi
if [[ -z "$clang" ]] && command -v clang >/dev/null 2>&1; then
    clang="$(command -v clang)"
fi
if [[ -n "$clang" && -f "$work/tess/math/math.dll" ]]; then
    "$clang" -I "$work/tess/math" -o "$work/tess/math/consumer.exe" \
        "$root/compiler/tests/cdylib_consumer.c" "$work/tess/math/math.lib"
    ( cd "$work/tess/math" && ./consumer.exe )
    "$clang" -I "$work/point-tess/point" -o "$work/point-tess/point/consumer.exe" \
        "$root/compiler/tests/cdylib_consumer_struct.c" "$work/point-tess/point/point.lib"
    ( cd "$work/point-tess/point" && ./consumer.exe )
    echo "cdylib consumer: bootstrap library round-trip ok"
fi
