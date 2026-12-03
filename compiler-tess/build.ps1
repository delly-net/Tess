# Build `tess` from the bootstrap module graph with the Rust reference
# compiler. `src/90_main.tess` is the root; its `import "..." as ...;` lines
# load every other fragment. Run from anywhere; paths are resolved from this
# script.
#
# This is the Windows PowerShell counterpart of build.sh and performs the
# minimal build only: it does not regenerate the embedded runtime/version
# fragments, embed the icon and VERSIONINFO resource, validate the version, or
# run the self-check. Use build.sh (Git Bash / MSYS2) for the full resource
# build.
[CmdletBinding()]
param(
    # Path to the reference compiler. Defaults to TESS__TESSC, then
    # compiler/target/debug/tessc.exe.
    [string]$Tessc = $env:TESS__TESSC,

    # Output executable. Defaults to build/tess.exe next to this script.
    [string]$Output
)

$ErrorActionPreference = 'Stop'

$here = $PSScriptRoot
$root = Split-Path -Parent $here

$tesscPath = if ($Tessc) { $Tessc } else { Join-Path $root 'compiler/target/debug/tessc.exe' }
if (-not (Test-Path -LiteralPath $tesscPath -PathType Leaf)) {
    Write-Host "tessc not found: $tesscPath; building the reference compiler with cargo..."
    & cargo build --manifest-path (Join-Path $root 'compiler/Cargo.toml')
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("cargo build failed (exit $LASTEXITCODE)")
        exit $LASTEXITCODE
    }
}
if (-not (Test-Path -LiteralPath $tesscPath -PathType Leaf)) {
    [Console]::Error.WriteLine("tessc not found: $tesscPath (build compiler/ first or set TESS__TESSC)")
    exit 2
}

$out = if ($Output) { $Output } else { Join-Path $here 'build/tess.exe' }
$outDir = Split-Path -Parent $out
if ($outDir) {
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
}

# The driver root imports the other fragments directly; there is no textual
# concatenation. `90_main.tess` is the module graph root, and the Rust
# reference compiler loads the whole graph.
$entry = Join-Path $here 'src/90_main.tess'

& $tesscPath build -o $out $entry
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
Write-Host "built $out"
