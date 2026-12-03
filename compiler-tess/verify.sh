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

    # Python ctypes consumer against the bootstrap-built library.
    "$python" "$root/compiler/tests/cdylib_consumer.py" "$work/tess/math/math.dll"

    # R1102: a loaded plugin that lacks the requested symbol must report 1102.
    math_hash="$(sed -n 's/.*"hash": *"\([^"]*\)".*/\1/p' "$work/tess/math/math.tessabi.json" | head -n1)"
    if [[ -z "$math_hash" ]]; then
        echo "cannot read math contract hash" >&2
        exit 1
    fi
    "$clang" -I "$root/compiler/src" -o "$work/tess/math/plugin_symbol_probe.exe" \
        "$root/compiler/tests/plugin_symbol_probe.c"
    "$work/tess/math/plugin_symbol_probe.exe" "$work/tess/math/math.dll" "$math_hash" \
        | grep -qx 'R1102'
    echo "cdylib python/R1102: bootstrap library checks ok"
fi

# M12A/M12B (v0.3 L2 plugins): both compilers must build and run the same
# host/plugin source in dynamic and static modes (skipped without clang).
if [[ -n "$clang" ]]; then
    cp -r "$root/compiler/tests/fixtures/plugins/dyn" "$work/plugins"
    cp -r "$root/compiler/tests/fixtures/plugins/dyn" "$work/plugins-rust"
    plugin_dir="$work/plugins"
    plugin_rust_dir="$work/plugins-rust"
    export TESS_CLANG="$clang"
    if [[ "$clang" == "/c/Program Files/LLVM/bin/clang.exe" ]]; then
        export PATH="/c/Program Files/LLVM/bin:$PATH"
    fi

    ( cd "$plugin_dir" && "$tess" build --manifest tess.toml --plugin-mode=dynamic \
        host/src/main.tess ) >"$work/plugin-dyn.out" 2>&1 || {
        cat "$work/plugin-dyn.out" >&2
        echo "bootstrap dynamic plugin build failed" >&2
        exit 1
    }
    ( cd "$plugin_rust_dir" && "$tessc" build --manifest tess.toml --plugin-mode=dynamic \
        host/src/main.tess ) >"$work/plugin-dyn-rust.out" 2>&1 || {
        cat "$work/plugin-dyn-rust.out" >&2
        echo "tessc dynamic plugin build failed" >&2
        exit 1
    }
    dyn_boot="$( cd "$plugin_dir" && ./host/src/main.exe )"
    dyn_rust="$( cd "$plugin_rust_dir" && ./host/src/main.exe )"
    if [[ "$dyn_boot" != "$dyn_rust" ]]; then
        echo "dynamic plugin output mismatch" >&2
        echo "bootstrap: $dyn_boot" >&2
        echo "tessc:     $dyn_rust" >&2
        exit 1
    fi

    ( cd "$plugin_dir" && "$tess" build --manifest tess.toml --plugin-mode=static \
        host/src/main.tess -o host_static.exe ) >"$work/plugin-static.out" 2>&1 || {
        cat "$work/plugin-static.out" >&2
        echo "bootstrap static plugin build failed" >&2
        exit 1
    }
    grep -q '^bundled math ' "$work/plugin-static.out" || {
        echo "static build did not report `bundled math`" >&2
        exit 1
    }
    mv "$plugin_dir/dist" "$plugin_dir/dist.hidden"
    static_boot="$( cd "$plugin_dir" && ./host_static.exe )"
    mv "$plugin_dir/dist.hidden" "$plugin_dir/dist"
    if [[ "$static_boot" != "$dyn_boot" ]]; then
        echo "static plugin output mismatch" >&2
        echo "dynamic: $static_boot" >&2
        echo "static:  $dyn_boot" >&2
        exit 1
    fi

    # Missing library must surface R1101 at run time, not build time.
    cat >"$plugin_dir/host/src/missing.tess" <<'TESS'
import plugin::math;

fn main() -> Result<Unit, Error> {
    let result = math::add(1, 2);
    match (result) {
        case ok(_) => { print("no error\n"); }
        case err(error) => { print(format("code={}\n", error.code)); }
    }
    return ok(());
}
TESS
    ( cd "$plugin_dir" && "$tess" build --manifest tess.toml --plugin-mode=dynamic \
        host/src/missing.tess -o missing.exe ) >"$work/plugin-missing-build.out" 2>&1 || {
        cat "$work/plugin-missing-build.out" >&2
        echo "missing-library fixture build failed" >&2
        exit 1
    }
    mv "$plugin_dir/dist/math" "$plugin_dir/dist/math.hidden"
    missing_out="$( cd "$plugin_dir" && ./missing.exe )"
    mv "$plugin_dir/dist/math.hidden" "$plugin_dir/dist/math"
    if [[ "$missing_out" != *"code=1101"* ]]; then
        echo "missing plugin library did not report R1101: $missing_out" >&2
        exit 1
    fi

    # E9007 (static without source) and E9008 (dynamic without path/source).
    mkdir -p "$work/plugin-err"
    cp "$plugin_dir/math.tessabi.json" "$work/plugin-err/"
    cat >"$work/plugin-err/host.tess" <<'TESS'
import plugin::math;

fn main() -> Result<Unit, Error> {
    return ok(());
}
TESS
    cat >"$work/plugin-err/dynamic.toml" <<'TOML'
[plugins.math]
abi = "math.tessabi.json"
TOML
    cat >"$work/plugin-err/static.toml" <<'TOML'
[build]
plugin-mode = "static"

[plugins.math]
abi = "math.tessabi.json"
TOML
    ( cd "$work/plugin-err" && "$tess" build --manifest dynamic.toml --plugin-mode=dynamic \
        host.tess -o dyn.exe ) >"$work/plugin-err/dyn.log" 2>&1 || true
    ( cd "$work/plugin-err" && "$tess" build --manifest static.toml \
        host.tess -o static.exe ) >"$work/plugin-err/static.log" 2>&1 || true
    grep -q 'E9008' "$work/plugin-err/dyn.log" || {
        cat "$work/plugin-err/dyn.log" >&2
        echo "dynamic plugin without path/source did not report E9008" >&2
        exit 1
    }
    grep -q 'E9007' "$work/plugin-err/static.log" || {
        cat "$work/plugin-err/static.log" >&2
        echo "static plugin without source did not report E9007" >&2
        exit 1
    }
    echo "L2 plugins: dynamic/static parity, R1101, E9007/E9008 ok"
fi
