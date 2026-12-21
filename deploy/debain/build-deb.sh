#!/usr/bin/env bash
# Build a Debian package for the Tess compiler toolchain on Linux x86-64.
#
# The package bundles both compilers built separately:
#   - tessrc: the Rust reference compiler (cargo build --release)
#   - tessc:  the self-hosted compiler (built by tessrc via compiler-tess/build.sh)
# along with the files they need at run time: tess-link, the runtime source
# tree, and the prebuilt runtime archive.
#
# Output: deploy/debain/output/tess-<version>.deb
# The version is read from compiler/Cargo.toml (single source of truth).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"

version="$(awk -F'"' '/^version *= *"/{ print $2; exit }' "$root/compiler/Cargo.toml")"
if [[ -z "$version" ]]; then
    echo "cannot find version in $root/compiler/Cargo.toml" >&2
    exit 2
fi

arch="$(dpkg --print-architecture)"
if [[ "$arch" != "amd64" ]]; then
    echo "tess deb packaging supports linux amd64 only (found $arch)" >&2
    exit 2
fi

if ! command -v dpkg-deb >/dev/null 2>&1; then
    echo "dpkg-deb not found" >&2
    exit 2
fi

maintainer="${DEB_MAINTAINER:-Tess Maintainers <tess@localhost>}"

echo "==> building tessrc (release)"
cargo build --manifest-path "$root/compiler/Cargo.toml" --release --locked \
    --bin tessrc --bin tess-link

tessrc_bin="$root/compiler/target/release/tessrc"
tess_link_bin="$root/compiler/target/release/tess-link"
for bin in "$tessrc_bin" "$tess_link_bin"; do
    if [[ ! -x "$bin" ]]; then
        echo "build did not produce $bin" >&2
        exit 2
    fi
done

echo "==> building tessc (self-hosted, with tessrc $version)"
(
    cd "$root"
    TESS__TESSRC="$tessrc_bin" bash "$root/compiler-tess/build.sh"
)
tessc_bin="$root/compiler-tess/build/tessc"
if [[ ! -x "$tessc_bin" ]]; then
    echo "build did not produce $tessc_bin" >&2
    exit 2
fi

runtime_archive="$root/runtime/prebuilt/x86_64-unknown-linux-gnu/libtessrt.a"
if [[ ! -f "$runtime_archive" ]]; then
    echo "runtime archive not found: $runtime_archive" >&2
    exit 2
fi

staging="$here/packages/staging"
output_dir="$here/output"
output_deb="$output_dir/tess-$version.deb"
tmp_deb="$output_dir/.tess-$version.deb.tmp"

cleanup() {
    rm -rf "$staging"
    rm -f "$tmp_deb"
}
trap cleanup EXIT

rm -rf "$staging"
mkdir -p "$staging/DEBIAN" \
    "$staging/usr/bin" \
    "$staging/usr/lib/tess/bin" \
    "$staging/usr/lib/tess/runtime" \
    "$output_dir"

echo "==> staging package files"
install -m 0755 "$tessrc_bin" "$staging/usr/lib/tess/bin/tessrc"
install -m 0755 "$tessc_bin" "$staging/usr/lib/tess/bin/tessc"
install -m 0755 "$tess_link_bin" "$staging/usr/lib/tess/bin/tess-link"

cp -a "$root/runtime/core" "$staging/usr/lib/tess/runtime/"
cp -a "$root/runtime/platform" "$staging/usr/lib/tess/runtime/"
mkdir -p "$staging/usr/lib/tess/runtime/prebuilt/x86_64-unknown-linux-gnu"
cp -a "$runtime_archive" "$staging/usr/lib/tess/runtime/prebuilt/x86_64-unknown-linux-gnu/"

# Keep the prebuilt archive at least as new as the runtime sources so tessrc
# never tries to rebuild it into the read-only /usr/lib/tess tree.
find "$staging/usr/lib/tess/runtime/core" "$staging/usr/lib/tess/runtime/platform" \
    -type f -exec touch -d '2000-01-01 00:00:00 UTC' {} +
touch "$staging/usr/lib/tess/runtime/prebuilt/x86_64-unknown-linux-gnu/libtessrt.a"

cat > "$staging/usr/bin/tessrc" <<'EOF'
#!/bin/sh
export TESS_RUNTIME_DIR="${TESS_RUNTIME_DIR:-/usr/lib/tess/runtime}"
exec /usr/lib/tess/bin/tessrc "$@"
EOF
cat > "$staging/usr/bin/tessc" <<'EOF'
#!/bin/sh
export TESS_RUNTIME_DIR="${TESS_RUNTIME_DIR:-/usr/lib/tess/runtime}"
export TESS_LINK="${TESS_LINK:-/usr/lib/tess/bin/tess-link}"
exec /usr/lib/tess/bin/tessc "$@"
EOF
chmod 0755 "$staging/usr/bin/tessrc" "$staging/usr/bin/tessc"

installed_size="$(du -sk "$staging/usr" | awk '{ print $1 }')"
cat > "$staging/DEBIAN/control" <<EOF
Package: tess
Version: $version
Section: devel
Priority: optional
Architecture: $arch
Maintainer: $maintainer
Depends: libc6
Installed-Size: $installed_size
Description: Tess AI programming language compiler toolchain
 Tess compiler toolchain bundling the Rust reference compiler (tessrc),
 the self-hosted compiler (tessc), the self-hosted linker (tess-link),
 and the Tess runtime sources with the prebuilt Linux x86-64 runtime archive.
EOF

echo "==> building $output_deb"
dpkg-deb --root-owner-group --build "$staging" "$tmp_deb" >/dev/null
mv -f "$tmp_deb" "$output_deb"
echo "built $output_deb"
