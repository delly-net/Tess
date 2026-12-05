# Build `tess` from the bootstrap module graph with the Rust reference
# compiler. `src/90_main.tess` is the root; its `import "..." as ...;` lines
# load every other fragment. Run from anywhere; paths are resolved from this
# script.
#
# This is the Windows PowerShell counterpart of build.sh. On Windows it embeds
# the program icon and VERSIONINFO resource from `resources/tess.rc` by default;
# pass -NoResources for a minimal build. It does not regenerate the embedded
# runtime/version fragments, validate the resource version, or run the
# self-check; build.sh still owns those steps.
[CmdletBinding()]
param(
    # Path to the reference compiler. Defaults to TESS__TESSC, then
    # compiler/target/debug/tessc.exe.
    [string]$Tessc = $env:TESS__TESSC,

    # Output executable. Defaults to build/tess.exe next to this script.
    [string]$Output,

    # Skip compiling resources/tess.rc and linking the icon/VERSIONINFO resource.
    [switch]$NoResources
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

# Compile the program icon and VERSIONINFO resource with the self-hosted
# `tessc res` (v0.5 M22L) and forward the COFF `.rsrc` object to the build.
# `tess-res` resolves the icon path against the current directory first, so
# run from `compiler-tess/` where `../design/icon/tess.ico` resolves. M22M
# delivered Win64 linking for ordinary Tess programs, but the self-hosted link
# path still rejects `--link-arg` (`E4020`) and the bootstrap front end itself
# awaits the M23 MIR mirror; `-NoResources` skips this step.
$linkArgs = @()
$isWindows = [System.Environment]::OSVersion.Platform -eq [System.PlatformID]::Win32NT
if ($NoResources) {
    Write-Host 'resources skipped (-NoResources)'
} elseif (-not $isWindows) {
    Write-Host 'resources skipped (not Windows)'
} else {
    $rcPath = Join-Path $here 'resources/tess.rc'
    $iconPath = Join-Path $root 'design/icon/tess.ico'
    if (-not (Test-Path -LiteralPath $rcPath -PathType Leaf)) {
        [Console]::Error.WriteLine("resource script not found: $rcPath")
        exit 2
    }
    if (-not (Test-Path -LiteralPath $iconPath -PathType Leaf)) {
        [Console]::Error.WriteLine("icon not found: $iconPath")
        exit 2
    }
    $resPath = Join-Path $here 'build/tess.obj'
    Push-Location -LiteralPath $here
    try {
        & $tesscPath res -o $resPath resources/tess.rc
        if ($LASTEXITCODE -ne 0) {
            [Console]::Error.WriteLine("resource compilation failed (exit $LASTEXITCODE)")
            exit $LASTEXITCODE
        }
    } finally {
        Pop-Location
    }
    if (-not (Test-Path -LiteralPath $resPath -PathType Leaf)) {
        [Console]::Error.WriteLine("resource compilation produced no output: $resPath")
        exit 2
    }
    $linkArgs = @('--link-arg', $resPath)
}

# The driver root imports the other fragments directly; there is no textual
# concatenation. `90_main.tess` is the module graph root, and the Rust
# reference compiler loads the whole graph.
$entry = Join-Path $here 'src/90_main.tess'

$buildArgs = @('build', '-o', $out) + $linkArgs + @($entry)
& $tesscPath @buildArgs
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}
Write-Host "built $out"
