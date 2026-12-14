<#
.SYNOPSIS
    One-command version bump, GitHub Release trigger, and Microsoft Store MSIX handoff for DayDial.
.DESCRIPTION
    Workflows:
      1. Prepare a new version locally (syncs all versioned files + Cargo.lock and runs tests/checks):
           .\scripts\release.ps1 -Version 0.4.2

      2. Full publish + Store handoff (syncs versions, runs tests, commits, tags v0.4.2, pushes,
         watches GitHub Release Actions, downloads DayDial-0.4.2-x64.msix, prints ZH/EN Store
         release notes from CHANGELOG.md, and opens Explorer + Partner Center):
           .\scripts\release.ps1 -Version 0.4.2 -Push

      3. Fetch the Store MSIX for an already-released version (defaults to Cargo.toml version):
           .\scripts\release.ps1 -FetchStore
           .\scripts\release.ps1 -FetchStore -Version 0.4.1 -NoOpen
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [switch]$Push,
    [switch]$FetchStore,
    [switch]$SkipTests,
    [switch]$SkipChangelogCheck,
    [switch]$AllowDirty,
    [switch]$NoOpen,
    [string]$Repo = 'Yanagi42/daydial',
    [string]$ProductId = '9P5R35GLT0PZ'
)

$ErrorActionPreference = 'Stop'
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Read-WorkspaceVersion {
    $cargoToml = Get-Content (Join-Path $RepoRoot 'Cargo.toml') -Raw -Encoding UTF8
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        return $Matches[1]
    }
    throw 'Unable to read workspace version from Cargo.toml'
}

function Update-RegexFile {
    param(
        [string]$RelPath,
        [array]$Replacements
    )
    $fullPath = Join-Path $RepoRoot $RelPath
    if (-not (Test-Path $fullPath)) {
        throw "Expected file not found: $RelPath"
    }
    $original = [System.IO.File]::ReadAllText($fullPath, [System.Text.Encoding]::UTF8)
    $updated = $original
    foreach ($rule in $Replacements) {
        if (-not [regex]::IsMatch($updated, $rule.Pattern)) {
            throw "Pattern did not match in ${RelPath}: $($rule.Pattern)"
        }
        $updated = [regex]::Replace($updated, $rule.Pattern, $rule.Replacement)
    }
    if ($updated -ne $original) {
        [System.IO.File]::WriteAllText($fullPath, $updated, $Utf8NoBom)
        Write-Host "      updated $RelPath" -ForegroundColor Green
    } else {
        Write-Host "      unchanged $RelPath" -ForegroundColor DarkGray
    }
}

function Assert-VersionConsistency {
    param([string]$Ver)
    $rcComma = ($Ver -replace '\.', ',') + ',0'

    $cargoToml = Get-Content (Join-Path $RepoRoot 'Cargo.toml') -Raw -Encoding UTF8
    if ($cargoToml -notmatch "(?m)^version\s*=\s*""$([regex]::Escape($Ver))""") {
        throw "Cargo.toml version mismatch: expected $Ver"
    }

    $appRc = Get-Content (Join-Path $RepoRoot 'crates\daydial-app\app.rc') -Raw -Encoding UTF8
    if ($appRc -notmatch "(?m)^\s*FILEVERSION\s+$([regex]::Escape($rcComma))\b" -or
        $appRc -notmatch "(?m)^\s*PRODUCTVERSION\s+$([regex]::Escape($rcComma))\b" -or
        $appRc -notmatch "(?m)VALUE\s+""FileVersion"",\s*""$([regex]::Escape($Ver))""" -or
        $appRc -notmatch "(?m)VALUE\s+""ProductVersion"",\s*""$([regex]::Escape($Ver))""") {
        throw "crates/daydial-app/app.rc version mismatch: expected $Ver ($rcComma)"
    }

    $manifest = Get-Content (Join-Path $RepoRoot 'crates\daydial-app\app.manifest') -Raw -Encoding UTF8
    if ($manifest -notmatch "(?s)<assemblyIdentity\s+version=""$([regex]::Escape($Ver))\.0""\s+processorArchitecture=""amd64""\s+name=""Yanagi42\.DayDial""") {
        throw "crates/daydial-app/app.manifest version mismatch: expected $Ver.0"
    }

    $iss = Get-Content (Join-Path $RepoRoot 'packaging\daydial.iss') -Raw -Encoding UTF8
    if ($iss -notmatch "(?m)^\s*#define\s+MyAppVersion\s+""$([regex]::Escape($Ver))""") {
        throw "packaging/daydial.iss MyAppVersion mismatch: expected $Ver"
    }

    $msixManifest = Get-Content (Join-Path $RepoRoot 'packaging\msix\AppxManifest.xml') -Raw -Encoding UTF8
    if ($msixManifest -notmatch "(?s)<Identity\b[^>]*?\bVersion=""$([regex]::Escape($Ver))\.0""") {
        throw "packaging/msix/AppxManifest.xml Version mismatch: expected $Ver.0"
    }
    if ($msixManifest -match 'REPLACE_WITH_PARTNER_CENTER') {
        throw 'packaging/msix/AppxManifest.xml still contains placeholder Publisher'
    }
}

