# Build the Tess cdylib demo on Windows: build\tess_clib\tess_clib.dll
#
# The library is written in Tess (src/add.tess) and compiled by the repository's
# self-hosted compiler. No C source is compiled here.
#
# Usage:
#   .\build.ps1
#   .\build.ps1 -Clean
#   .\build.ps1 -Tess C:\path\to\tessc.exe
#   $env:TESS_EXE = 'C:\path\to\tessc.exe'
#
# Compiler selection: -Tess / TESS_EXE / TESS, then compiler-tess/build/tessc.exe.
# The script exits with 2 when no Tess compiler is found.
[CmdletBinding()]
param(
    # Path to the Tess compiler. Defaults to TESS_EXE / TESS.
    [string]$Tess,

    # Remove the build directory before rebuilding.
    [switch]$Clean
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$repo = Split-Path (Split-Path $root -Parent) -Parent

Push-Location $root
try {
    $candidates = @()
    if ($Tess) {
        $candidates += $Tess
    }
    elseif ($env:TESS_EXE) {
        $candidates += $env:TESS_EXE
    }
    elseif ($env:TESS) {
        $candidates += $env:TESS
    }
    $candidates += (Join-Path $repo 'compiler-tess/build/tessc.exe')

    $tessExe = $null
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate) {
            $tessExe = $candidate
            break
        }
    }
    if (-not $tessExe) {
        [Console]::Error.WriteLine('error: Tess compiler not found; build it first: compiler-tess/build.ps1 (or pass -Tess <path>)')
        exit 2
    }

    $buildDir = Join-Path $root 'build'
    # Always start from a clean directory. compiler-tess 0.4.2 may leave a
    # stray "<package> " directory (trailing space) under build/; PowerShell's
    # Remove-Item cannot delete such a name on Windows (Win32 path
    # normalization reports "the system cannot find the file specified"), so
    # fall back to `cmd /c rd /s /q`, which removes it reliably.
    if (Test-Path -LiteralPath $buildDir) {
        try {
            Remove-Item -LiteralPath $buildDir -Recurse -Force -ErrorAction Stop
        }
        catch {
            & cmd.exe /c ('rd /s /q "' + $buildDir + '"')
        }
    }
    if (Test-Path -LiteralPath $buildDir) {
        [Console]::Error.WriteLine("error: cannot remove build directory: $buildDir")
        exit 2
    }

    # Pre-create the output layout (`build/` and `build/tess_clib/`). tessc 0.4.2
    # creates them itself through `cmd /c mkdir "<dir>"`, which fails when the
    # parent directory is missing (tessc then reports
    # "cannot write .../build/tess_abi.h") and leaves a trailing-space
    # "<package> " directory when the `-o` directory already exists. Creating
    # them up front makes tessc's abi_mkdir a no-op.
    $packageDir = Join-Path $buildDir 'tess_clib'
    New-Item -ItemType Directory -Force -Path $packageDir | Out-Null

    $manifest = Join-Path $root 'tess.toml'
    & $tessExe build --lib --manifest $manifest -o $buildDir
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("error: tessc build --lib failed with exit code $LASTEXITCODE")
        exit $LASTEXITCODE
    }

    $output = Join-Path $buildDir 'tess_clib/tess_clib.dll'
    Write-Host "built $output with $tessExe"
}
finally {
    Pop-Location
}
