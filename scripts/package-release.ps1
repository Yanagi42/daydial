<#
.SYNOPSIS
    Local Windows release packager for DayDial (zero GitHub Actions required).
.DESCRIPTION
    Builds (unless -SkipBuild), verifies tests + static DLL isolation + --self-test,
    then outputs into dist/v<version>/:
      - DayDial-Setup-<version>-x64.exe   (Inno Setup 6 per-user installer)
      - daydial-v<version>-windows-x64.zip (portable bundle)
      - SHA256SUMS.txt                     (SHA-256 for installer and portable zip)
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [switch]$SkipBuild,
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

if (-not $Version) {
    $cargoToml = Get-Content (Join-Path $RepoRoot 'Cargo.toml') -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw 'Unable to read workspace version from Cargo.toml'
    }
}
$Version = $Version.TrimStart('v')
$Tag = "v$Version"

Write-Host "=== Packaging DayDial $Tag ===" -ForegroundColor Cyan

if (-not $SkipTests) {
    Write-Host '[1/5] Running workspace tests...'
    cargo test --manifest-path (Join-Path $RepoRoot 'Cargo.toml') --workspace --all-targets
    if ($LASTEXITCODE -ne 0) { throw 'cargo test failed' }
}

$ReleaseExe = Join-Path $RepoRoot 'target\release\daydial.exe'
if (-not $SkipBuild) {
    Write-Host '[2/5] Building release binary...'
    cargo build --manifest-path (Join-Path $RepoRoot 'Cargo.toml') --release --workspace
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release failed' }
}
if (-not (Test-Path $ReleaseExe)) {
    throw "Release binary not found at $ReleaseExe"
}

Write-Host '[3/5] Auditing PE static DLL imports & running --self-test...'
$objdumpOut = & objdump -p $ReleaseExe 2>&1
if ($LASTEXITCODE -ne 0) {
    throw "objdump -p failed with exit code $LASTEXITCODE"
}
$dllLines = @($objdumpOut | Select-String -Pattern 'DLL Name:')
if ($dllLines.Count -eq 0) {
    throw 'objdump -p returned zero DLL Name entries; refusing to pass static IAT audit.'
}
$forbidden = @('d2d1.dll', 'dwrite.dll', 'windowscodecs.dll', 'd3d10warp.dll', 'uiautomationcore.dll', 'comdlg32.dll', 'propsys.dll', 'ws2_32.dll', 'winhttp.dll', 'wininet.dll')
foreach ($line in $dllLines) {
    $lower = $line.Line.ToLowerInvariant()
    foreach ($bad in $forbidden) {
        if ($lower -match [regex]::Escape($bad)) {
            throw "Forbidden static DLL import detected: $bad"
        }
    }
}

$tmpLog = Join-Path ([System.IO.Path]::GetTempPath()) ("daydial-pkg-selftest-" + [Guid]::NewGuid().ToString('N') + '.log')
try {
    $p = Start-Process -FilePath $ReleaseExe -ArgumentList '--self-test', '--allow-multiple' -NoNewWindow -Wait -PassThru -RedirectStandardOutput $tmpLog
    $selfOut = Get-Content $tmpLog -Raw
    Write-Host $selfOut.Trim()
    if ($p.ExitCode -ne 0 -or $selfOut -notmatch 'DAYDIAL_SELF_TEST_OK') {
        throw "Self-test failed with exit code $($p.ExitCode)"
    }
} finally {
    Remove-Item $tmpLog -Force -ErrorAction SilentlyContinue
}

$DistDir = Join-Path $RepoRoot "dist\$Tag"
if (Test-Path $DistDir) {
    Remove-Item $DistDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

# 1) Portable ZIP archive
Write-Host '[4/5] Creating portable ZIP and Inno Setup installer...'
$StageDir = Join-Path $DistDir '_portable_stage'
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null
Copy-Item $ReleaseExe (Join-Path $StageDir 'daydial.exe') -Force
foreach ($doc in @('LICENSE', 'README.md', 'README_EN.md', 'CHANGELOG.md')) {
    $pDoc = Join-Path $RepoRoot $doc
    if (Test-Path $pDoc) {
        Copy-Item $pDoc (Join-Path $StageDir $doc) -Force
    }
}
$ZipName = "daydial-$Tag-windows-x64.zip"
$ZipPath = Join-Path $DistDir $ZipName
Compress-Archive -Path (Join-Path $StageDir '*') -DestinationPath $ZipPath -CompressionLevel Optimal -Force
Remove-Item $StageDir -Recurse -Force

# 2) Inno Setup 6 GUI installer
$Iscc = Get-Command 'iscc' -ErrorAction SilentlyContinue
$IsccCandidates = @(
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
    'C:\Program Files\Inno Setup 6\ISCC.exe'
)
if ($env:SCOOP) {
    $IsccCandidates += (Join-Path $env:SCOOP 'apps\inno-setup\current\ISCC.exe')
}
$IsccCandidates += (Join-Path $env:USERPROFILE 'scoop\apps\inno-setup\current\ISCC.exe')
$IsccPath = if ($Iscc) {
    $Iscc.Source
} else {
    $IsccCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $IsccPath) {
    throw 'Inno Setup compiler (ISCC.exe) not found. Install via `winget install --id JRSoftware.InnoSetup --scope user`.'
}

$IssPath = Join-Path $RepoRoot 'packaging\daydial.iss'
& $IsccPath "/DMyAppVersion=$Version" "/DMyOutputDir=$DistDir" "/DMySourceExe=$ReleaseExe" "/DMyRepoRoot=$RepoRoot" $IssPath
if ($LASTEXITCODE -ne 0) {
    throw "ISCC failed with exit code $LASTEXITCODE"
}

$SetupName = "DayDial-Setup-$Version-x64.exe"
$SetupPath = Join-Path $DistDir $SetupName
if (-not (Test-Path $SetupPath)) {
    throw "Expected installer not found: $SetupPath"
}

# 3) SHA256SUMS.txt
Write-Host '[5/5] Writing SHA256SUMS.txt...'
$SumLines = @()
foreach ($item in @(
    @{ Name = $SetupName; Path = $SetupPath },
    @{ Name = $ZipName;   Path = $ZipPath }
)) {
    $h = (Get-FileHash -Path $item.Path -Algorithm SHA256).Hash.ToLowerInvariant()
    $SumLines += "$h  $($item.Name)"
}
$ShaPath = Join-Path $DistDir 'SHA256SUMS.txt'
Set-Content -Path $ShaPath -Value ($SumLines -join "`n") -Encoding ASCII

Write-Host ''
Write-Host "Release artifacts ready in ${DistDir}:" -ForegroundColor Green
Get-ChildItem $DistDir | Select-Object Name, Length | Format-Table -AutoSize
Get-Content $ShaPath