function Get-StoreReleaseNotes {
    param([string]$Ver)
    $changelogPath = Join-Path $RepoRoot 'CHANGELOG.md'
    if (-not (Test-Path $changelogPath)) {
        return $null
    }
    $raw = Get-Content $changelogPath -Raw -Encoding UTF8
    $escapedVer = [regex]::Escape($Ver)
    $secMatch = [regex]::Match(
        $raw,
        "(?ms)^##\s+\[$escapedVer\][^\r\n]*\r?\n(.*?)(?=^##\s+\[|\z)"
    )
    if (-not $secMatch.Success) {
        return $null
    }
    $body = $secMatch.Groups[1].Value.Trim()

    $zhPart = $body
    $zhCut = [regex]::Match($zhPart, '(?m)^###\s+下载\b|^<details>')
    if ($zhCut.Success) {
        $zhPart = $zhPart.Substring(0, $zhCut.Index).Trim()
    }

    $enPart = ''
    $enMatch = [regex]::Match($body, '(?ms)<summary>\s*English Release Notes\s*</summary>\s*(.*?)\s*</details>')
    if ($enMatch.Success) {
        $enPart = $enMatch.Groups[1].Value.Trim()
        $enCut = [regex]::Match($enPart, '(?m)^###\s+Downloads\b')
        if ($enCut.Success) {
            $enPart = $enPart.Substring(0, $enCut.Index).Trim()
        }
    }

    return [pscustomobject]@{
        Zh = $zhPart
        En = $enPart
    }
}

function Test-MsixArchive {
    param(
        [string]$MsixPath,
        [string]$ExpectedVer
    )
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($MsixPath)
    try {
        $manifestEntry = $zip.GetEntry('AppxManifest.xml')
        if (-not $manifestEntry) {
            throw "MSIX archive missing AppxManifest.xml: $MsixPath"
        }
        $reader = New-Object System.IO.StreamReader($manifestEntry.Open())
        try {
            $xmlText = $reader.ReadToEnd()
        } finally {
            $reader.Close()
        }
        if ($xmlText -notmatch "Version=""$([regex]::Escape($ExpectedVer))\.0""") {
            throw "MSIX AppxManifest.xml Version does not match expected $ExpectedVer.0"
        }
    } finally {
        $zip.Dispose()
    }
}

