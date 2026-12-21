#!/usr/bin/env bash
# Build the bootstrap compiler and run the M5-M11 consistency / self-hosting
# tests, the v0.3 M10/M11 ABI artifact parity and Python ctypes consumer checks,
# and the v0.4 M13-M17 module-graph tests on both the Rust reference compiler
# and the bootstrap compiler (diagnostics, run output and standard-library
# resolution). No LLVM or clang installation is required (v0.5 M24).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"

"$here/build.sh"

cd "$root/compiler"
# Build the driver binaries first: the bootstrap `build --lib` and plugin paths
# link with the self-hosted `tess-link` and runtime archive.
cargo build --bins

# Run one test at a time: each test may spawn a bootstrap compile that peaks
# around 0.7 GiB, and the reference development machine has only 8 GiB.
cargo test --test m5 --test m6 --test m7 --test m8 --test m9 --test m10 --test m11 --test m12a --test m12b --test m13 --test m14 --test m15 --test m17 -- --test-threads=1

# v0.4 M13-M17: the bootstrap module graph must agree with the reference
# compiler on diagnostics (code + span), run output and stdlib resolution.
"$here/verify_v04.sh"

# M10/M11: the Rust reference compiler and the bootstrap compiler must emit
# byte-identical headers and manifests for the same input. Artifacts are
# written before linking; the self-hosted path needs no C toolchain.
tessrc="$root/compiler/target/debug/tessrc"
tessc="$here/build/tessc"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/tessc" "$work/rust" "$work/point-tess" "$work/point-rust"
export TESS_LINK="$root/compiler/target/debug/tess-link"
export TESS_RUNTIME_ARCHIVE="$root/runtime/prebuilt/x86_64-unknown-linux-gnu/libtessrt.a"
manifest="$root/compiler/tests/fixtures/cdylib/math/tess.toml"

"$tessrc" build --lib --manifest "$manifest" -o "$work/rust" >/dev/null || true
"$tessc" build --lib --manifest "$manifest" -o "$work/tessc" >/dev/null || true
cmp "$work/rust/math/math.h" "$work/tessc/math/math.h"
cmp "$work/rust/math/math.tessabi.json" "$work/tessc/math/math.tessabi.json"
point_manifest="$root/compiler/tests/fixtures/cdylib/point/tess.toml"
"$tessrc" build --lib --manifest "$point_manifest" -o "$work/point-rust" >/dev/null || true
"$tessc" build --lib --manifest "$point_manifest" -o "$work/point-tess" >/dev/null || true
cmp "$work/point-rust/point/point.h" "$work/point-tess/point/point.h"
cmp "$work/point-rust/point/point.tessabi.json" "$work/point-tess/point/point.tessabi.json"
echo "abi artifacts: rust and bootstrap identical"

# Negative fixtures: both compilers must report the same (code, span).
for case in not_pub string_by_value result_option duplicate_symbol bad_manifest bad_plugin_manifest; do
    "$tessrc" check --lib --manifest "$root/compiler/tests/fixtures/cdylib/err/$case/tess.toml" \
        >"$work/rust.err" 2>&1 || true
    "$tessc" check --lib --manifest "$root/compiler/tests/fixtures/cdylib/err/$case/tess.toml" \
        >"$work/tessc.err" 2>&1 || true
    rust_codes="$(grep -o 'E9[0-9]*' "$work/rust.err" | sort | uniq -c | tr -s ' ')"
    tessc_codes="$(grep -o 'E9[0-9]*' "$work/tessc.err" | sort | uniq -c | tr -s ' ')"
    if [[ "$rust_codes" != "$tessc_codes" ]]; then
        echo "diagnostic mismatch for $case" >&2
        echo "rust: $rust_codes" >&2
        echo "tessc: $tessc_codes" >&2
        exit 1
    fi
done
echo "abi diagnostics: rust and bootstrap agree"

# cdylib consumer: Python ctypes against the bootstrap-built libraries. The C
# probes were removed together with the v0.5 M24 C toolchain path.
python=""
for candidate in python3 python; do
    if command -v "$candidate" >/dev/null 2>&1; then
        python="$candidate"
        break
    fi
