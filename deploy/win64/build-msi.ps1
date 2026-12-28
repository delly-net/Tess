# Build a Windows x64 MSI package for the Tess compiler toolchain.
#
# The package bundles both compilers built separately:
#   - tessrc: the Rust reference compiler (cargo build --release)
#   - tessc:  the self-hosted compiler (built by tessrc via compiler-tess/build.ps1)
# along with the files they need at run time: tess-link, tess-res, tess-objdump,
# the runtime source tree, and the prebuilt Windows runtime archive (tessrt.lib).
# Every file placed in deploy/win64/tools (tools, DLLs, and any other files) is
# packaged unconditionally and installs into the same directory as tessc.exe
# (the INSTALLDIR root).
#
# The MSI is authored with Windows built-in tools only: makecab.exe creates the
# cabinet and the WindowsInstaller COM database API creates the package. No
# WiX or other third-party packaging tool is required.
#
# Installation is dual-purpose (ALLUSERS=2, MSIINSTALLPERUSER=1 by default):
#   - per-user fallback by default: %LOCALAPPDATA%\Programs\Tess, user PATH and
#     environment variables (no Administrator privileges required)
#   - per-machine when requested: Program Files\Tess, machine PATH and
#     environment variables (requires Administrator privileges)
# The install context can be chosen on the msiexec command line:
#   per-machine: msiexec /i tess-<version>-x64.msi ALLUSERS=1
#                msiexec /i tess-<version>-x64.msi MSIINSTALLPERUSER=""
#   per-user:    msiexec /i tess-<version>-x64.msi MSIINSTALLPERUSER=1 (default)
#
# Double-clicking the MSI opens a standard English wizard (UI text is ASCII
# because the package is 1033 and the script must stay PowerShell 5.1 safe):
#   Welcome -> Destination Folder (editable via Browse) -> Ready to Install ->
#   Progress -> Finish. When the product is already installed, the wizard
#   offers Repair and Remove. Silent install (msiexec /qn) is unchanged.
#
# Output: deploy/win64/output/tess-<version>-x64.msi
# The version is read from compiler/Cargo.toml (single source of truth).
[CmdletBinding()]
param(
    # Cargo profile to build/consume (Release by default).
    [ValidateSet('Release', 'Debug')]
    [string]$Configuration = 'Release',

    # Output MSI path. Defaults to deploy/win64/output/tess-<version>-x64.msi.
    [string]$Output,

    # Skip the cargo/tessc build and package existing build artifacts.
    [switch]$SkipBuild,

    # Keep the staging directory (deploy/win64/packages/staging) after the build.
    [switch]$KeepStaging,

    # Manufacturer name written to the MSI Property table.
    [string]$Manufacturer = 'delly-net'
)

$ErrorActionPreference = 'Stop'

function Stop-With([int]$Code, [string]$Message) {
    [Console]::Error.WriteLine($Message)
    exit $Code
}

$here = $PSScriptRoot
$root = Split-Path -Parent (Split-Path -Parent $here)

if (-not [Environment]::Is64BitOperatingSystem) {
    Stop-With 2 'tess msi packaging supports Windows x64 only'
}
if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITEW6432 -ne 'AMD64') {
    Stop-With 2 ("tess msi packaging supports Windows x64 only (found {0})" -f $env:PROCESSOR_ARCHITECTURE)
}

$cargoToml = Join-Path $root 'compiler/Cargo.toml'
if (-not (Test-Path -LiteralPath $cargoToml -PathType Leaf)) {
    Stop-With 2 "cannot find $cargoToml"
}
$cargoText = [IO.File]::ReadAllText($cargoToml)
$versionMatch = [regex]::Match($cargoText, '(?m)^version\s*=\s*"([^"]+)"')
if (-not $versionMatch.Success) {
    Stop-With 2 "cannot find version in $cargoToml"
}
$version = $versionMatch.Groups[1].Value
$versionParts = @($version.Split('.'))
while ($versionParts.Count -lt 4) {
    $versionParts += '0'
}
$fourPartVersion = ($versionParts[0..3]) -join '.'
# ProductVersion in the MSI Property table uses at most three fields.
$msiVersion = ($versionParts[0..2]) -join '.'

$makecab = Join-Path $env:SystemRoot 'System32/makecab.exe'
if (-not (Test-Path -LiteralPath $makecab -PathType Leaf)) {
    Stop-With 2 "makecab.exe not found at $makecab"
}

$profileLower = $Configuration.ToLowerInvariant()
$targetDir = Join-Path $root ("compiler/target/$profileLower")
$tessrcExe = Join-Path $targetDir 'tessrc.exe'
$tessLinkExe = Join-Path $targetDir 'tess-link.exe'
$tessResExe = Join-Path $targetDir 'tess-res.exe'
$tessObjdumpExe = Join-Path $targetDir 'tess-objdump.exe'
$tesscExe = Join-Path $root 'compiler-tess/build/tessc.exe'

# Every file in the tools directory is bundled alongside tessc.exe,
# unconditionally (no extension filter); the tools directory is optional.
$toolsDir = Join-Path $here 'tools'
$toolFiles = @()
$toolNames = @{}
if (Test-Path -LiteralPath $toolsDir -PathType Container) {
    $reservedNames = @{
        'tessrc.exe' = $true
        'tessc.exe' = $true
        'tess-link.exe' = $true
        'tess-res.exe' = $true
        'tess-objdump.exe' = $true
        'readme.md' = $true
        'readme.zh-cn.md' = $true
        'license' = $true
    }
    $toolEntries = Get-ChildItem -LiteralPath $toolsDir -File |
        Sort-Object Name
    foreach ($tool in $toolEntries) {
        if ($reservedNames.ContainsKey($tool.Name.ToLowerInvariant())) {
            Stop-With 2 ("tool $($tool.Name) in $toolsDir conflicts with a built-in package file")
        }
        $toolFiles += $tool
        $toolNames[$tool.Name] = $true
    }
}

$runtimeDir = Join-Path $root 'runtime'
$runtimeArchive = Join-Path $runtimeDir 'prebuilt/x86_64-pc-windows-msvc/tessrt.lib'

# An installed Tess MSI sets TESS_RUNTIME_DIR / TESS_RUNTIME_ARCHIVE /
# TESS_LINK process-wide. Pin them to this repository's runtime and freshly
# built tools so the self-hosted tessc build never links an older installed
# runtime archive.
$env:TESS_RUNTIME_DIR = $runtimeDir
$env:TESS_RUNTIME_ARCHIVE = $runtimeArchive
$env:TESS_LINK = $tessLinkExe

