# Build the bootstrap compiler and run the M5-M11 consistency / self-hosting
# tests, the v0.3 M10/M11 ABI artifact parity and consumer checks, and the
# v0.4 M13-M17 module-graph tests on both the Rust reference compiler and the
# bootstrap compiler (diagnostics, run output and standard-library resolution).
#
# Windows PowerShell counterpart of verify.sh.
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

$here = $PSScriptRoot
$root = Split-Path -Parent $here

function Stop-With([int]$Code, [string]$Message) {
    [Console]::Error.WriteLine($Message)
    exit $Code
}

function Assert-SameFile([string]$Expected, [string]$Actual) {
    $expectedHash = (Get-FileHash -LiteralPath $Expected -Algorithm SHA256).Hash
    $actualHash = (Get-FileHash -LiteralPath $Actual -Algorithm SHA256).Hash
    if ($expectedHash -ne $actualHash) {
        Stop-With 1 "abi artifacts differ: $Expected vs $Actual"
    }
}

# Aggregate diagnostic codes like `grep -o 'E9[0-9]*' | sort | uniq -c` so the
# Rust reference compiler and the bootstrap compiler can be compared on
# (code, count) rather than byte-identical wording.
# Windows PowerShell 5.1 turns redirected native stderr into a terminating
# NativeCommandError when $ErrorActionPreference is Stop, so relax the
# preference for the call only. Rendering through Out-String with a large width
# matters: the default error formatter wraps lines at the console width, which
# can split a diagnostic code such as `E9002` across lines and defeat the
# code comparison.
function Invoke-Captured([string]$Exe, [string[]]$Arguments, [string]$Path) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $text = (& $Exe @Arguments 2>&1 | Out-String -Width 4096)
    }
    finally {
        $ErrorActionPreference = $previous
    }
    Set-Content -LiteralPath $Path -Value $text -Encoding UTF8
}

function Get-CodeCounts([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return '' }
    $text = Get-Content -LiteralPath $Path -Raw
    if (-not $text) { return '' }
    $codes = [regex]::Matches($text, 'E9\d+') | ForEach-Object { $_.Value }
    if (-not $codes) { return '' }
    return ($codes | Sort-Object | Group-Object | ForEach-Object { '{0} {1}' -f $_.Count, $_.Name }) -join "`n"
}