function Invoke-FetchStoreMsix {
    param(
        [string]$Ver,
        [switch]$WaitForNewRun
    )
    $tag = "v$Ver"
    $artifactName = "daydial-$tag-msix-store"
    $msixDir = Join-Path $RepoRoot 'target\msix'
    $msixPath = Join-Path $msixDir "DayDial-$Ver-x64.msix"
    $partnerUrl = "https://partner.microsoft.com/zh-cn/dashboard/products/$ProductId/overview"

    $ghCmd = Get-Command 'gh' -ErrorAction SilentlyContinue
    if (-not $ghCmd) {
        throw 'GitHub CLI (gh) not found in PATH. Install gh or download the MSIX artifact from GitHub Actions.'
    }

    Write-Host "=== Fetching Microsoft Store MSIX for DayDial $tag ===" -ForegroundColor Cyan

    $targetRun = $null
    $maxAttempts = if ($WaitForNewRun) { 24 } else { 1 }
    for ($attempt = 1; $attempt -le $maxAttempts; $attempt++) {
        $runsJson = & gh run list --repo $Repo --workflow release.yml --limit 20 --json databaseId,headBranch,status,conclusion,url,createdAt
        if ($LASTEXITCODE -ne 0) {
            throw "gh run list failed with exit code $LASTEXITCODE"
        }
        $runs = @($runsJson | ConvertFrom-Json)
        $matching = @($runs | Where-Object { $_.headBranch -eq $tag })
        if ($matching.Count -gt 0) {
            $targetRun = $matching[0]
            break
        }
        if ($attempt -lt $maxAttempts) {
            Write-Host "      waiting for release.yml run on $tag ($attempt/$maxAttempts)..." -ForegroundColor DarkGray
            Start-Sleep -Seconds 5
        }
    }

    if (-not $targetRun) {
        throw "No GitHub Actions release.yml run found for tag '$tag' in $Repo."
    }

    Write-Host "      Run #$($targetRun.databaseId) ($($targetRun.status)): $($targetRun.url)"
    if ($targetRun.status -ne 'completed') {
        Write-Host '      Watching GitHub Actions release run until completion...' -ForegroundColor Yellow
        & gh run watch $targetRun.databaseId --repo $Repo --exit-status
        if ($LASTEXITCODE -ne 0) {
            throw "Release workflow run #$($targetRun.databaseId) failed."
        }
    } elseif ($targetRun.conclusion -ne 'success') {
        throw "Latest release.yml run #$($targetRun.databaseId) for $tag ended with '$($targetRun.conclusion)'."
    }

    New-Item -ItemType Directory -Force -Path $msixDir | Out-Null
    if (Test-Path $msixPath) {
        Remove-Item $msixPath -Force
    }

    & gh run download $targetRun.databaseId --repo $Repo --name $artifactName --dir $msixDir
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $msixPath)) {
        throw "Failed to download artifact '$artifactName' to $msixPath"
    }

    Test-MsixArchive -MsixPath $msixPath -ExpectedVer $Ver
    $msixItem = Get-Item $msixPath
    $msixHash = (Get-FileHash -Path $msixPath -Algorithm SHA256).Hash.ToLowerInvariant()

    Write-Host ''
    Write-Host "Store MSIX ready: $msixPath" -ForegroundColor Green
    Write-Host ("  Size:   {0:N0} bytes ({1:N3} MiB)" -f $msixItem.Length, ($msixItem.Length / 1MB))
    Write-Host "  SHA256: $msixHash"
    Write-Host "  Store:  $partnerUrl"

    $notes = Get-StoreReleaseNotes -Ver $Ver
    if ($notes) {
        Write-Host ''
        Write-Host '--- Store Release Notes (中文简体) ---' -ForegroundColor Cyan
        Write-Host $notes.Zh
        if ($notes.En) {
            Write-Host ''
            Write-Host '--- Store Release Notes (English) ---' -ForegroundColor Cyan
            Write-Host $notes.En
        }
    } else {
        Write-Host "  [WARN] No CHANGELOG.md section found for [$Ver]." -ForegroundColor Yellow
    }

    if (-not $NoOpen) {
        Write-Host ''
        Write-Host 'Opening Explorer (MSIX selected) and Partner Center overview...' -ForegroundColor Cyan
        Start-Process explorer.exe -ArgumentList "/select,`"$msixPath`""
        Start-Process $partnerUrl
    }
}

# --- Entrypoint ---

if (-not $Version -and -not $FetchStore) {
    $currentVer = Read-WorkspaceVersion
    Write-Host "DayDial Release Helper (current version: $currentVer)" -ForegroundColor Cyan
    Write-Host ''
    Write-Host 'Usage:'
    Write-Host '  1) Bump & verify locally (no git push):'
    Write-Host '       .\scripts\release.ps1 -Version 0.4.2'
    Write-Host '  2) Bump, verify, commit, tag, push, watch CI, fetch MSIX & open Partner Center:'
    Write-Host '       .\scripts\release.ps1 -Version 0.4.2 -Push'
    Write-Host '  3) Fetch Store MSIX & open Partner Center for current or specific version:'
    Write-Host '       .\scripts\release.ps1 -FetchStore [-Version 0.4.1] [-NoOpen]'
    exit 0
}

if (-not $Version) {
    $Version = Read-WorkspaceVersion
}
$Version = $Version.TrimStart('v')
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Unsupported version '$Version' (expected semantic version X.Y.Z)."
}
$Tag = "v$Version"

if ($FetchStore -and -not $Push) {
    Invoke-FetchStoreMsix -Ver $Version
    exit 0
}

Write-Host "=== DayDial Release Preparation ($Tag) ===" -ForegroundColor Cyan

$allowedDirty = @(
    'CHANGELOG.md',
    'Cargo.toml',
    'Cargo.lock',
    'crates/daydial-app/app.rc',
    'crates/daydial-app/app.manifest',
    'packaging/daydial.iss',
    'packaging/msix/AppxManifest.xml',
    'install.ps1',
    'README.md',
    'README_EN.md',
    'SECURITY.md'
)

if (-not $AllowDirty) {
    $statusLines = @(& git -C $RepoRoot status --porcelain)
    if ($LASTEXITCODE -ne 0) {
        throw 'git status failed'
    }
    $unexpected = @()
    foreach ($line in $statusLines) {
        if (-not $line) { continue }
        $pathPart = $line.Substring(3).Trim().Trim('"')
        if ($allowedDirty -notcontains $pathPart) {
            $unexpected += $line
        }
    }
    if ($unexpected.Count -gt 0) {
        Write-Host 'Unrelated working tree changes detected:' -ForegroundColor Red
        $unexpected | ForEach-Object { Write-Host "  $_" }
        throw 'Commit or stash unrelated changes first, or pass -AllowDirty.'
    }
}

if (-not $SkipChangelogCheck) {
    $notes = Get-StoreReleaseNotes -Ver $Version
    if (-not $notes) {
        throw "CHANGELOG.md does not contain a '## [$Version]' section yet. Add release notes first (or pass -SkipChangelogCheck)."
    }
    Write-Host "[1/5] Verified CHANGELOG.md section for [$Version]." -ForegroundColor Green
} else {
    Write-Host '[1/5] Skipped CHANGELOG.md check (-SkipChangelogCheck).' -ForegroundColor Yellow
}

Write-Host "[2/5] Syncing version '$Version' across manifest, installer, scripts, and docs..."
$rcComma = ($Version -replace '\.', ',') + ',0'

Update-RegexFile -RelPath 'Cargo.toml' -Replacements @(
    @{ Pattern = '(?m)^version\s*=\s*"\d+\.\d+\.\d+"'; Replacement = "version = ""$Version""" }
)
Update-RegexFile -RelPath 'crates\daydial-app\app.rc' -Replacements @(
    @{ Pattern = '(?m)^(\s*FILEVERSION\s+)\d+,\d+,\d+,0\b'; Replacement = "`${1}$rcComma" },
    @{ Pattern = '(?m)^(\s*PRODUCTVERSION\s+)\d+,\d+,\d+,0\b'; Replacement = "`${1}$rcComma" },
    @{ Pattern = '(?m)(VALUE\s+"FileVersion",\s*")\d+\.\d+\.\d+(")'; Replacement = "`${1}$Version`${2}" },
    @{ Pattern = '(?m)(VALUE\s+"ProductVersion",\s*")\d+\.\d+\.\d+(")'; Replacement = "`${1}$Version`${2}" }
)
Update-RegexFile -RelPath 'crates\daydial-app\app.manifest' -Replacements @(
    @{ Pattern = '(?s)(<assemblyIdentity\s+version=")\d+\.\d+\.\d+\.0("(?=\s+processorArchitecture="amd64"\s+name="Yanagi42\.DayDial"))'; Replacement = "`${1}$Version.0`${2}" }
)
Update-RegexFile -RelPath 'packaging\daydial.iss' -Replacements @(
    @{ Pattern = '(?m)^(\s*#define\s+MyAppVersion\s+")\d+\.\d+\.\d+(")'; Replacement = "`${1}$Version`${2}" }
)
Update-RegexFile -RelPath 'packaging\msix\AppxManifest.xml' -Replacements @(
    @{ Pattern = '(?s)(<Identity\b[^>]*?\bVersion=")\d+\.\d+\.\d+\.0(")'; Replacement = "`${1}$Version.0`${2}" }
)
Update-RegexFile -RelPath 'install.ps1' -Replacements @(
    @{ Pattern = '(\$displayVer\s*=\s*'')\d+\.\d+\.\d+('')'; Replacement = "`${1}$Version`${2}" }
)
foreach ($readme in @('README.md', 'README_EN.md')) {
    Update-RegexFile -RelPath $readme -Replacements @(
        @{ Pattern = 'Download_v\d+\.\d+\.\d+'; Replacement = "Download_v$Version" },
        @{ Pattern = 'Download DayDial v\d+\.\d+\.\d+'; Replacement = "Download DayDial v$Version" },
        @{ Pattern = 'DayDial-Setup-\d+\.\d+\.\d+-x64\.exe'; Replacement = "DayDial-Setup-$Version-x64.exe" },
        @{ Pattern = 'daydial-v\d+\.\d+\.\d+-windows-x64\.zip'; Replacement = "daydial-v$Version-windows-x64.zip" }
    )
}
Update-RegexFile -RelPath 'SECURITY.md' -Replacements @(
    @{ Pattern = 'daydial-v\d+\.\d+\.\d+-windows-x64\.zip'; Replacement = "daydial-v$Version-windows-x64.zip" }
)