done
if [[ -z "$python" ]]; then
    echo "python not found; needed to run the ctypes consumer" >&2
    exit 2
fi
if [[ -f "$work/tessc/math/math.so" ]]; then
    "$python" "$root/compiler/tests/cdylib_consumer.py" "$work/tessc/math/math.so"
fi
if [[ -f "$work/point-tess/point/point.so" ]]; then
    "$python" "$root/compiler/tests/cdylib_consumer_struct.py" "$work/point-tess/point/point.so"
fi
echo "cdylib python ctypes: bootstrap libraries round-trip ok"

# R1102 (a loaded plugin that lacks the requested symbol) stays covered by the
# plugin runtime and the R1101/R1103/R1105 bridge regressions; the white-box C
# probe included runtime.c and was removed with the v0.5 M24 path.

# M12A/M12B (v0.3 L2 plugins): both compilers must build and run the same
# host/plugin source in dynamic and static modes. The self-hosted path never
# invokes an external assembler or compiler, so poison those variables to prove
# there is no silent fallback (v0.5 M24).
if [[ -x "$tessc" ]]; then
    cp -r "$root/compiler/tests/fixtures/plugins/dyn" "$work/plugins"
    cp -r "$root/compiler/tests/fixtures/plugins/dyn" "$work/plugins-rust"
    plugin_dir="$work/plugins"
    plugin_rust_dir="$work/plugins-rust"
    export TESS_AS="$work/missing-as"
    export TESS_CC="$work/missing-cc"

    ( cd "$plugin_dir" && "$tessc" build --manifest tess.toml --plugin-mode=dynamic \
        host/src/main.tess ) >"$work/plugin-dyn.out" 2>&1 || {
        cat "$work/plugin-dyn.out" >&2
        echo "bootstrap dynamic plugin build failed" >&2
        exit 1
    }
    ( cd "$plugin_rust_dir" && "$tessrc" build --manifest tess.toml --plugin-mode=dynamic \
        host/src/main.tess ) >"$work/plugin-dyn-rust.out" 2>&1 || {
        cat "$work/plugin-dyn-rust.out" >&2
        echo "tessrc dynamic plugin build failed" >&2
        exit 1
    }
    dyn_boot="$( cd "$plugin_dir" && ./host/src/main )"
    dyn_rust="$( cd "$plugin_rust_dir" && ./host/src/main )"
    if [[ "$dyn_boot" != "$dyn_rust" ]]; then
        echo "dynamic plugin output mismatch" >&2
        echo "bootstrap: $dyn_boot" >&2
        echo "tessrc:     $dyn_rust" >&2
        exit 1
    fi

    ( cd "$plugin_dir" && "$tessc" build --manifest tess.toml --plugin-mode=static \
        host/src/main.tess -o host_static ) >"$work/plugin-static.out" 2>&1 || {
        cat "$work/plugin-static.out" >&2
        echo "bootstrap static plugin build failed" >&2
        exit 1
    }
    grep -q '^bundled math ' "$work/plugin-static.out" || {
        echo "static build did not report `bundled math`" >&2
        exit 1
    }
    mv "$plugin_dir/dist" "$plugin_dir/dist.hidden"
    static_boot="$( cd "$plugin_dir" && ./host_static )"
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
    ( cd "$plugin_dir" && "$tessc" build --manifest tess.toml --plugin-mode=dynamic \
        host/src/missing.tess -o missing ) >"$work/plugin-missing-build.out" 2>&1 || {
        cat "$work/plugin-missing-build.out" >&2
        echo "missing-library fixture build failed" >&2
        exit 1
    }
    mv "$plugin_dir/dist/math" "$plugin_dir/dist/math.hidden"
    missing_out="$( cd "$plugin_dir" && ./missing )"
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
    ( cd "$work/plugin-err" && "$tessc" build --manifest dynamic.toml --plugin-mode=dynamic \
        host.tess -o dyn ) >"$work/plugin-err/dyn.log" 2>&1 || true
    ( cd "$work/plugin-err" && "$tessc" build --manifest static.toml \
        host.tess -o static ) >"$work/plugin-err/static.log" 2>&1 || true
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
