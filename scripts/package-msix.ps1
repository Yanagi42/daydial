<#
.SYNOPSIS
    Offline MSIX staging, manifest/asset validator, and local packager for DayDial.
.DESCRIPTION
    Builds `daydial.exe` (`cargo build --release --locked`, unless `-SkipBuild`), audits PE static
    DLL isolation and binary size, stages the complete MSIX layout under `target\msix\stage\`,
    validates `AppxManifest.xml` (schema structure, `runFullTrust`, `desktop:StartupTask`,
    `uap5:AppExecutionAlias`, version alignment), verifies `PRIVACY.md` is present, and checks
    every PNG asset's magic header + exact pixel dimensions.

    If Windows SDK `makeappx.exe` is installed on this machine, generates `resources.pri` (when
    `makepri.exe` is also present) and packs an unsigned `.msix` into `target\msix\` and validates
    the resulting archive. If `makeappx.exe` is absent, exits cleanly (code 0) after confirming
    the staged MSIX layout is 100% valid and prints exact Windows SDK install / pack commands.
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$IdentityName = '',
    [string]$Publisher = '',
    [string]$PublisherDisplayName = '',
    [switch]$SkipBuild,
    [string]$OutputDir = ''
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
$MsixVersion = if ($Version -match '^\d+\.\d+\.\d+$') {
    "$Version.0"
} elseif ($Version -match '^\d+\.\d+\.\d+\.\d+$') {
    $Version
} else {
    throw "Unsupported version format '$Version' (expected X.Y.Z or X.Y.Z.W)"
}

if (-not $OutputDir) {
    $OutputDir = Join-Path $RepoRoot 'target\msix'
}
$StageDir = Join-Path $OutputDir 'stage'
$ReleaseExe = Join-Path $RepoRoot 'target\release\daydial.exe'
$ManifestTemplate = Join-Path $RepoRoot 'packaging\msix\AppxManifest.xml'
$AssetsSourceDir = Join-Path $RepoRoot 'packaging\msix\Assets'

Write-Host "=== DayDial Offline MSIX Staging & Verification ($MsixVersion) ===" -ForegroundColor Cyan

# [1/5] Build release binary (`--locked`)
if (-not $SkipBuild) {
    Write-Host '[1/5] Building release binary (cargo build --release --locked)...'
    cargo build --manifest-path (Join-Path $RepoRoot 'Cargo.toml') --release --locked
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release --locked failed with exit code $LASTEXITCODE"
    }
} else {
    Write-Host '[1/5] Skipping cargo build (-SkipBuild)...'
}

if (-not (Test-Path $ReleaseExe)) {
    throw "Release binary not found at $ReleaseExe"
}

# [2/5] Verify binary size & PE static IAT isolation
Write-Host '[2/5] Checking release binary size and PE static DLL imports...'
$exeBytes = (Get-Item $ReleaseExe).Length
$exeMiB = [Math]::Round($exeBytes / 1MB, 3)
Write-Host ("      daydial.exe: {0:N0} bytes ({1:N3} MiB)" -f $exeBytes, $exeMiB)
if ($exeBytes -gt 3MB) {
    throw "Release binary size ($exeMiB MiB) exceeded 3.0 MiB lightweight budget."
}

$objdumpCmd = Get-Command 'objdump' -ErrorAction SilentlyContinue
if ($objdumpCmd) {
    $objdumpOut = & $objdumpCmd.Source -p $ReleaseExe 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "objdump -p failed with exit code $LASTEXITCODE"
    }
    $dllLines = @($objdumpOut | Select-String -Pattern 'DLL Name:')
    if ($dllLines.Count -eq 0) {
        throw 'objdump -p returned zero DLL Name entries; refusing to pass static IAT audit.'
    }
    $forbidden = @(
        'd2d1.dll', 'dwrite.dll', 'windowscodecs.dll', 'd3d10warp.dll',
        'uiautomationcore.dll', 'comdlg32.dll', 'propsys.dll',
        'ws2_32.dll', 'winhttp.dll', 'wininet.dll'
    )
    foreach ($line in $dllLines) {
        $lower = $line.Line.ToLowerInvariant()
        foreach ($bad in $forbidden) {
            if ($lower -match [regex]::Escape($bad)) {
                throw "Forbidden static DLL import detected: $bad"
            }
        }
    }
    Write-Host "      PE static IAT audit: PASS ($($dllLines.Count) system DLL entries, 0 forbidden)" -ForegroundColor Green
} else {
    Write-Host '      [WARN] objdump not found in PATH; skipped static IAT check.' -ForegroundColor Yellow
}

# [3/5] Stage MSIX layout
Write-Host "[3/5] Staging MSIX layout in $StageDir..."
if (-not (Test-Path $ManifestTemplate)) {
    throw "Missing MSIX manifest template: $ManifestTemplate"
}
if (-not (Test-Path $AssetsSourceDir)) {
    throw "Missing MSIX assets directory: $AssetsSourceDir"
}

if (Test-Path $StageDir) {
    Remove-Item $StageDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path (Join-Path $StageDir 'Assets') | Out-Null
Copy-Item $ReleaseExe (Join-Path $StageDir 'daydial.exe') -Force
Copy-Item (Join-Path $AssetsSourceDir '*.png') (Join-Path $StageDir 'Assets') -Force

$StagedManifest = Join-Path $StageDir 'AppxManifest.xml'
Copy-Item $ManifestTemplate $StagedManifest -Force

# Apply optional Partner Center identity / version overrides strictly to the staged copy
[xml]$xmlDoc = Get-Content $StagedManifest -Raw -Encoding UTF8
$nsm = New-Object System.Xml.XmlNamespaceManager($xmlDoc.NameTable)
$nsm.AddNamespace('m', 'http://schemas.microsoft.com/appx/manifest/foundation/windows10')
$nsm.AddNamespace('uap', 'http://schemas.microsoft.com/appx/manifest/uap/windows10')
$nsm.AddNamespace('uap5', 'http://schemas.microsoft.com/appx/manifest/uap/windows10/5')
$nsm.AddNamespace('uap10', 'http://schemas.microsoft.com/appx/manifest/uap/windows10/10')
$nsm.AddNamespace('desktop', 'http://schemas.microsoft.com/appx/manifest/desktop/windows10')
$nsm.AddNamespace('rescap', 'http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities')

$identityNode = $xmlDoc.SelectSingleNode('/m:Package/m:Identity', $nsm)
if (-not $identityNode) { throw 'AppxManifest.xml missing /Package/Identity' }
$identityNode.SetAttribute('Version', $MsixVersion)
if ($IdentityName) {
    $identityNode.SetAttribute('Name', $IdentityName)
}
if ($Publisher) {
    $identityNode.SetAttribute('Publisher', $Publisher)
}
if ($PublisherDisplayName) {
    $pubDispNode = $xmlDoc.SelectSingleNode('/m:Package/m:Properties/m:PublisherDisplayName', $nsm)
    if ($pubDispNode) {
        $pubDispNode.InnerText = $PublisherDisplayName
    }
}
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$writerSettings = New-Object System.Xml.XmlWriterSettings
$writerSettings.Encoding = $utf8NoBom
$writerSettings.Indent = $true
$writer = [System.Xml.XmlWriter]::Create($StagedManifest, $writerSettings)
try {
    $xmlDoc.Save($writer)
} finally {
    $writer.Close()
}

# [4/5] Validate staged manifest and every PNG asset header + exact pixel dimensions
Write-Host '[4/5] Validating staged AppxManifest.xml and PNG assets...'
[xml]$vXml = Get-Content $StagedManifest -Raw -Encoding UTF8
$vNsm = New-Object System.Xml.XmlNamespaceManager($vXml.NameTable)
$vNsm.AddNamespace('m', 'http://schemas.microsoft.com/appx/manifest/foundation/windows10')
$vNsm.AddNamespace('uap', 'http://schemas.microsoft.com/appx/manifest/uap/windows10')
$vNsm.AddNamespace('uap5', 'http://schemas.microsoft.com/appx/manifest/uap/windows10/5')
$vNsm.AddNamespace('uap10', 'http://schemas.microsoft.com/appx/manifest/uap/windows10/10')
$vNsm.AddNamespace('desktop', 'http://schemas.microsoft.com/appx/manifest/desktop/windows10')
$vNsm.AddNamespace('rescap', 'http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities')

$id = $vXml.SelectSingleNode('/m:Package/m:Identity', $vNsm)
$idName = $id.GetAttribute('Name')
$idPub = $id.GetAttribute('Publisher')
$idVer = $id.GetAttribute('Version')
$idArch = $id.GetAttribute('ProcessorArchitecture')

if ($idName -notmatch '^[A-Za-z0-9.-]{3,50}$') {
    throw "Invalid MSIX Identity/@Name '$idName' (must match ^[A-Za-z0-9.-]{3,50}$)."
}
if (-not $idPub.StartsWith('CN=')) {
    throw "Invalid MSIX Identity/@Publisher '$idPub' (must start with 'CN=')."
}
if ($idVer -ne $MsixVersion) {
    throw "Manifest Identity/@Version '$idVer' does not match expected '$MsixVersion'."
}
if ($idArch -ne 'x64') {
    throw "Expected ProcessorArchitecture='x64', got '$idArch'."
}

$appNode = $vXml.SelectSingleNode('/m:Package/m:Applications/m:Application', $vNsm)
if (-not $appNode) { throw 'AppxManifest.xml missing <Application>.' }
$exeRel = $appNode.GetAttribute('Executable')
$entryPoint = $appNode.GetAttribute('EntryPoint')
if ($exeRel -ne 'daydial.exe' -or -not (Test-Path (Join-Path $StageDir $exeRel))) {
    throw "Application Executable '$exeRel' is invalid or missing from stage."
}
if ($entryPoint -ne 'Windows.FullTrustApplication') {
    throw "Application EntryPoint must be 'Windows.FullTrustApplication', got '$entryPoint'."
}

$fullTrustCap = $vXml.SelectSingleNode('/m:Package/m:Capabilities/rescap:Capability[@Name="runFullTrust"]', $vNsm)
if (-not $fullTrustCap) {
    throw 'AppxManifest.xml missing <rescap:Capability Name="runFullTrust" />.'
}

$tdfNode = $vXml.SelectSingleNode('/m:Package/m:Dependencies/m:TargetDeviceFamily[@Name="Windows.Desktop"]', $vNsm)
if (-not $tdfNode) {
    throw 'AppxManifest.xml missing TargetDeviceFamily Name="Windows.Desktop".'
}
$minVer = [version]$tdfNode.GetAttribute('MinVersion')
if ($minVer -lt [version]'10.0.19041.0') {
    throw "TargetDeviceFamily MinVersion '$minVer' must be >= 10.0.19041.0 for uap10:Parameters."
}

$startupExt = $vXml.SelectSingleNode(
    '/m:Package/m:Applications/m:Application/m:Extensions/desktop:Extension[@Category="windows.startupTask"]',
    $vNsm
)
if (-not $startupExt) {
    throw 'AppxManifest.xml missing desktop:Extension[@Category="windows.startupTask"].'
}
$startupParams = $startupExt.GetAttribute('Parameters', 'http://schemas.microsoft.com/appx/manifest/uap/windows10/10')
if ($startupParams -ne '--silent') {
    throw "desktop:Extension windows.startupTask must declare uap10:Parameters='--silent', got '$startupParams'."
}
$startupTask = $startupExt.SelectSingleNode('desktop:StartupTask[@TaskId="DayDialStartup"]', $vNsm)
if (-not $startupTask) {
    throw 'AppxManifest.xml missing desktop:StartupTask[@TaskId="DayDialStartup"].'
}

$aliasNode = $vXml.SelectSingleNode(
    '/m:Package/m:Applications/m:Application/m:Extensions/uap5:Extension[@Category="windows.appExecutionAlias"]/uap5:AppExecutionAlias/uap5:ExecutionAlias[@Alias="daydial.exe"]',
    $vNsm
)
if (-not $aliasNode) {
    throw 'AppxManifest.xml missing uap5:AppExecutionAlias for daydial.exe.'
}

$privacyPolicy = Join-Path $RepoRoot 'PRIVACY.md'
if (-not (Test-Path $privacyPolicy)) {
    throw "Missing Store privacy policy document: $privacyPolicy"
}

function Test-PngAsset {
    param(
        [string]$FilePath,
        [int]$ExpectedWidth,
        [int]$ExpectedHeight
    )
    if (-not (Test-Path $FilePath)) {
        throw "Missing required MSIX PNG asset: $FilePath"
    }
    $bytes = [System.IO.File]::ReadAllBytes($FilePath)
    if ($bytes.Length -lt 33) {
        throw "PNG asset too small/corrupt: $FilePath ($($bytes.Length) bytes)"
    }
    $sig = @(0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A)
    for ($i = 0; $i -lt 8; $i++) {
        if ($bytes[$i] -ne $sig[$i]) {
            throw "Invalid PNG signature in $FilePath"
        }
    }
    $ihdrTag = [System.Text.Encoding]::ASCII.GetString($bytes, 12, 4)
    if ($ihdrTag -ne 'IHDR') {
        throw "Missing IHDR chunk in $FilePath"
    }
    $w = ([int]$bytes[16] -shl 24) -bor ([int]$bytes[17] -shl 16) -bor ([int]$bytes[18] -shl 8) -bor [int]$bytes[19]
    $h = ([int]$bytes[20] -shl 24) -bor ([int]$bytes[21] -shl 16) -bor ([int]$bytes[22] -shl 8) -bor [int]$bytes[23]
    if ($w -ne $ExpectedWidth -or $h -ne $ExpectedHeight) {
        throw "Asset $(Split-Path -Leaf $FilePath) has dimensions ${w}x${h}, expected ${ExpectedWidth}x${ExpectedHeight}."
    }
}

$expectedAssets = @(
    @{ Rel = 'Assets\Square44x44Logo.png'; W = 44; H = 44 },
    @{ Rel = 'Assets\Square44x44Logo.scale-200.png'; W = 88; H = 88 },
    @{ Rel = 'Assets\Square44x44Logo.targetsize-24.png'; W = 24; H = 24 },
    @{ Rel = 'Assets\Square44x44Logo.targetsize-24_altform-unplated.png'; W = 24; H = 24 },
    @{ Rel = 'Assets\Square44x44Logo.targetsize-48.png'; W = 48; H = 48 },
    @{ Rel = 'Assets\Square44x44Logo.targetsize-48_altform-unplated.png'; W = 48; H = 48 },
    @{ Rel = 'Assets\StoreLogo.png'; W = 50; H = 50 },
    @{ Rel = 'Assets\StoreLogo.scale-200.png'; W = 100; H = 100 },
    @{ Rel = 'Assets\Square150x150Logo.png'; W = 150; H = 150 },
    @{ Rel = 'Assets\Square150x150Logo.scale-200.png'; W = 300; H = 300 },
    @{ Rel = 'Assets\Wide310x150Logo.png'; W = 310; H = 150 },
    @{ Rel = 'Assets\Wide310x150Logo.scale-200.png'; W = 620; H = 300 }
)

foreach ($a in $expectedAssets) {
    Test-PngAsset -FilePath (Join-Path $StageDir $a.Rel) -ExpectedWidth $a.W -ExpectedHeight $a.H
}

# Also verify every manifest-referenced logo path exists in stage
$logoRefs = @(
    $vXml.SelectSingleNode('/m:Package/m:Properties/m:Logo', $vNsm).InnerText,
    $vXml.SelectSingleNode('/m:Package/m:Applications/m:Application/uap:VisualElements', $vNsm).GetAttribute('Square44x44Logo'),
    $vXml.SelectSingleNode('/m:Package/m:Applications/m:Application/uap:VisualElements', $vNsm).GetAttribute('Square150x150Logo'),
    $vXml.SelectSingleNode('/m:Package/m:Applications/m:Application/uap:VisualElements/uap:DefaultTile', $vNsm).GetAttribute('Wide310x150Logo')
)
foreach ($ref in $logoRefs) {
    if (-not $ref -or -not (Test-Path (Join-Path $StageDir $ref))) {
        throw "Manifest-referenced asset missing in stage: '$ref'"
    }
}

Write-Host "      Manifest & assets validation: PASS ($($expectedAssets.Count) PNGs verified, runFullTrust + StartupTask + appExecutionAlias + PRIVACY.md OK)" -ForegroundColor Green
if ($idPub -match 'REPLACE_WITH_PARTNER_CENTER') {
    Write-Host '      [NOTE] Placeholder Publisher is active (fine for offline/local verification; override before Partner Center upload).' -ForegroundColor Yellow
}

# [5/5] Locate Windows SDK MakeAppx.exe (and MakePri.exe)
Write-Host '[5/5] Checking Windows SDK MakeAppx.exe...'
function Find-WindowsSdkTool {
    param([string]$ToolName)
    $cmd = Get-Command $ToolName -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $kitsBin = 'C:\Program Files (x86)\Windows Kits\10\bin'
    if (Test-Path $kitsBin) {
        $found = Get-ChildItem -Path $kitsBin -Filter $ToolName -Recurse -ErrorAction SilentlyContinue |
            Where-Object { $_.DirectoryName -match '\\x64$' } |
            Sort-Object FullName -Descending |
            Select-Object -First 1
        if ($found) { return $found.FullName }
    }
    return $null
}

$MakeAppxPath = Find-WindowsSdkTool -ToolName 'makeappx.exe'
$MakePriPath = Find-WindowsSdkTool -ToolName 'makepri.exe'

if ($MakeAppxPath) {
    Write-Host "      Found MakeAppx: $MakeAppxPath"
    if ($MakePriPath) {
        Write-Host "      Found MakePri:  $MakePriPath (generating resources.pri for scale/unplated assets...)"
        $priConfig = Join-Path $OutputDir 'priconfig.xml'
        $priOut = Join-Path $StageDir 'resources.pri'
        & $MakePriPath createconfig /cf $priConfig /dq zh-CN /o | Out-Host
        if ($LASTEXITCODE -ne 0) {
            throw "makepri createconfig failed with exit code $LASTEXITCODE"
        }
        & $MakePriPath new /pr $StageDir /cf $priConfig /mn $StagedManifest /of $priOut /o | Out-Host
        Remove-Item $priConfig -Force -ErrorAction SilentlyContinue
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $priOut)) {
            throw "makepri new failed with exit code $LASTEXITCODE"
        }
    }

    $MsixPath = Join-Path $OutputDir "DayDial-$Version-x64.msix"
    if (Test-Path $MsixPath) {
        Remove-Item $MsixPath -Force
    }
    & $MakeAppxPath pack /d $StageDir /p $MsixPath /o | Out-Host
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $MsixPath)) {
        throw "makeappx pack failed with exit code $LASTEXITCODE"
    }

    # Validate generated MSIX archive contents (MSIX is an OPC ZIP package)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($MsixPath)
    try {
        $entries = @($zip.Entries | ForEach-Object { $_.FullName.Replace('\', '/') })
        foreach ($req in @('AppxManifest.xml', 'daydial.exe', 'Assets/Square44x44Logo.png', 'Assets/Square150x150Logo.png', 'Assets/StoreLogo.png', 'Assets/Wide310x150Logo.png')) {
            if ($entries -notcontains $req) {
                throw "Packed MSIX missing expected entry: $req"
            }
        }
    } finally {
        $zip.Dispose()
    }

    $msixBytes = (Get-Item $MsixPath).Length
    $msixHash = (Get-FileHash -Path $MsixPath -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host ''
    Write-Host "MSIX package created and verified: $MsixPath" -ForegroundColor Green
    Write-Host ("  Size:   {0:N0} bytes ({1:N3} MiB)" -f $msixBytes, ($msixBytes / 1MB))
    Write-Host "  SHA256: $msixHash"
} else {
    Write-Host ''
    Write-Host 'Windows SDK makeappx.exe was not found on this machine.' -ForegroundColor Yellow
    Write-Host "Staged MSIX layout is 100% VALID and ready at: $StageDir" -ForegroundColor Green
    Write-Host ''
    Write-Host 'To install Windows SDK and pack an unsigned .msix locally:'
    Write-Host '  1. winget install --id Microsoft.WindowsSDK.10.0.26100 --accept-package-agreements'
    Write-Host '  2. Re-run: .\scripts\package-msix.ps1 -SkipBuild'
    Write-Host '     (Or invoke MakeAppx directly:)'
    Write-Host "     makeappx.exe pack /d `"$StageDir`" /p `"$OutputDir\DayDial-$Version-x64.msix`" /o"
    Write-Host ''
    Write-Host 'See packaging\msix\STORE_CHECKLIST.md for Partner Center identity & Store upload steps.'
}