Write-Host '[3/5] Verifying version consistency & refreshing Cargo.lock...'
Assert-VersionConsistency -Ver $Version
if (-not $SkipTests) {
    $prevRustFlags = $env:RUSTFLAGS
    $env:RUSTFLAGS = '-D warnings'
    try {
        & cargo test --manifest-path (Join-Path $RepoRoot 'Cargo.toml') --workspace --all-targets
        if ($LASTEXITCODE -ne 0) {
            throw "cargo test failed with exit code $LASTEXITCODE"
        }
    } finally {
        if ($null -eq $prevRustFlags) {
            Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
        } else {
            $env:RUSTFLAGS = $prevRustFlags
        }
    }
} else {
    & cargo metadata --manifest-path (Join-Path $RepoRoot 'Cargo.toml') --format-version 1 | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "cargo metadata failed with exit code $LASTEXITCODE"
    }
}

Write-Host '[4/5] Version sync & verification passed.' -ForegroundColor Green

if (-not $Push) {
    Write-Host '[5/5] Dry preparation complete (not committed or pushed).' -ForegroundColor Yellow
    Write-Host ''
    & git -C $RepoRoot status -sb
    Write-Host ''
    Write-Host "Review 'git diff', then run:" -ForegroundColor Cyan
    Write-Host "  .\scripts\release.ps1 -Version $Version -Push"
    exit 0
}