& (Join-Path $here 'build.ps1')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Push-Location (Join-Path $root 'compiler')
try {
    # m11's tests build C ABI libraries concurrently. On Windows,
    # SystemTime::now() can return the same timestamp for two builds in one
    # process, so they collide in the same tess-lib-<pid>-<stamp> temp
    # directory and fail at link time; serialize this binary.
    & cargo test --test m11 -- --test-threads=1
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    & cargo test --test m5 --test m6 --test m7 --test m8 --test m9 --test m10 --test m12a --test m12b --test m13 --test m14 --test m15 --test m17
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
finally {
    Pop-Location
}

# v0.4 M13-M17: the bootstrap module graph must agree with the reference
# compiler on diagnostics (code + span), run output and stdlib resolution.
# The check is a POSIX shell script; run it through bash (Git for Windows)
# when available. cargo test m13-m17 still covers the same corpus otherwise.
$python = $null
foreach ($candidate in @('python', 'python3')) {
    $command = Get-Command -Name $candidate -ErrorAction SilentlyContinue
    if ($command) {
        $python = $command.Source
        break
    }
}
if (-not $python) {
    Stop-With 2 'python not found; needed to run the ctypes consumer'
}
$bash = Get-Command -Name bash -ErrorAction SilentlyContinue
if ($bash) {
    & $bash.Source (Join-Path $here 'verify_v04.sh')
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
else {
    Write-Host 'verify_v04.sh skipped: bash not found (v0.4 parity covered by cargo m13-m17)'
}

# M10/M11: the Rust reference compiler and the bootstrap compiler must emit
# byte-identical headers and manifests for the same input. Artifacts are
# written before linking, so this runs even when clang is unavailable.
$tessc = Join-Path $root 'compiler/target/debug/tessc.exe'
if (-not (Test-Path -LiteralPath $tessc -PathType Leaf)) {
    $tessc = Join-Path $root 'compiler/target/debug/tessc'
}
$tess = Join-Path $here 'build/tess.exe'
if (-not (Test-Path -LiteralPath $tess -PathType Leaf)) {
    $tess = Join-Path $here 'build/tess'
}

$work = Join-Path ([System.IO.Path]::GetTempPath()) ('tess-verify-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work -Force | Out-Null
try {
    $manifest = Join-Path $root 'compiler/tests/fixtures/cdylib/math/tess.toml'

    & $tessc build --lib --manifest $manifest -o (Join-Path $work 'rust') | Out-Null
    & $tess build --lib --manifest $manifest -o (Join-Path $work 'tess') | Out-Null
    Assert-SameFile (Join-Path $work 'rust/math/math.h') (Join-Path $work 'tess/math/math.h')
    Assert-SameFile (Join-Path $work 'rust/math/math.tessabi.json') (Join-Path $work 'tess/math/math.tessabi.json')

    $pointManifest = Join-Path $root 'compiler/tests/fixtures/cdylib/point/tess.toml'
    & $tessc build --lib --manifest $pointManifest -o (Join-Path $work 'point-rust') | Out-Null
    & $tess build --lib --manifest $pointManifest -o (Join-Path $work 'point-tess') | Out-Null
    Assert-SameFile (Join-Path $work 'point-rust/point/point.h') (Join-Path $work 'point-tess/point/point.h')
    Assert-SameFile (Join-Path $work 'point-rust/point/point.tessabi.json') (Join-Path $work 'point-tess/point/point.tessabi.json')
    Write-Host 'abi artifacts: rust and bootstrap identical'

    # Negative fixtures: both compilers must report the same (code, span).
    $cases = @('not_pub', 'string_by_value', 'result_option', 'duplicate_symbol', 'bad_manifest', 'bad_plugin_manifest')
    foreach ($case in $cases) {
        $caseManifest = Join-Path $root "compiler/tests/fixtures/cdylib/err/$case/tess.toml"
        Invoke-Captured $tessc @('check', '--lib', '--manifest', $caseManifest) (Join-Path $work 'rust.err')
        Invoke-Captured $tess @('check', '--lib', '--manifest', $caseManifest) (Join-Path $work 'tess.err')
        $rustCodes = Get-CodeCounts (Join-Path $work 'rust.err')
        $tessCodes = Get-CodeCounts (Join-Path $work 'tess.err')
        if ($rustCodes -ne $tessCodes) {
            Stop-With 1 ("diagnostic mismatch for {0}`nrust: {1}`ntess: {2}" -f $case, $rustCodes, $tessCodes)
        }
    }
    Write-Host 'abi diagnostics: rust and bootstrap agree'

    # C consumer (skipped when clang is unavailable).
    $clang = $env:TESS_CLANG
    if (-not $clang -and (Test-Path -LiteralPath 'C:\Program Files\LLVM\bin\clang.exe')) {
        $clang = 'C:\Program Files\LLVM\bin\clang.exe'
    }
    if (-not $clang) {
        $command = Get-Command -Name clang -ErrorAction SilentlyContinue
        if ($command) { $clang = $command.Source }
    }
    $mathDll = Join-Path $work 'tess/math/math.dll'
    if ($clang -and (Test-Path -LiteralPath $mathDll)) {
        & $clang -I (Join-Path $work 'tess/math') -o (Join-Path $work 'tess/math/consumer.exe') `
            (Join-Path $root 'compiler/tests/cdylib_consumer.c') (Join-Path $work 'tess/math/math.lib')
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        Push-Location (Join-Path $work 'tess/math')
        try {
            & './consumer.exe'
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        }
        finally {
            Pop-Location
        }

        & $clang -I (Join-Path $work 'point-tess/point') -o (Join-Path $work 'point-tess/point/consumer.exe') `
            (Join-Path $root 'compiler/tests/cdylib_consumer_struct.c') (Join-Path $work 'point-tess/point/point.lib')
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        Push-Location (Join-Path $work 'point-tess/point')
        try {
            & './consumer.exe'
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        }
        finally {
            Pop-Location
        }
        Write-Host 'cdylib consumer: bootstrap library round-trip ok'

        # Python ctypes consumer against the bootstrap-built library.
        & $python (Join-Path $root 'compiler/tests/cdylib_consumer.py') $mathDll
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

        # R1102: a loaded plugin that lacks the requested symbol reports 1102.
        $contract = Get-Content -LiteralPath (Join-Path $work 'tess/math/math.tessabi.json') -Raw
        $mathHash = $null
        if ($contract -match '"hash"\s*:\s*"([^"]+)"') { $mathHash = $Matches[1] }
        if (-not $mathHash) { Stop-With 1 'cannot read math contract hash' }
        & $clang -I (Join-Path $root 'compiler/src') -o (Join-Path $work 'tess/math/plugin_symbol_probe.exe') `
            (Join-Path $root 'compiler/tests/plugin_symbol_probe.c')
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        $probeOutput = & (Join-Path $work 'tess/math/plugin_symbol_probe.exe') $mathDll $mathHash
        if ($LASTEXITCODE -ne 0 -or ($probeOutput | Out-String).Trim() -ne 'R1102') {
            Stop-With 1 ("R1102 probe failed: {0}" -f $probeOutput)
        }
        Write-Host 'cdylib python/R1102: bootstrap library checks ok'

        # M12A/M12B (v0.3 L2 plugins): dynamic/static parity, R1101 and
        # E9007/E9008 (skipped without clang).
        $pluginDir = Join-Path $work 'plugins'
        $pluginRustDir = Join-Path $work 'plugins-rust'
        Copy-Item -LiteralPath (Join-Path $root 'compiler/tests/fixtures/plugins/dyn') -Destination $pluginDir -Recurse
        Copy-Item -LiteralPath (Join-Path $root 'compiler/tests/fixtures/plugins/dyn') -Destination $pluginRustDir -Recurse
        $env:TESS_CLANG = $clang
        $previousPreference = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        Push-Location $pluginDir
        try {
            $dynLog = (& $tess build --manifest tess.toml --plugin-mode=dynamic host/src/main.tess 2>&1 | Out-String -Width 4096)
            if ($LASTEXITCODE -ne 0) { Stop-With 1 "bootstrap dynamic plugin build failed`n$dynLog" }
            $dynBoot = (& ./host/src/main.exe 2>&1 | Out-String)
            $dynCode = $LASTEXITCODE
            Pop-Location
            Push-Location $pluginRustDir
            $rustLog = (& $tessc build --manifest tess.toml --plugin-mode=dynamic host/src/main.tess 2>&1 | Out-String -Width 4096)
            if ($LASTEXITCODE -ne 0) { Stop-With 1 "tessc dynamic plugin build failed`n$rustLog" }
            $dynRust = (& ./host/src/main.exe 2>&1 | Out-String)
            Pop-Location
            Push-Location $pluginDir
            if ($dynBoot -ne $dynRust) { Stop-With 1 "dynamic plugin output mismatch`nbootstrap: $dynBoot`ntessc: $dynRust" }

            $staticLog = (& $tess build --manifest tess.toml --plugin-mode=static host/src/main.tess -o host_static.exe 2>&1 | Out-String -Width 4096)
            if ($LASTEXITCODE -ne 0) { Stop-With 1 "bootstrap static plugin build failed`n$staticLog" }
            if ($staticLog -notmatch 'bundled math ') { Stop-With 1 'static build did not report `bundled math`' }
            Move-Item -LiteralPath (Join-Path $pluginDir 'dist') -Destination (Join-Path $pluginDir 'dist.hidden')
            try {
                $staticBoot = (& ./host_static.exe 2>&1 | Out-String)
            }
            finally {
                Move-Item -LiteralPath (Join-Path $pluginDir 'dist.hidden') -Destination (Join-Path $pluginDir 'dist')
            }
            if ($staticBoot -ne $dynBoot) { Stop-With 1 "static plugin output mismatch`ndynamic: $dynBoot`nstatic: $staticBoot" }

            Set-Content -LiteralPath (Join-Path $pluginDir 'host/src/missing.tess') -Encoding ASCII -Value @(
                'import plugin::math;',
                '',
                'fn main() -> Result<Unit, Error> {',
                '    let result = math::add(1, 2);',
                '    match (result) {',
                '        case ok(_) => { print("no error\n"); }',
                '        case err(error) => { print(format("code={}\n", error.code)); }',
                '    }',
                '    return ok(());',
                '}')
            $missingBuild = (& $tess build --manifest tess.toml --plugin-mode=dynamic host/src/missing.tess -o missing.exe 2>&1 | Out-String -Width 4096)
            if ($LASTEXITCODE -ne 0) { Stop-With 1 "missing-library fixture build failed`n$missingBuild" }
            Move-Item -LiteralPath (Join-Path $pluginDir 'dist/math') -Destination (Join-Path $pluginDir 'dist/math.hidden')
            try {
                $missing = (& ./missing.exe 2>&1 | Out-String)
            }
            finally {
                Move-Item -LiteralPath (Join-Path $pluginDir 'dist/math.hidden') -Destination (Join-Path $pluginDir 'dist/math')
            }
            if ($missing -notmatch 'code=1101') {
                Stop-With 1 "missing plugin library did not report R1101`n$missing"
            }

            $errDir = Join-Path $work 'plugin-err'
            New-Item -ItemType Directory -Path $errDir -Force | Out-Null
            Copy-Item -LiteralPath (Join-Path $pluginDir 'math.tessabi.json') -Destination $errDir
            Set-Content -LiteralPath (Join-Path $errDir 'host.tess') -Encoding ASCII -Value @(
                'import plugin::math;',
                '',
                'fn main() -> Result<Unit, Error> {',
                '    return ok(());',
                '}')
            Set-Content -LiteralPath (Join-Path $errDir 'dynamic.toml') -Encoding ASCII -Value @(
                '[plugins.math]',
                'abi = "math.tessabi.json"')
            Set-Content -LiteralPath (Join-Path $errDir 'static.toml') -Encoding ASCII -Value @(
                '[build]',
                'plugin-mode = "static"',
                '',
                '[plugins.math]',
                'abi = "math.tessabi.json"')
            Push-Location $errDir
            try {
                $dynErr = (& $tess build --manifest dynamic.toml --plugin-mode=dynamic host.tess -o dyn.exe 2>&1 | Out-String -Width 4096)
                $staticErr = (& $tess build --manifest static.toml host.tess -o static.exe 2>&1 | Out-String -Width 4096)
            }
            finally {
                Pop-Location
            }
            if ($dynErr -notmatch 'E9008') { Stop-With 1 "dynamic plugin without path/source did not report E9008`n$dynErr" }
            if ($staticErr -notmatch 'E9007') { Stop-With 1 "static plugin without source did not report E9007`n$staticErr" }
            Write-Host 'L2 plugins: dynamic/static parity, R1101, E9007/E9008 ok'
        }
        finally {
            Pop-Location
            $ErrorActionPreference = $previousPreference
        }
    }
}
finally {
    # Best-effort cleanup: a still-locked probe executable must not turn a
    # fully successful verification run into a non-zero exit.
    $cleanupPreference = $ErrorActionPreference
    $ErrorActionPreference = 'SilentlyContinue'
    try {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
    catch {
    }
    $ErrorActionPreference = $cleanupPreference
}

exit 0
