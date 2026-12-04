# Build the Tess cdylib demo on Windows: build\tess_clib\tess_clib.dll
#
# The library is written in Tess (src/add.tess) and compiled by the repository's
# self-hosted compiler. No C source is compiled here.
#
# Usage:
#   .\build.ps1
#   .\build.ps1 -Clean
#   .\build.ps1 -Tess C:\path\to\tess.exe
#   $env:TESS_EXE = 'C:\path\to\tess.exe'
#
# Compiler selection: -Tess / TESS_EXE / TESS, then compiler-tess/build/tess.exe.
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
    $candidates += (Join-Path $repo 'compiler-tess/build/tess.exe')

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
    # Always start from a clean directory. compiler-tess 0.4.2 leaves a stray
    # "<package> " directory when `-o` already exists on Windows (its cmd mkdir
    # helper adds a trailing space, then falls back to mkdir -p). Building into
    # a non-existent directory avoids that and keeps -Clean/rebuilds reliable.
    if (Test-Path $buildDir) {
        Remove-Item -Recurse -Force $buildDir
    }

    $manifest = Join-Path $root 'tess.toml'
    & $tessExe build --lib --manifest $manifest -o $buildDir
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("error: tess build --lib failed with exit code $LASTEXITCODE")
        exit $LASTEXITCODE
    }

    $output = Join-Path $buildDir 'tess_clib/tess_clib.dll'
    Write-Host "built $output with $tessExe"
}
finally {
    Pop-Location
}