if (-not $SkipBuild) {
    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if ($null -eq $cargo) {
        Stop-With 2 'cargo not found on PATH'
    }

    Write-Host '==> building tessrc (release)'
    & cargo build --manifest-path (Join-Path $root 'compiler/Cargo.toml') --release --locked `
        --bin tessrc --bin tess-link --bin tess-res --bin tess-objdump
    if ($LASTEXITCODE -ne 0) {
        Stop-With $LASTEXITCODE "cargo build failed (exit $LASTEXITCODE)"
    }

    foreach ($bin in @($tessrcExe, $tessLinkExe, $tessResExe, $tessObjdumpExe)) {
        if (-not (Test-Path -LiteralPath $bin -PathType Leaf)) {
            Stop-With 2 "build did not produce $bin"
        }
    }

    Write-Host "==> building tessc (self-hosted, with tessrc $version)"
    & (Join-Path $root 'compiler-tess/build.ps1') -Tessrc $tessrcExe
    if ($LASTEXITCODE -ne 0) {
        Stop-With $LASTEXITCODE "tessc build failed (exit $LASTEXITCODE)"
    }

    if (-not (Test-Path -LiteralPath $tesscExe -PathType Leaf)) {
        Stop-With 2 "build did not produce $tesscExe"
    }

    Write-Host '==> self-checking tessc (no diagnostics)'
    & $tesscExe --diag-digest (Join-Path $root 'compiler-tess/src/90_main.tess')
    if ($LASTEXITCODE -ne 0) {
        Stop-With 2 "tessc self-check failed (exit $LASTEXITCODE)"
    }
    Write-Host 'self-check: no diagnostics'
}

foreach ($bin in @($tessrcExe, $tessLinkExe, $tessResExe, $tessObjdumpExe, $tesscExe)) {
    if (-not (Test-Path -LiteralPath $bin -PathType Leaf)) {
        Stop-With 2 "build artifact not found: $bin"
    }
}
if (-not (Test-Path -LiteralPath $runtimeArchive -PathType Leaf)) {
    Stop-With 2 "runtime archive not found: $runtimeArchive"
}

$packagesDir = Join-Path $here 'packages'
$staging = Join-Path $packagesDir 'staging'
$filesRoot = Join-Path $staging 'files'
$outputDir = Join-Path $here 'output'
if (-not $Output) {
    $Output = Join-Path $outputDir "tess-$version-x64.msi"
}
$outMsi = [IO.Path]::GetFullPath($Output)
$outDir = Split-Path -Parent $outMsi
if (-not $outDir) { $outDir = (Get-Location).Path }
$tmpMsi = Join-Path $outDir ('.tess-' + $version + '-x64.msi.tmp')

function New-DeterministicGuid([string]$seed) {
    $md5 = [Security.Cryptography.MD5]::Create()
    try {
        $bytes = $md5.ComputeHash([Text.Encoding]::UTF8.GetBytes($seed))
    } finally {
        $md5.Dispose()
    }
    $bytes[6] = [byte](($bytes[6] -band 0x0F) -bor 0x30)
    $bytes[8] = [byte](($bytes[8] -band 0x3F) -bor 0x80)
    $hex = -join ($bytes | ForEach-Object { $_.ToString('X2') })
    return '{' + $hex.Substring(0, 8) + '-' + $hex.Substring(8, 4) + '-' + $hex.Substring(12, 4) + '-' + $hex.Substring(16, 4) + '-' + $hex.Substring(20, 12) + '}'
}

function Test-IsShortName([string]$name) {
    if ($name -notmatch '^[^.]{1,8}(\.[^.]{1,3})?$') { return $false }
    if ($name -match '[^A-Za-z0-9_.\-!#$%&()@^{}~]') { return $false }
    return $true
}

# Returns the MSI Filename field for a file or directory name: the plain name
# when it already fits 8.3, otherwise "SHORT~N.EXT|long name".
function Get-NameField([string]$name, [hashtable]$used) {
    if ((Test-IsShortName $name) -and (-not $used.ContainsKey($name))) {
        $used[$name] = $true
        return $name
    }
    $base = [IO.Path]::GetFileNameWithoutExtension($name)
    $ext = [IO.Path]::GetExtension($name).TrimStart('.')
    $sanBase = ($base.ToUpperInvariant() -replace '[^A-Z0-9]', '')
    $sanExt = ($ext.ToUpperInvariant() -replace '[^A-Z0-9]', '')
    if ($sanExt.Length -gt 3) { $sanExt = $sanExt.Substring(0, 3) }
    if ($sanBase.Length -eq 0) { $sanBase = 'FILE' }
    for ($n = 1; $n -lt 1000; $n++) {
        $suffix = '~' + [string]$n
        $prefixLen = 8 - $suffix.Length
        if ($prefixLen -lt 1) { break }
        $prefix = $sanBase
        if ($prefix.Length -gt $prefixLen) { $prefix = $prefix.Substring(0, $prefixLen) }
        $short = $prefix + $suffix
        if ($sanExt.Length -gt 0) { $short = $short + '.' + $sanExt }
        if (-not $used.ContainsKey($short)) {
            $used[$short] = $true
            return $short + '|' + $name
        }
    }
    Stop-With 2 "cannot generate a unique short name for $name"
}

$cleanup = -not $KeepStaging
$tmpCabDir = $null
$db = $null
$inst = $null

try {
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $filesRoot | Out-Null
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null

    Write-Host '==> staging package files'
    Copy-Item -LiteralPath $tessrcExe -Destination (Join-Path $filesRoot 'tessrc.exe')
    Copy-Item -LiteralPath $tesscExe -Destination (Join-Path $filesRoot 'tessc.exe')
    Copy-Item -LiteralPath $tessLinkExe -Destination (Join-Path $filesRoot 'tess-link.exe')
    Copy-Item -LiteralPath $tessResExe -Destination (Join-Path $filesRoot 'tess-res.exe')
    Copy-Item -LiteralPath $tessObjdumpExe -Destination (Join-Path $filesRoot 'tess-objdump.exe')
    Copy-Item -LiteralPath (Join-Path $root 'README.md') -Destination (Join-Path $filesRoot 'README.md')
    Copy-Item -LiteralPath (Join-Path $root 'README.zh-CN.md') -Destination (Join-Path $filesRoot 'README.zh-CN.md')
    Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination (Join-Path $filesRoot 'LICENSE')
    foreach ($tool in $toolFiles) {
        Copy-Item -LiteralPath $tool.FullName -Destination (Join-Path $filesRoot $tool.Name)
    }

    $stagedRuntime = Join-Path $filesRoot 'runtime'
    New-Item -ItemType Directory -Force -Path $stagedRuntime | Out-Null
    Copy-Item -LiteralPath (Join-Path $runtimeDir 'core') -Destination $stagedRuntime -Recurse
    Copy-Item -LiteralPath (Join-Path $runtimeDir 'platform') -Destination $stagedRuntime -Recurse
    $stagedPrebuiltDir = Join-Path $stagedRuntime 'prebuilt/x86_64-pc-windows-msvc'
    New-Item -ItemType Directory -Force -Path $stagedPrebuiltDir | Out-Null
    Copy-Item -LiteralPath $runtimeArchive -Destination (Join-Path $stagedPrebuiltDir 'tessrt.lib')

    # Keep the prebuilt archive newer than the runtime sources so tessrc never
    # tries to rebuild it into the (possibly read-only) install directory.
    $oldTime = [datetime]::new(2000, 1, 1, 0, 0, 0, [DateTimeKind]::Local)
    $archiveTime = [datetime]::new(2000, 1, 2, 0, 0, 0, [DateTimeKind]::Local)
    Get-ChildItem -LiteralPath (Join-Path $stagedRuntime 'core'), (Join-Path $stagedRuntime 'platform') -Recurse -File |
        ForEach-Object { $_.LastWriteTime = $oldTime }
    (Get-Item -LiteralPath (Join-Path $stagedPrebuiltDir 'tessrt.lib')).LastWriteTime = $archiveTime

    # Directory layout of the install tree.
    $dirDefs = [ordered]@{
        'INSTALLDIR'       = @{ Parent = 'ProgramFiles64Folder'; Name = 'Tess' }
        'RUNTIMEDIR'       = @{ Parent = 'INSTALLDIR'; Name = 'runtime' }
        'RUNTIMECORE'      = @{ Parent = 'RUNTIMEDIR'; Name = 'core' }
        'RUNTIMEPLATFORM'  = @{ Parent = 'RUNTIMEDIR'; Name = 'platform' }
        'PLATFORMLINUX'    = @{ Parent = 'RUNTIMEPLATFORM'; Name = 'linux' }
        'PLATFORMWINDOWS'  = @{ Parent = 'RUNTIMEPLATFORM'; Name = 'windows' }
        'RUNTIMEPREBUILT'  = @{ Parent = 'RUNTIMEDIR'; Name = 'prebuilt' }
        'PREBUILTTRIPLE'   = @{ Parent = 'RUNTIMEPREBUILT'; Name = 'x86_64-pc-windows-msvc' }
    }
    $dirKeyByRel = @{
        ''                                              = 'INSTALLDIR'
        'runtime'                                       = 'RUNTIMEDIR'
        'runtime\core'                                  = 'RUNTIMECORE'
        'runtime\platform'                              = 'RUNTIMEPLATFORM'
        'runtime\platform\linux'                        = 'PLATFORMLINUX'
        'runtime\platform\windows'                      = 'PLATFORMWINDOWS'
        'runtime\prebuilt'                              = 'RUNTIMEPREBUILT'
        'runtime\prebuilt\x86_64-pc-windows-msvc'       = 'PREBUILTTRIPLE'
    }

    $usedByDirKey = @{}
    $usedByDirKey['ProgramFiles64Folder'] = @{}
    foreach ($dirKey in $dirDefs.Keys) { $usedByDirKey[$dirKey] = @{} }
    $dirDefaultFields = @{}
    foreach ($dirKey in $dirDefs.Keys) {
        $def = $dirDefs[$dirKey]
        $dirDefaultFields[$dirKey] = Get-NameField $def.Name $usedByDirKey[$def.Parent]
    }

    # Enumerate and sort files (the cabinet and File table must share order).
    $relPaths = New-Object System.Collections.Generic.List[string]
    foreach ($file in (Get-ChildItem -LiteralPath $filesRoot -Recurse -File)) {
        $rel = $file.FullName.Substring($filesRoot.Length).TrimStart('\')
        $relPaths.Add($rel)
    }
    $relPaths.Sort([StringComparer]::OrdinalIgnoreCase)

    $files = @()
    $seq = 0
    $compKeys = @{}
    foreach ($rel in $relPaths) {
        $seq = $seq + 1
        $full = Join-Path $filesRoot $rel
        $item = Get-Item -LiteralPath $full
        $leaf = [IO.Path]::GetFileName($rel)
        $dirRel = [IO.Path]::GetDirectoryName($rel)
        if ($null -eq $dirRel) { $dirRel = '' }
        if (-not $dirKeyByRel.ContainsKey($dirRel)) {
            Stop-With 2 "unexpected staged file location: $rel"
        }
        $dirKey = $dirKeyByRel[$dirRel]

        $compName = $null
        if ($dirKey -eq 'INSTALLDIR') {
            if ($leaf -match '^(tessrc|tessc|tess-link|tess-res|tess-objdump)\.exe$' -or $toolNames.ContainsKey($leaf)) {
                $compName = 'CompBin'
            } elseif ($leaf -in @('README.md', 'README.zh-CN.md', 'LICENSE')) {
                $compName = 'CompDocs'
            } else {
                Stop-With 2 "unexpected staged file at install root: $rel"
            }
        } elseif ($dirKey -eq 'RUNTIMECORE') {
            $compName = 'CompRuntimeCore'
        } elseif ($dirKey -eq 'PLATFORMLINUX') {
            $compName = 'CompPlatformLinux'
        } elseif ($dirKey -eq 'PLATFORMWINDOWS') {
            $compName = 'CompPlatformWindows'
        } elseif ($dirKey -eq 'PREBUILTTRIPLE') {
            $compName = 'CompPrebuilt'
        } else {
            Stop-With 2 "unexpected staged file directory: $rel"
        }

        $fileKey = 'F' + $seq.ToString('D4')
        if (-not $compKeys.ContainsKey($compName)) { $compKeys[$compName] = $fileKey }
        $nameField = Get-NameField $leaf $usedByDirKey[$dirKey]
        $files += [pscustomobject]@{
            Rel      = $rel
            Full     = $full
            FileKey  = $fileKey
            FileName = $nameField
            Size     = [int]$item.Length
            Sequence = $seq
            Component = $compName
        }
    }
    if ($files.Count -eq 0) { Stop-With 2 'no files staged' }

    Write-Host '==> building disk1.cab'
    $ddfPath = Join-Path $staging 'disk1.ddf'
    $cabPath = Join-Path $staging 'disk1.cab'
    if (Test-Path -LiteralPath $cabPath) { Remove-Item -LiteralPath $cabPath -Force }
    $ddfLines = New-Object System.Collections.Generic.List[string]
    $ddfLines.Add('.OPTION EXPLICIT')
    $ddfLines.Add('.Set Cabinet=on')
    $ddfLines.Add('.Set Compress=on')
    $ddfLines.Add('.Set CompressionType=LZX')
    $ddfLines.Add('.Set CompressionMemory=21')
    $ddfLines.Add('.Set MaxDiskSize=0')
    $ddfLines.Add('.Set CabinetNameTemplate=disk1.cab')
    $ddfLines.Add('.Set DiskDirectory1=..')
    foreach ($f in $files) {
        $ddfLines.Add('"' + $f.Rel + '" ' + $f.FileKey)
    }
    [IO.File]::WriteAllLines($ddfPath, $ddfLines, [Text.Encoding]::ASCII)
    Push-Location -LiteralPath $filesRoot
    try {
        & $makecab /F $ddfPath | Out-Null
        if ($LASTEXITCODE -ne 0) {
            Stop-With $LASTEXITCODE "makecab failed (exit $LASTEXITCODE)"
        }
    } finally {
        Pop-Location
        Remove-Item -LiteralPath (Join-Path $filesRoot 'setup.inf') -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath (Join-Path $filesRoot 'setup.rpt') -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath (Join-Path $filesRoot 'disk2') -Recurse -Force -ErrorAction SilentlyContinue
    }
    if (-not (Test-Path -LiteralPath $cabPath -PathType Leaf)) {
        Stop-With 2 "makecab did not produce $cabPath"
    }

    Write-Host '==> creating MSI database'
    if (Test-Path -LiteralPath $tmpMsi) { Remove-Item -LiteralPath $tmpMsi -Force }
    $inst = New-Object -ComObject WindowsInstaller.Installer
    $db = $inst.OpenDatabase($tmpMsi, 3)
    $bt = [string][char]96

    function Invoke-MsiSql([string]$sql) {
        $view = $db.OpenView($sql)
        try {
            $view.Execute()
        } finally {
            $view.Close()
        }
    }

    function Add-MsiRow([string]$table, [string[]]$cols, [object[]]$vals) {
        $colParts = @()
        $valParts = @()
        for ($i = 0; $i -lt $cols.Count; $i++) {
            $colParts += ($bt + $cols[$i] + $bt)
            $v = $vals[$i]
            if ($null -eq $v) {
                $valParts += 'NULL'
            } elseif ($v -is [int] -or $v -is [int16] -or $v -is [int32] -or $v -is [int64] -or $v -is [double]) {
                $valParts += [string]$v
            } else {
                $valParts += "'" + ([string]$v).Replace("'", "''") + "'"
            }
        }
        $sql = 'INSERT INTO ' + $bt + $table + $bt + ' (' + ($colParts -join ', ') + ') VALUES (' + ($valParts -join ', ') + ')'
        Invoke-MsiSql $sql
    }

    $q = $bt
    Invoke-MsiSql "CREATE TABLE ${q}Property${q} (${q}Property${q} CHAR(72) NOT NULL, ${q}Value${q} LONGCHAR LOCALIZABLE PRIMARY KEY ${q}Property${q})"
    Invoke-MsiSql "CREATE TABLE ${q}Directory${q} (${q}Directory${q} CHAR(72) NOT NULL, ${q}Directory_Parent${q} CHAR(72), ${q}DefaultDir${q} CHAR(255) NOT NULL LOCALIZABLE PRIMARY KEY ${q}Directory${q})"
    Invoke-MsiSql "CREATE TABLE ${q}Component${q} (${q}Component${q} CHAR(72) NOT NULL, ${q}ComponentId${q} CHAR(38), ${q}Directory_${q} CHAR(72) NOT NULL, ${q}Attributes${q} SHORT NOT NULL, ${q}Condition${q} CHAR(255), ${q}KeyPath${q} CHAR(72) PRIMARY KEY ${q}Component${q})"
    Invoke-MsiSql "CREATE TABLE ${q}File${q} (${q}File${q} CHAR(72) NOT NULL, ${q}Component_${q} CHAR(72) NOT NULL, ${q}FileName${q} CHAR(255) NOT NULL LOCALIZABLE, ${q}FileSize${q} LONG NOT NULL, ${q}Version${q} CHAR(72), ${q}Language${q} CHAR(20), ${q}Attributes${q} SHORT, ${q}Sequence${q} SHORT NOT NULL PRIMARY KEY ${q}File${q})"
    Invoke-MsiSql "CREATE TABLE ${q}Media${q} (${q}DiskId${q} SHORT NOT NULL, ${q}LastSequence${q} SHORT NOT NULL, ${q}DiskPrompt${q} CHAR(64) LOCALIZABLE, ${q}Cabinet${q} CHAR(255), ${q}VolumeLabel${q} CHAR(32), ${q}Source${q} CHAR(72) PRIMARY KEY ${q}DiskId${q})"
    Invoke-MsiSql "CREATE TABLE ${q}Feature${q} (${q}Feature${q} CHAR(38) NOT NULL, ${q}Feature_Parent${q} CHAR(38), ${q}Title${q} CHAR(64) LOCALIZABLE, ${q}Description${q} CHAR(255) LOCALIZABLE, ${q}Display${q} SHORT, ${q}Level${q} SHORT NOT NULL, ${q}Directory_${q} CHAR(72), ${q}Attributes${q} SHORT NOT NULL PRIMARY KEY ${q}Feature${q})"
    Invoke-MsiSql "CREATE TABLE ${q}FeatureComponents${q} (${q}Feature_${q} CHAR(38) NOT NULL, ${q}Component_${q} CHAR(72) NOT NULL PRIMARY KEY ${q}Feature_${q}, ${q}Component_${q})"
    Invoke-MsiSql "CREATE TABLE ${q}Environment${q} (${q}Environment${q} CHAR(255) NOT NULL, ${q}Name${q} CHAR(255) NOT NULL LOCALIZABLE, ${q}Value${q} CHAR(255) LOCALIZABLE, ${q}Component_${q} CHAR(72) NOT NULL PRIMARY KEY ${q}Environment${q})"
    Invoke-MsiSql "CREATE TABLE ${q}Registry${q} (${q}Registry${q} CHAR(72) NOT NULL, ${q}Root${q} SHORT NOT NULL, ${q}Key${q} CHAR(255) NOT NULL LOCALIZABLE, ${q}Name${q} CHAR(255) LOCALIZABLE, ${q}Value${q} CHAR(255) LOCALIZABLE, ${q}Component_${q} CHAR(72) NOT NULL PRIMARY KEY ${q}Registry${q})"
    Invoke-MsiSql "CREATE TABLE ${q}Upgrade${q} (${q}UpgradeCode${q} CHAR(38) NOT NULL, ${q}VersionMin${q} CHAR(20), ${q}VersionMax${q} CHAR(20), ${q}Language${q} CHAR(255), ${q}Attributes${q} LONG NOT NULL, ${q}Remove${q} CHAR(255), ${q}ActionProperty${q} CHAR(72) NOT NULL PRIMARY KEY ${q}UpgradeCode${q}, ${q}VersionMin${q}, ${q}VersionMax${q}, ${q}Language${q}, ${q}Attributes${q})"
    Invoke-MsiSql "CREATE TABLE ${q}InstallExecuteSequence${q} (${q}Action${q} CHAR(72) NOT NULL, ${q}Condition${q} CHAR(255), ${q}Sequence${q} SHORT PRIMARY KEY ${q}Action${q})"
    Invoke-MsiSql "CREATE TABLE ${q}InstallUISequence${q} (${q}Action${q} CHAR(72) NOT NULL, ${q}Condition${q} CHAR(255), ${q}Sequence${q} SHORT PRIMARY KEY ${q}Action${q})"
    Invoke-MsiSql "CREATE TABLE ${q}AdminExecuteSequence${q} (${q}Action${q} CHAR(72) NOT NULL, ${q}Condition${q} CHAR(255), ${q}Sequence${q} SHORT PRIMARY KEY ${q}Action${q})"
    Invoke-MsiSql "CREATE TABLE ${q}AdminUISequence${q} (${q}Action${q} CHAR(72) NOT NULL, ${q}Condition${q} CHAR(255), ${q}Sequence${q} SHORT PRIMARY KEY ${q}Action${q})"
    Invoke-MsiSql "CREATE TABLE ${q}Dialog${q} (${q}Dialog${q} CHAR(72) NOT NULL, ${q}HCentering${q} SHORT NOT NULL, ${q}VCentering${q} SHORT NOT NULL, ${q}Width${q} SHORT NOT NULL, ${q}Height${q} SHORT NOT NULL, ${q}Attributes${q} LONG NOT NULL, ${q}Title${q} CHAR(128) LOCALIZABLE, ${q}Control_First${q} CHAR(50) NOT NULL, ${q}Control_Default${q} CHAR(50), ${q}Control_Cancel${q} CHAR(50) PRIMARY KEY ${q}Dialog${q})"
    Invoke-MsiSql "CREATE TABLE ${q}Control${q} (${q}Dialog_${q} CHAR(72) NOT NULL, ${q}Control${q} CHAR(50) NOT NULL, ${q}Type${q} CHAR(20) NOT NULL, ${q}X${q} SHORT NOT NULL, ${q}Y${q} SHORT NOT NULL, ${q}Width${q} SHORT NOT NULL, ${q}Height${q} SHORT NOT NULL, ${q}Attributes${q} LONG NOT NULL, ${q}Property${q} CHAR(50), ${q}Text${q} CHAR(200) LOCALIZABLE, ${q}Control_Next${q} CHAR(50), ${q}Help${q} CHAR(50) PRIMARY KEY ${q}Dialog_${q}, ${q}Control${q})"
    Invoke-MsiSql "CREATE TABLE ${q}ControlEvent${q} (${q}Dialog_${q} CHAR(72) NOT NULL, ${q}Control_${q} CHAR(50) NOT NULL, ${q}Event${q} CHAR(50) NOT NULL, ${q}Argument${q} CHAR(255) NOT NULL LOCALIZABLE, ${q}Condition${q} CHAR(255), ${q}Ordering${q} SHORT NOT NULL PRIMARY KEY ${q}Dialog_${q}, ${q}Control_${q}, ${q}Event${q}, ${q}Argument${q})"
    Invoke-MsiSql "CREATE TABLE ${q}TextStyle${q} (${q}TextStyle${q} CHAR(50) NOT NULL, ${q}FaceName${q} CHAR(32) NOT NULL LOCALIZABLE, ${q}Size${q} SHORT NOT NULL, ${q}Color${q} LONG, ${q}StyleBits${q} SHORT PRIMARY KEY ${q}TextStyle${q})"

    $upgradeCode = New-DeterministicGuid 'Tess Language Compiler Upgrade Code'
    $productCode = New-DeterministicGuid ("Tess Language Compiler Product Code $msiVersion")
    $packageCode = New-DeterministicGuid ("Tess Language Compiler Package Code $msiVersion")

    # Property table
    $props = @(
        @('ProductCode', $productCode),
        @('UpgradeCode', $upgradeCode),
        @('ProductName', 'Tess Language Compiler'),
        @('ProductVersion', $msiVersion),
        @('ProductLanguage', '1033'),
        @('Manufacturer', $Manufacturer),
        @('ALLUSERS', '2'),
        @('MSIINSTALLPERUSER', '1'),
        @('SecureCustomProperties', 'INSTALLDIR;MSIINSTALLPERUSER;OLDTESSPRODUCTS'),
        @('ARPNOMODIFY', '1'),
        @('ARPNOREPAIR', '1'),
        @('ARPCOMMENTS', 'Tess AI programming language compiler toolchain'),
        @('WIXUI_INSTALLDIR', 'INSTALLDIR'),
        @('DefaultUIFont', 'TessUIFont'),
        @('ErrorDialog', 'ErrorDlg')
    )
    foreach ($p in $props) {
        Add-MsiRow 'Property' @('Property', 'Value') @($p[0], $p[1])
    }

    # Directory table
    Add-MsiRow 'Directory' @('Directory', 'Directory_Parent', 'DefaultDir') @('TARGETDIR', $null, 'SourceDir')
    Add-MsiRow 'Directory' @('Directory', 'Directory_Parent', 'DefaultDir') @('ProgramFiles64Folder', 'TARGETDIR', '.')
    foreach ($dirKey in $dirDefs.Keys) {
        Add-MsiRow 'Directory' @('Directory', 'Directory_Parent', 'DefaultDir') @($dirKey, $dirDefs[$dirKey].Parent, $dirDefaultFields[$dirKey])
    }

    # Component table
    $componentDefs = [ordered]@{
        'CompBin'             = @{ Dir = 'INSTALLDIR'; Attr = 256; Condition = $null }
        'CompDocs'            = @{ Dir = 'INSTALLDIR'; Attr = 256; Condition = $null }
        'CompRuntimeCore'     = @{ Dir = 'RUNTIMECORE'; Attr = 256; Condition = $null }
        'CompPlatformLinux'   = @{ Dir = 'PLATFORMLINUX'; Attr = 256; Condition = $null }
        'CompPlatformWindows' = @{ Dir = 'PLATFORMWINDOWS'; Attr = 256; Condition = $null }
        'CompPrebuilt'        = @{ Dir = 'PREBUILTTRIPLE'; Attr = 256; Condition = $null }
        'CompEnvMachine'      = @{ Dir = 'INSTALLDIR'; Attr = 260; Condition = 'ALLUSERS = 1' }
        'CompEnvUser'         = @{ Dir = 'INSTALLDIR'; Attr = 260; Condition = 'NOT ALLUSERS' }
    }
    foreach ($compName in $componentDefs.Keys) {
        if ($compName -eq 'CompEnvMachine') { $keyPath = 'RegMachine' }
        elseif ($compName -eq 'CompEnvUser') { $keyPath = 'RegUser' }
        else {
            if (-not $compKeys.ContainsKey($compName)) {
                Stop-With 2 "no files assigned to component $compName"
            }
            $keyPath = $compKeys[$compName]
        }
        $compId = New-DeterministicGuid ("Tess Language Compiler Component $msiVersion $compName")
        $def = $componentDefs[$compName]
        Add-MsiRow 'Component' @('Component', 'ComponentId', 'Directory_', 'Attributes', 'Condition', 'KeyPath') @($compName, $compId, $def.Dir, $def.Attr, $def.Condition, $keyPath)
    }

    # File table + Media table
    foreach ($f in $files) {
        Add-MsiRow 'File' @('File', 'Component_', 'FileName', 'FileSize', 'Version', 'Language', 'Attributes', 'Sequence') @($f.FileKey, $f.Component, $f.FileName, $f.Size, $null, $null, 16384, $f.Sequence)
    }
    Add-MsiRow 'Media' @('DiskId', 'LastSequence', 'DiskPrompt', 'Cabinet', 'VolumeLabel', 'Source') @(1, $files.Count, 'Tess Language Compiler', '#disk1.cab', $null, $null)

    # Feature tables
    Add-MsiRow 'Feature' @('Feature', 'Feature_Parent', 'Title', 'Description', 'Display', 'Level', 'Directory_', 'Attributes') @('Main', $null, 'Tess Language Compiler', 'Tess compiler toolchain (tessrc, tessc, tess-link, tess-res, tess-objdump, extra tools, runtime)', 1, 1, 'INSTALLDIR', 0)
    foreach ($compName in $componentDefs.Keys) {
        Add-MsiRow 'FeatureComponents' @('Feature_', 'Component_') @('Main', $compName)
    }

    # Registry key paths for the dual-purpose environment components.
    Add-MsiRow 'Registry' @('Registry', 'Root', 'Key', 'Name', 'Value', 'Component_') @('RegMachine', -1, 'Software\Tess\Installer', 'MachineContext', '1', 'CompEnvMachine')
    Add-MsiRow 'Registry' @('Registry', 'Root', 'Key', 'Name', 'Value', 'Component_') @('RegUser', -1, 'Software\Tess\Installer', 'UserContext', '1', 'CompEnvUser')

    # Environment table (machine component uses * system prefix; user component
    # writes to the user environment).
    $envMachine = @(
        @('EnvMRuntimeDir', 'TESS_RUNTIME_DIR', '[INSTALLDIR]runtime'),
        @('EnvMLink', 'TESS_LINK', '[INSTALLDIR]tess-link.exe'),
        @('EnvMRuntimeArchive', 'TESS_RUNTIME_ARCHIVE', '[INSTALLDIR]runtime\prebuilt\x86_64-pc-windows-msvc\tessrt.lib'),
        @('EnvMPath', 'PATH', '[~];[INSTALLDIR]')
    )
    $envUser = @(
        @('EnvURuntimeDir', 'TESS_RUNTIME_DIR', '[INSTALLDIR]runtime'),
        @('EnvULink', 'TESS_LINK', '[INSTALLDIR]tess-link.exe'),
        @('EnvURuntimeArchive', 'TESS_RUNTIME_ARCHIVE', '[INSTALLDIR]runtime\prebuilt\x86_64-pc-windows-msvc\tessrt.lib'),
        @('EnvUPath', 'PATH', '[~];[INSTALLDIR]')
    )
    foreach ($row in $envMachine) {
        $envName = '=-*' + [string]$row[1]
        Add-MsiRow 'Environment' @('Environment', 'Name', 'Value', 'Component_') @($row[0], $envName, $row[2], 'CompEnvMachine')
    }
    foreach ($row in $envUser) {
        $envName = '=-' + [string]$row[1]
        Add-MsiRow 'Environment' @('Environment', 'Name', 'Value', 'Component_') @($row[0], $envName, $row[2], 'CompEnvUser')
    }

    # Upgrade table: remove older installations of the same UpgradeCode.
    Add-MsiRow 'Upgrade' @('UpgradeCode', 'VersionMin', 'VersionMax', 'Language', 'Attributes', 'Remove', 'ActionProperty') @($upgradeCode, $null, $msiVersion, $null, 0, $null, 'OLDTESSPRODUCTS')

    # Standard action sequences.
    $executeSeq = @(
        @('FindRelatedProducts', $null, 25),
        @('ValidateProductID', $null, 700),
        @('CostInitialize', $null, 800),
        @('FileCost', $null, 900),
        @('CostFinalize', $null, 1000),
        @('InstallValidate', $null, 1400),
        @('RemoveExistingProducts', $null, 1401),
        @('InstallInitialize', $null, 1500),
        @('ProcessComponents', $null, 1600),
        @('UnpublishFeatures', $null, 1800),
        @('RemoveFiles', $null, 3500),
        @('RemoveRegistryValues', $null, 3600),
        @('RemoveEnvironmentStrings', $null, 3900),
        @('InstallFiles', $null, 4000),
        @('WriteRegistryValues', $null, 5000),
        @('WriteEnvironmentStrings', $null, 5200),
        @('RegisterUser', $null, 6000),
        @('RegisterProduct', $null, 6100),
        @('PublishFeatures', $null, 6300),
        @('PublishProduct', $null, 6400),
        @('InstallFinalize', $null, 6600)
    )
    foreach ($row in $executeSeq) {
        Add-MsiRow 'InstallExecuteSequence' @('Action', 'Condition', 'Sequence') @($row[0], $row[1], $row[2])
    }
    $uiSeq = @(
        @('FindRelatedProducts', $null, 25),
        @('LaunchConditions', $null, 100),
        @('ValidateProductID', $null, 700),
        @('CostInitialize', $null, 800),
        @('FileCost', $null, 900),
        @('CostFinalize', $null, 1000),
        @('WelcomeDlg', 'NOT Installed', 1297),
        @('MaintenanceWelcomeDlg', 'Installed AND NOT RESUME AND NOT Preselected AND NOT PATCH', 1298),
        @('ProgressDlg', $null, 1299),
        @('ExecuteAction', $null, 1300),
        @('ExitDialog', $null, -1),
        @('UserExit', $null, -2),
        @('FatalError', $null, -3)
    )
    foreach ($row in $uiSeq) {
        Add-MsiRow 'InstallUISequence' @('Action', 'Condition', 'Sequence') @($row[0], $row[1], $row[2])
    }
    $adminSeq = @(
        @('CostInitialize', $null, 800),
        @('FileCost', $null, 900),
        @('CostFinalize', $null, 1000),
        @('InstallValidate', $null, 1400),
        @('InstallInitialize', $null, 1500),
        @('InstallAdminPackage', $null, 3900),
        @('InstallFiles', $null, 4000),
        @('InstallFinalize', $null, 6600)
    )
    foreach ($row in $adminSeq) {
        Add-MsiRow 'AdminExecuteSequence' @('Action', 'Condition', 'Sequence') @($row[0], $row[1], $row[2])
    }
    $adminUiSeq = @(
        @('CostInitialize', $null, 800),
        @('FileCost', $null, 900),
        @('CostFinalize', $null, 1000),
        @('ExecuteAction', $null, 1300)
    )
    foreach ($row in $adminUiSeq) {
        Add-MsiRow 'AdminUISequence' @('Action', 'Condition', 'Sequence') @($row[0], $row[1], $row[2])
    }

    # ------------------------------------------------------------------
    # Wizard UI: Dialog / Control / ControlEvent / TextStyle tables.
    # Mirrors the standard MSI internal-UI layout: dialogs are scheduled in
    # InstallUISequence (WelcomeDlg / MaintenanceWelcomeDlg at 1297/1298,
    # ProgressDlg at 1299 before ExecuteAction at 1300), and ExitDialog /
    # UserExit / FatalError are shown on exit through negative sequences.
    # INSTALLDIR editing uses the standard indirect property pattern
    # (WIXUI_INSTALLDIR holds the directory key INSTALLDIR).
    # ------------------------------------------------------------------
    $textStyles = @(
        @('TessUIFont', 'Tahoma', 8, $null, $null),
        @('TessUIFontTitle', 'Tahoma', 9, $null, 1),
        @('TessUIFontBigger', 'Tahoma', 12, $null, $null)
    )
    foreach ($row in $textStyles) {
        Add-MsiRow 'TextStyle' @('TextStyle', 'FaceName', 'Size', 'Color', 'StyleBits') @($row[0], $row[1], $row[2], $row[3], $row[4])
    }

    # Dialog: Dialog, Width, Height, Attributes, Title, Control_First, Control_Default, Control_Cancel
    $dialogDefs = @(
        @('WelcomeDlg', 370, 270, 7, '[ProductName] Setup', 'Next', 'Next', 'Cancel'),
        @('InstallDirDlg', 370, 270, 7, '[ProductName] Setup', 'Next', 'Next', 'Cancel'),
        @('BrowseDlg', 370, 270, 7, '[ProductName] Setup', 'PathEdit', 'OK', 'Cancel'),
        @('VerifyReadyDlg', 370, 270, 7, '[ProductName] Setup', 'Install', 'Install', 'Cancel'),
        @('MaintenanceWelcomeDlg', 370, 270, 7, '[ProductName] Setup', 'Repair', 'Repair', 'Cancel'),
        @('CancelDlg', 260, 85, 7, '[ProductName] Setup', 'No', 'No', 'No'),
        @('ProgressDlg', 370, 270, 5, '[ProductName] Setup', 'Cancel', 'Cancel', 'Cancel'),
        @('ExitDialog', 370, 270, 7, '[ProductName] Setup', 'Finish', 'Finish', 'Finish'),
        @('UserExit', 370, 270, 7, '[ProductName] Setup', 'Finish', 'Finish', 'Finish'),
        @('FatalError', 370, 270, 7, '[ProductName] Setup', 'Finish', 'Finish', 'Finish'),
        @('ErrorDlg', 270, 105, 65543, '[ProductName] Setup', 'ErrorText', $null, $null)
    )
    foreach ($row in $dialogDefs) {
        Add-MsiRow 'Dialog' @('Dialog', 'HCentering', 'VCentering', 'Width', 'Height', 'Attributes', 'Title', 'Control_First', 'Control_Default', 'Control_Cancel') @($row[0], 50, 50, $row[1], $row[2], $row[3], $row[4], $row[5], $row[6], $row[7])
    }

    # Control: Dialog_, Control, Type, X, Y, Width, Height, Attributes, Property, Text, Control_Next
    # Every dialog's Control_Next pointers must form one cycle through all of its
    # controls (Windows Installer validation error 2809/2810 otherwise).
    $controlDefs = @(
        # WelcomeDlg
        @('WelcomeDlg', 'Title', 'Text', 25, 20, 320, 40, 196611, $null, '{\TessUIFontBigger}Welcome to the [ProductName] Setup Wizard', 'Description'),
        @('WelcomeDlg', 'Description', 'Text', 25, 75, 320, 90, 196611, $null, 'The Setup Wizard will install [ProductName] on your computer. Click Next to continue or Cancel to exit the Setup Wizard.', 'BottomLine'),
        @('WelcomeDlg', 'BottomLine', 'Line', 0, 234, 360, 0, 1, $null, $null, 'Back'),
        @('WelcomeDlg', 'Back', 'PushButton', 156, 243, 56, 17, 1, $null, '&Back', 'Next'),
        @('WelcomeDlg', 'Next', 'PushButton', 212, 243, 80, 17, 3, $null, '&Next >', 'Cancel'),
        @('WelcomeDlg', 'Cancel', 'PushButton', 304, 243, 56, 17, 3, $null, 'Cancel', 'Title'),

        # InstallDirDlg
        @('InstallDirDlg', 'Title', 'Text', 25, 20, 320, 20, 196611, $null, '{\TessUIFontTitle}Destination Folder', 'Description'),
        @('InstallDirDlg', 'Description', 'Text', 25, 45, 320, 30, 196611, $null, 'Click Next to install to the default folder or click Change to choose another folder.', 'FolderLabel'),
        @('InstallDirDlg', 'FolderLabel', 'Text', 25, 88, 320, 12, 131075, $null, 'Install [ProductName] to:', 'Folder'),
        @('InstallDirDlg', 'Folder', 'PathEdit', 25, 104, 320, 18, 11, 'WIXUI_INSTALLDIR', $null, 'ChangeFolder'),
        @('InstallDirDlg', 'ChangeFolder', 'PushButton', 25, 130, 56, 17, 3, $null, '&Change...', 'BottomLine'),
        @('InstallDirDlg', 'BottomLine', 'Line', 0, 234, 360, 0, 1, $null, $null, 'Back'),
        @('InstallDirDlg', 'Back', 'PushButton', 156, 243, 56, 17, 3, $null, '&Back', 'Next'),
        @('InstallDirDlg', 'Next', 'PushButton', 212, 243, 80, 17, 3, $null, '&Next >', 'Cancel'),
        @('InstallDirDlg', 'Cancel', 'PushButton', 304, 243, 56, 17, 3, $null, 'Cancel', 'Title'),

        # BrowseDlg
        @('BrowseDlg', 'Title', 'Text', 25, 20, 320, 15, 196611, $null, '{\TessUIFontTitle}Change destination folder', 'Description'),
        @('BrowseDlg', 'Description', 'Text', 25, 38, 320, 15, 196611, $null, 'Browse to the destination folder.', 'ComboLabel'),
        @('BrowseDlg', 'ComboLabel', 'Text', 25, 58, 44, 10, 3, $null, '&Look in:', 'DirectoryCombo'),
        @('BrowseDlg', 'DirectoryCombo', 'DirectoryCombo', 70, 55, 250, 80, 393227, '_BrowseProperty', $null, 'DirectoryList'),
        @('BrowseDlg', 'DirectoryList', 'DirectoryList', 25, 83, 320, 60, 15, '_BrowseProperty', $null, 'Up'),
        @('BrowseDlg', 'Up', 'PushButton', 25, 148, 56, 17, 3, $null, '&Up', 'NewFolder'),
        @('BrowseDlg', 'NewFolder', 'PushButton', 85, 148, 80, 17, 3, $null, '&New Folder', 'PathLabel'),
        @('BrowseDlg', 'PathLabel', 'Text', 25, 188, 320, 10, 3, $null, '&Folder name:', 'PathEdit'),
        @('BrowseDlg', 'PathEdit', 'PathEdit', 25, 202, 320, 18, 11, '_BrowseProperty', $null, 'BottomLine'),
        @('BrowseDlg', 'BottomLine', 'Line', 0, 234, 360, 0, 1, $null, $null, 'OK'),
        @('BrowseDlg', 'OK', 'PushButton', 240, 243, 56, 17, 3, $null, 'OK', 'Cancel'),
        @('BrowseDlg', 'Cancel', 'PushButton', 304, 243, 56, 17, 3, $null, 'Cancel', 'Title'),

        # VerifyReadyDlg
        @('VerifyReadyDlg', 'Title', 'Text', 25, 20, 320, 20, 196611, $null, '{\TessUIFontTitle}Ready to install [ProductName]', 'InstallText'),
        @('VerifyReadyDlg', 'InstallText', 'Text', 25, 60, 320, 90, 196611, $null, 'Click Install to begin the installation. Click Back to review or change installation settings. Click Cancel to exit the Setup Wizard.', 'BottomLine'),
        @('VerifyReadyDlg', 'BottomLine', 'Line', 0, 234, 360, 0, 1, $null, $null, 'Back'),
        @('VerifyReadyDlg', 'Back', 'PushButton', 156, 243, 56, 17, 3, $null, '&Back', 'Install'),
        @('VerifyReadyDlg', 'Install', 'PushButton', 212, 243, 80, 17, 3, $null, '&Install', 'Cancel'),
        @('VerifyReadyDlg', 'Cancel', 'PushButton', 304, 243, 56, 17, 3, $null, 'Cancel', 'Title'),

        # MaintenanceWelcomeDlg (already installed: repair or remove)
        @('MaintenanceWelcomeDlg', 'Title', 'Text', 25, 20, 320, 40, 196611, $null, '{\TessUIFontBigger}Welcome to the [ProductName] Setup Wizard', 'Description'),
        @('MaintenanceWelcomeDlg', 'Description', 'Text', 25, 75, 320, 90, 196611, $null, '[ProductName] is already installed. Click Repair to repair the installation or Remove to uninstall it. Click Cancel to exit the Setup Wizard.', 'BottomLine'),
        @('MaintenanceWelcomeDlg', 'BottomLine', 'Line', 0, 234, 360, 0, 1, $null, $null, 'Cancel'),
        @('MaintenanceWelcomeDlg', 'Cancel', 'PushButton', 156, 243, 56, 17, 3, $null, 'Cancel', 'Repair'),
        @('MaintenanceWelcomeDlg', 'Repair', 'PushButton', 212, 243, 80, 17, 3, $null, '&Repair', 'Remove'),
        @('MaintenanceWelcomeDlg', 'Remove', 'PushButton', 304, 243, 56, 17, 3, $null, '&Remove', 'Title'),

        # CancelDlg
        @('CancelDlg', 'Text', 'Text', 20, 15, 220, 30, 3, $null, 'Are you sure you want to cancel [ProductName] Setup?', 'Yes'),
        @('CancelDlg', 'Yes', 'PushButton', 60, 55, 56, 17, 3, $null, '&Yes', 'No'),
        @('CancelDlg', 'No', 'PushButton', 140, 55, 56, 17, 3, $null, '&No', 'Text'),

        # ProgressDlg (ActionText / ProgressBar names are updated by msiexec)
        @('ProgressDlg', 'Title', 'Text', 25, 20, 320, 20, 196611, $null, '{\TessUIFontTitle}[ProductName] Setup', 'PageText'),
        @('ProgressDlg', 'PageText', 'Text', 25, 45, 320, 20, 3, $null, 'Please wait while the Setup Wizard completes the installation.', 'StatusLabel'),
        @('ProgressDlg', 'StatusLabel', 'Text', 25, 70, 50, 10, 3, $null, 'Status:', 'ActionText'),
        @('ProgressDlg', 'ActionText', 'Text', 78, 70, 270, 10, 3, $null, $null, 'ProgressBar'),
        @('ProgressDlg', 'ProgressBar', 'ProgressBar', 25, 88, 320, 10, 65537, $null, 'Progress done', 'BottomLine'),
        @('ProgressDlg', 'BottomLine', 'Line', 0, 234, 360, 0, 1, $null, $null, 'Cancel'),
        @('ProgressDlg', 'Cancel', 'PushButton', 304, 243, 56, 17, 3, $null, 'Cancel', 'Title'),

        # ExitDialog
        @('ExitDialog', 'Title', 'Text', 25, 20, 320, 40, 196611, $null, '{\TessUIFontBigger}Completed the [ProductName] Setup Wizard', 'Description'),
        @('ExitDialog', 'Description', 'Text', 25, 80, 320, 60, 196611, $null, 'Click the Finish button to exit the Setup Wizard.', 'BottomLine'),
        @('ExitDialog', 'BottomLine', 'Line', 0, 234, 360, 0, 1, $null, $null, 'Finish'),
        @('ExitDialog', 'Finish', 'PushButton', 304, 243, 56, 17, 3, $null, '&Finish', 'Title'),

        # UserExit
        @('UserExit', 'Title', 'Text', 25, 20, 320, 40, 196611, $null, '{\TessUIFontBigger}[ProductName] Setup Wizard was interrupted', 'Description'),
        @('UserExit', 'Description', 'Text', 25, 80, 320, 80, 196611, $null, '[ProductName] Setup was interrupted. Your system has not been modified. To install this program later, run Setup again. Click Finish to exit.', 'BottomLine'),
        @('UserExit', 'BottomLine', 'Line', 0, 234, 360, 0, 1, $null, $null, 'Finish'),
        @('UserExit', 'Finish', 'PushButton', 304, 243, 56, 17, 3, $null, '&Finish', 'Title'),

        # FatalError
        @('FatalError', 'Title', 'Text', 25, 20, 320, 40, 196611, $null, '{\TessUIFontBigger}[ProductName] Setup Wizard ended prematurely', 'Description'),
        @('FatalError', 'Description', 'Text', 25, 80, 320, 80, 196611, $null, '[ProductName] Setup ended prematurely because of an error. Your system has not been modified. To install this program later, run Setup again. Click Finish to exit.', 'BottomLine'),
        @('FatalError', 'BottomLine', 'Line', 0, 234, 360, 0, 1, $null, $null, 'Finish'),
        @('FatalError', 'Finish', 'PushButton', 304, 243, 56, 17, 3, $null, '&Finish', 'Title'),

        # ErrorDlg (ErrorDialog property target; control names O/C/A/R/I/N/Y are fixed)
        @('ErrorDlg', 'ErrorText', 'Text', 15, 15, 240, 55, 3, $null, 'Error', 'O'),
        @('ErrorDlg', 'O', 'PushButton', 190, 80, 66, 17, 3, $null, 'OK', 'C'),
        @('ErrorDlg', 'C', 'PushButton', 190, 80, 66, 17, 3, $null, 'Cancel', 'A'),
        @('ErrorDlg', 'A', 'PushButton', 190, 80, 66, 17, 3, $null, '&Abort', 'R'),
        @('ErrorDlg', 'R', 'PushButton', 190, 80, 66, 17, 3, $null, '&Retry', 'I'),
        @('ErrorDlg', 'I', 'PushButton', 190, 80, 66, 17, 3, $null, '&Ignore', 'N'),
        @('ErrorDlg', 'N', 'PushButton', 190, 80, 66, 17, 3, $null, '&No', 'Y'),
        @('ErrorDlg', 'Y', 'PushButton', 190, 80, 66, 17, 3, $null, '&Yes', 'ErrorText')
    )
    foreach ($row in $controlDefs) {
        Add-MsiRow 'Control' @('Dialog_', 'Control', 'Type', 'X', 'Y', 'Width', 'Height', 'Attributes', 'Property', 'Text', 'Control_Next') @($row[0], $row[1], $row[2], $row[3], $row[4], $row[5], $row[6], $row[7], $row[8], $row[9], $row[10])
    }

    # ControlEvent: Dialog_, Control_, Event, Argument, Condition, Ordering
    $controlEvents = @(
        # WelcomeDlg
        @('WelcomeDlg', 'Next', 'NewDialog', 'InstallDirDlg', 'NOT Installed', 1),
        @('WelcomeDlg', 'Cancel', 'SpawnDialog', 'CancelDlg', '1', 1),

        # InstallDirDlg
        @('InstallDirDlg', 'ChangeFolder', '[_BrowseProperty]', '[WIXUI_INSTALLDIR]', '1', 1),
        @('InstallDirDlg', 'ChangeFolder', 'SpawnDialog', 'BrowseDlg', '1', 2),
        @('InstallDirDlg', 'Next', 'CheckTargetPath', '[WIXUI_INSTALLDIR]', '1', 1),
        @('InstallDirDlg', 'Next', 'SetTargetPath', '[WIXUI_INSTALLDIR]', '1', 2),
        @('InstallDirDlg', 'Next', 'NewDialog', 'VerifyReadyDlg', '1', 3),
        @('InstallDirDlg', 'Back', 'NewDialog', 'WelcomeDlg', '1', 1),
        @('InstallDirDlg', 'Cancel', 'SpawnDialog', 'CancelDlg', '1', 1),

        # BrowseDlg
        @('BrowseDlg', 'Up', 'DirectoryListUp', '0', '1', 1),
        @('BrowseDlg', 'NewFolder', 'DirectoryListNew', '0', '1', 1),
        @('BrowseDlg', 'OK', 'CheckTargetPath', '[WIXUI_INSTALLDIR]', '1', 1),
        @('BrowseDlg', 'OK', 'SetTargetPath', '[_BrowseProperty]', '1', 2),
        @('BrowseDlg', 'OK', 'EndDialog', 'Return', '1', 3),
        @('BrowseDlg', 'Cancel', 'Reset', '0', '1', 1),
        @('BrowseDlg', 'Cancel', 'EndDialog', 'Return', '1', 2),

        # VerifyReadyDlg
        @('VerifyReadyDlg', 'Back', 'NewDialog', 'InstallDirDlg', 'NOT Installed', 1),
        @('VerifyReadyDlg', 'Install', 'EndDialog', 'Return', '1', 1),
        @('VerifyReadyDlg', 'Cancel', 'SpawnDialog', 'CancelDlg', '1', 1),

        # MaintenanceWelcomeDlg
        @('MaintenanceWelcomeDlg', 'Repair', 'ReinstallMode', 'ecmus', '1', 1),
        @('MaintenanceWelcomeDlg', 'Repair', 'Reinstall', 'All', '1', 2),
        @('MaintenanceWelcomeDlg', 'Repair', 'EndDialog', 'Return', '1', 3),
        @('MaintenanceWelcomeDlg', 'Remove', 'Remove', 'All', '1', 1),
        @('MaintenanceWelcomeDlg', 'Remove', 'EndDialog', 'Return', '1', 2),
        @('MaintenanceWelcomeDlg', 'Cancel', 'SpawnDialog', 'CancelDlg', '1', 1),

        # CancelDlg
        @('CancelDlg', 'Yes', 'EndDialog', 'Exit', '1', 1),
        @('CancelDlg', 'No', 'EndDialog', 'Return', '1', 1),

        # ProgressDlg
        @('ProgressDlg', 'Cancel', 'SpawnDialog', 'CancelDlg', '1', 1),

        # ExitDialog / UserExit / FatalError
        @('ExitDialog', 'Finish', 'EndDialog', 'Return', '1', 1),
        @('UserExit', 'Finish', 'EndDialog', 'Exit', '1', 1),
        @('FatalError', 'Finish', 'EndDialog', 'Exit', '1', 1),

        # ErrorDlg
        @('ErrorDlg', 'N', 'EndDialog', 'ErrorNo', '1', 1),
        @('ErrorDlg', 'Y', 'EndDialog', 'ErrorYes', '1', 1),
        @('ErrorDlg', 'O', 'EndDialog', 'ErrorOk', '1', 1),
        @('ErrorDlg', 'C', 'EndDialog', 'ErrorCancel', '1', 1),
        @('ErrorDlg', 'A', 'EndDialog', 'ErrorAbort', '1', 1),
        @('ErrorDlg', 'R', 'EndDialog', 'ErrorRetry', '1', 1),
        @('ErrorDlg', 'I', 'EndDialog', 'ErrorIgnore', '1', 1)
    )
    foreach ($row in $controlEvents) {
        Add-MsiRow 'ControlEvent' @('Dialog_', 'Control_', 'Event', 'Argument', 'Condition', 'Ordering') @($row[0], $row[1], $row[2], $row[3], $row[4], $row[5])
    }

    # Embed the cabinet as the disk1.cab stream.
    $rec = $inst.CreateRecord(2)
    $rec.StringData(1) = 'disk1.cab'
    $rec.SetStream(2, $cabPath)
    $streamView = $db.OpenView("INSERT INTO ${q}_Streams${q} (${q}Name${q}, ${q}Data${q}) VALUES (?, ?)")
    try {
        $streamView.Execute($rec)
    } finally {
        $streamView.Close()
    }
    $db.Commit()

    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($streamView)
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($rec)
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($db)
    $db = $null
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($inst)
    $inst = $null
    [GC]::Collect()
    [GC]::WaitForPendingFinalizers()

    # Summary information stream via msi.dll.
    if (-not ('TessMsi.SummaryInfo' -as [type])) {
        Add-Type -Namespace TessMsi -Name SummaryInfo -MemberDefinition @"
[DllImport("msi.dll", CharSet=CharSet.Unicode)]
public static extern uint MsiGetSummaryInformation(IntPtr hDatabase, string szDatabasePath, uint uiUpdateCount, out IntPtr hSummaryInfo);
[DllImport("msi.dll", CharSet=CharSet.Unicode)]
public static extern uint MsiSummaryInfoSetProperty(IntPtr hSummaryInfo, uint uiProperty, uint uiDataType, int iValue, IntPtr pFileTime, string szValue);
[DllImport("msi.dll")]
public static extern uint MsiSummaryInfoPersist(IntPtr hSummaryInfo);
[DllImport("msi.dll")]
public static extern uint MsiCloseHandle(IntPtr hAny);
public static string Write(string path, string title, string subject, string author, string template, string revision, int pageCount, int wordCount, string app) {
    IntPtr h;
    uint rc = MsiGetSummaryInformation(IntPtr.Zero, path, 12, out h);
    if (rc != 0) return "open:" + rc;
    uint[] rcs = new uint[9];
    rcs[0] = MsiSummaryInfoSetProperty(h, 1, 2, 1252, IntPtr.Zero, null);
    rcs[1] = MsiSummaryInfoSetProperty(h, 2, 30, 0, IntPtr.Zero, title);
    rcs[2] = MsiSummaryInfoSetProperty(h, 3, 30, 0, IntPtr.Zero, subject);
    rcs[3] = MsiSummaryInfoSetProperty(h, 4, 30, 0, IntPtr.Zero, author);
    rcs[4] = MsiSummaryInfoSetProperty(h, 7, 30, 0, IntPtr.Zero, template);
    rcs[5] = MsiSummaryInfoSetProperty(h, 9, 30, 0, IntPtr.Zero, revision);
    rcs[6] = MsiSummaryInfoSetProperty(h, 14, 3, pageCount, IntPtr.Zero, null);
    rcs[7] = MsiSummaryInfoSetProperty(h, 15, 3, wordCount, IntPtr.Zero, null);
    rcs[8] = MsiSummaryInfoSetProperty(h, 18, 30, 0, IntPtr.Zero, app);
    uint persist = MsiSummaryInfoPersist(h);
    MsiCloseHandle(h);
    for (int i = 0; i < rcs.Length; i++) { if (rcs[i] != 0) return "prop" + i + ":" + rcs[i]; }
    if (persist != 0) return "persist:" + persist;
    return "";
}
"@
    }
    $summaryError = ''
    for ($attempt = 0; $attempt -lt 20; $attempt++) {
        $summaryError = [TessMsi.SummaryInfo]::Write($tmpMsi, 'Tess Language Compiler', 'Tess AI programming language compiler toolchain', $Manufacturer, 'x64;1033', $packageCode, 500, 2, "Tess deploy/win64/build-msi.ps1 $version")
        if (-not $summaryError) { break }
        if ($summaryError -notmatch '^open:1620$') { break }
        Start-Sleep -Milliseconds 250
        [GC]::Collect()
        [GC]::WaitForPendingFinalizers()
    }
    if ($summaryError) {
        Stop-With 2 "cannot write MSI summary information: $summaryError"
    }

    if (Test-Path -LiteralPath $outMsi) { Remove-Item -LiteralPath $outMsi -Force }
    Move-Item -LiteralPath $tmpMsi -Destination $outMsi -Force
    Write-Host "built $outMsi"
} finally {
    if ($null -ne $db) {
        try { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($db) } catch { }
    }
    if ($null -ne $inst) {
        try { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($inst) } catch { }
    }
    if (Test-Path -LiteralPath $tmpMsi) {
        Remove-Item -LiteralPath $tmpMsi -Force -ErrorAction SilentlyContinue
    }
    if ($cleanup -and (Test-Path -LiteralPath $staging)) {
        Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
        if ((Test-Path -LiteralPath $packagesDir) -and ((Get-ChildItem -LiteralPath $packagesDir -Force | Measure-Object).Count -eq 0)) {
            Remove-Item -LiteralPath $packagesDir -Force -ErrorAction SilentlyContinue
        }
    }
}
