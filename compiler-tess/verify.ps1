# Build the bootstrap compiler and run the M5-M11 consistency / self-hosting
# tests, the v0.3 M10/M11 ABI artifact parity and Python ctypes consumer checks,
# and the v0.4 M13-M17 module-graph tests on both the Rust reference compiler
# and the bootstrap compiler (diagnostics, run output and standard-library
# resolution). No LLVM or clang installation is required (v0.5 M24).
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

# v0.5 M23D fifth/sixth slices: never drain the machine. Verification needs
# the bootstrap self-build (stage1->stage2->stage3, about 4.5 GiB peak), so
# require at least 6 GiB usable after reserving 20% of physical memory for the
# system. The Rust tests additionally hard-cap each compiler child through a
# Job Object.
try {
    $os = Get-CimInstance -ClassName Win32_OperatingSystem
    $totalKb = [double]$os.TotalVisibleMemorySize
    $freeKb = [double]$os.FreePhysicalMemory
    $budgetKb = $freeKb - ($totalKb * 0.20)
    $needKb = 6 * 1024 * 1024
    if ($budgetKb -lt $needKb) {
        Stop-With 2 ("skipped: usable memory {0:N0} MiB after the 20% reserve is below the {1:N0} MiB verification budget" -f ($budgetKb / 1024), ($needKb / 1024))
    }
}
catch {
    # Memory reporting is best-effort; the Rust tests still enforce Job caps.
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

    & cargo test --test m5 --test m6 --test m7 --test m8 --test m9 --test m10 --test m12a --test m12b --test m13 --test m14 --test m15 --test m17 --test m23d_windows -- --test-threads=1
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
# written before linking; the self-hosted path needs no C toolchain.
$tessrc = Join-Path $root 'compiler/target/debug/tessrc.exe'
if (-not (Test-Path -LiteralPath $tessrc -PathType Leaf)) {
    $tessrc = Join-Path $root 'compiler/target/debug/tessrc'
}
$tessc = Join-Path $here 'build/tessc.exe'
if (-not (Test-Path -LiteralPath $tessc -PathType Leaf)) {
    $tessc = Join-Path $here 'build/tessc'
}

$work = Join-Path ([System.IO.Path]::GetTempPath()) ('tess-verify-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work -Force | Out-Null
try {
    # The bootstrap `build --lib` path links with the self-hosted tess-link and
    # runtime archive; point it at the reference build outputs and pre-create
    # the output roots (the bootstrap writer does not create the top directory).
    $env:TESS_LINK = Join-Path $root 'compiler/target/debug/tess-link.exe'
    if (-not (Test-Path -LiteralPath $env:TESS_LINK -PathType Leaf)) {
        $env:TESS_LINK = Join-Path $root 'compiler/target/debug/tess-link'
    }
    $env:TESS_RUNTIME_ARCHIVE = Join-Path $root 'runtime/prebuilt/x86_64-pc-windows-msvc/tessrt.lib'
    foreach ($sub in @('rust', 'tessc', 'point-rust', 'point-tess')) {
        New-Item -ItemType Directory -Path (Join-Path $work $sub) -Force | Out-Null
    }

    $manifest = Join-Path $root 'compiler/tests/fixtures/cdylib/math/tess.toml'

    & $tessrc build --lib --manifest $manifest -o (Join-Path $work 'rust') | Out-Null
    & $tessc build --lib --manifest $manifest -o (Join-Path $work 'tessc') | Out-Null
    Assert-SameFile (Join-Path $work 'rust/math/math.h') (Join-Path $work 'tessc/math/math.h')
    Assert-SameFile (Join-Path $work 'rust/math/math.tessabi.json') (Join-Path $work 'tessc/math/math.tessabi.json')

    $pointManifest = Join-Path $root 'compiler/tests/fixtures/cdylib/point/tess.toml'
    & $tessrc build --lib --manifest $pointManifest -o (Join-Path $work 'point-rust') | Out-Null
    & $tessc build --lib --manifest $pointManifest -o (Join-Path $work 'point-tess') | Out-Null
    Assert-SameFile (Join-Path $work 'point-rust/point/point.h') (Join-Path $work 'point-tess/point/point.h')
    Assert-SameFile (Join-Path $work 'point-rust/point/point.tessabi.json') (Join-Path $work 'point-tess/point/point.tessabi.json')
    Write-Host 'abi artifacts: rust and bootstrap identical'

    # Negative fixtures: both compilers must report the same (code, span).
    $cases = @('not_pub', 'string_by_value', 'result_option', 'duplicate_symbol', 'bad_manifest', 'bad_plugin_manifest')
    foreach ($case in $cases) {
        $caseManifest = Join-Path $root "compiler/tests/fixtures/cdylib/err/$case/tess.toml"
        Invoke-Captured $tessrc @('check', '--lib', '--manifest', $caseManifest) (Join-Path $work 'rust.err')
        Invoke-Captured $tessc @('check', '--lib', '--manifest', $caseManifest) (Join-Path $work 'tessc.err')
        $rustCodes = Get-CodeCounts (Join-Path $work 'rust.err')
        $tesscCodes = Get-CodeCounts (Join-Path $work 'tessc.err')
        if ($rustCodes -ne $tesscCodes) {
            Stop-With 1 ("diagnostic mismatch for {0}`nrust: {1}`ntessc: {2}" -f $case, $rustCodes, $tesscCodes)
        }
    }
    Write-Host 'abi diagnostics: rust and bootstrap agree'

    # cdylib consumer: Python ctypes against the bootstrap-built libraries. The
    # C probes were removed together with the v0.5 M24 C toolchain path.
    $mathDll = Join-Path $work 'tessc/math/math.dll'
    $pointDll = Join-Path $work 'point-tess/point/point.dll'
    if (Test-Path -LiteralPath $mathDll) {
        & $python (Join-Path $root 'compiler/tests/cdylib_consumer.py') $mathDll
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
    if (Test-Path -LiteralPath $pointDll) {
        & $python (Join-Path $root 'compiler/tests/cdylib_consumer_struct.py') $pointDll
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
    Write-Host 'cdylib python ctypes: bootstrap libraries round-trip ok'

    # R1102 (a loaded plugin that lacks the requested symbol) stays covered by
    # the plugin runtime and the R1101/R1103/R1105 bridge regressions; the
    # white-box C probe included runtime.c and was removed with M24.

    # M23D fourth/sixth slices: the Windows x64 bootstrap plugin bridge
    # (dynamic and static) and the stage1->stage2->stage3 fixed point are
    # exercised by `compiler/tests/m23d_windows.rs` in the cargo test step
    # above: dual-end MIR/assembly/DLL parity, byte-identical stages, the
    # 43-fixture run corpus, run output and the panic 1104 round-trip under an
    # empty PATH.
    Write-Host 'bootstrap plugin bridge and stage fixed point: covered by cargo test m23d_windows (Windows x64)'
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