# --- Commit, Tag, Push & Store Handoff ---
Write-Host "[5/5] Committing, tagging $Tag, pushing, and fetching Store MSIX..."

$branch = (& git -C $RepoRoot rev-parse --abbrev-ref HEAD).Trim()
if ($branch -ne 'main') {
    throw "Refusing to tag and push from branch '$branch' (expected 'main')."
}

$existingTag = & git -C $RepoRoot tag -l $Tag
if ($existingTag) {
    throw "Git tag '$Tag' already exists locally."
}

$filesToStage = @()
foreach ($rel in $allowedDirty) {
    if (Test-Path (Join-Path $RepoRoot $rel)) {
        $filesToStage += $rel
    }
}
& git -C $RepoRoot add -- @filesToStage
if ($LASTEXITCODE -ne 0) { throw 'git add failed' }

& git -C $RepoRoot diff --cached --quiet
if ($LASTEXITCODE -ne 0) {
    & git -C $RepoRoot commit -m "chore(release): prepare DayDial $Tag"
    if ($LASTEXITCODE -ne 0) { throw 'git commit failed' }
} else {
    Write-Host '      No staged changes to commit; tagging current HEAD.' -ForegroundColor DarkGray
}

& git -C $RepoRoot tag -a $Tag -m "DayDial $Tag"
if ($LASTEXITCODE -ne 0) { throw "git tag $Tag failed" }

& git -C $RepoRoot push origin main $Tag
if ($LASTEXITCODE -ne 0) { throw "git push origin main $Tag failed" }

Invoke-FetchStoreMsix -Ver $Version -WaitForNewRun
