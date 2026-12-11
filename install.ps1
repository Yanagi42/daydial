<#
.SYNOPSIS
    Zero-admin installer, upgrader, and uninstaller for DayDial (Windows x64).
.DESCRIPTION
    Downloads the official Windows x64 portable release from GitHub Releases (or installs
    from -LocalZip), verifies SHA-256 against SHA256SUMS.txt, installs binaries to
    %LOCALAPPDATA%\Programs\DayDial (keeping user data safely separated in
    %LOCALAPPDATA%\DayDial), adds the install folder to User PATH, creates a Start Menu
    shortcut, and registers DayDial in Windows "Installed Apps" for one-click uninstall.
.EXAMPLE
    irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex
.EXAMPLE
    & ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Uninstall
.EXAMPLE
    & ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Uninstall -Purge
#>
[CmdletBinding()]
param(
    [string]$Version = 'latest',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\DayDial'),
    [string]$LocalZip = '',
    [switch]$Autostart,
    [switch]$NoPath,
    [switch]$NoShortcut,
    [switch]$NoLaunch,
    [switch]$Uninstall,
    [switch]$Purge
)

$ErrorActionPreference = 'Stop'
$Repo = 'Yanagi42/daydial'
$AppName = 'DayDial'
$DataDir = Join-Path $env:LOCALAPPDATA 'DayDial'
$ShortcutPath = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\DayDial.lnk'
$UninstallRegPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\DayDial'
$RunRegPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$PayloadFiles = @(
    'daydial.exe',
    'LICENSE',
    'README.md',
    'README_EN.md',
    'CHANGELOG.md'
)

function Get-RawUserPath {
    $envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $false)
    if (-not $envKey) { return '' }
    try {
        $val = $envKey.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($null -eq $val) { return '' }
        return [string]$val
    } finally {
        $envKey.Dispose()
    }
}

function Set-RawUserPath {
    param([string]$NewPath)
    $envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    if (-not $envKey) {
        $envKey = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    }
    try {
        # Always preserve REG_EXPAND_SZ so %USERPROFILE% / %LOCALAPPDATA% entries are never corrupted to REG_SZ
        $envKey.SetValue('Path', $NewPath, [Microsoft.Win32.RegistryValueKind]::ExpandString)
    } finally {
        $envKey.Dispose()
    }
    try {
        if (-not ('DayDialWin32Env' -as [type])) {
            Add-Type -Namespace '' -Name 'DayDialWin32Env' -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", SetLastError = true, CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern System.IntPtr SendMessageTimeoutW(
    System.IntPtr hWnd, uint Msg, System.UIntPtr wParam, string lParam,
    uint fuFlags, uint uTimeout, out System.UIntPtr lpdwResult);
'@ -ErrorAction SilentlyContinue | Out-Null
        }
        if ('DayDialWin32Env' -as [type]) {
            $res = [System.UIntPtr]::Zero
            $null = [DayDialWin32Env]::SendMessageTimeoutW(
                [System.IntPtr]0xffff, 0x001A, [System.UIntPtr]::Zero, 'Environment',
                0x0002, 2000, [ref]$res)
        }
    } catch {}
}

function Remove-FromUserPath {
    param([string]$TargetDir)
    $normTarget = $TargetDir.TrimEnd('\', '/').ToLowerInvariant()
    $cur = Get-RawUserPath
    if (-not $cur) { return }
    $parts = @($cur -split ';' | Where-Object { $_.Trim() -ne '' })
    $kept = @($parts | Where-Object {
        $_.Trim().TrimEnd('\', '/').ToLowerInvariant() -ne $normTarget
    })
    if ($kept.Count -ne $parts.Count) {
        Set-RawUserPath -NewPath ($kept -join ';')
    }
}

function Add-ToUserPath {
    param([string]$TargetDir)
    $normTarget = $TargetDir.TrimEnd('\', '/').ToLowerInvariant()
    $cur = Get-RawUserPath
    $parts = @()
    if ($cur) {
        $parts = @($cur -split ';' | Where-Object { $_.Trim() -ne '' })
    }
    $exists = @($parts | Where-Object { $_.Trim().TrimEnd('\', '/').ToLowerInvariant() -eq $normTarget }).Count -gt 0
    if (-not $exists) {
        $newPath = (@($parts) + $TargetDir) -join ';'
        Set-RawUserPath -NewPath $newPath
    }
    $inProc = @($env:Path -split ';' | Where-Object { $_.Trim().TrimEnd('\', '/').ToLowerInvariant() -eq $normTarget }).Count -gt 0
    if (-not $inProc) {
        $env:Path = "$TargetDir;$env:Path"
    }
}

function Stop-RunningDayDial {
    param([string]$TargetDir)
    $procs = Get-Process -Name 'daydial' -ErrorAction SilentlyContinue
    if (-not $procs) { return }
    $normTarget = $TargetDir.TrimEnd('\', '/').ToLowerInvariant()
    foreach ($p in $procs) {
        $shouldStop = $true
        try {
            if ($p.Path) {
                $pDir = (Split-Path $p.Path -Parent).TrimEnd('\', '/').ToLowerInvariant()
                $shouldStop = ($pDir -eq $normTarget)
            }
        } catch {
            $shouldStop = $true
        }
        if ($shouldStop) {
            try { $null = $p.CloseMainWindow() } catch {}
        }
    }
    Start-Sleep -Milliseconds 350
    $remaining = Get-Process -Name 'daydial' -ErrorAction SilentlyContinue
    if ($remaining) {
        foreach ($p in $remaining) {
            $shouldStop = $true
            try {
                if ($p.Path) {
                    $pDir = (Split-Path $p.Path -Parent).TrimEnd('\', '/').ToLowerInvariant()
                    $shouldStop = ($pDir -eq $normTarget)
                }
            } catch {
                $shouldStop = $true
            }
            if ($shouldStop) {
                try { $p | Stop-Process -Force -ErrorAction SilentlyContinue } catch {}
            }
        }
        Start-Sleep -Milliseconds 250
    }
}

function Invoke-UninstallDayDial {
    param(
        [string]$TargetDir,
        [bool]$RemoveData
    )
    Write-Host "Uninstalling $AppName from $TargetDir ..."
    Stop-RunningDayDial -TargetDir $TargetDir

    if (Test-Path $ShortcutPath) {
        Remove-Item $ShortcutPath -Force -ErrorAction SilentlyContinue
    }
    Remove-FromUserPath -TargetDir $TargetDir

    if (Test-Path $RunRegPath) {
        $runVal = (Get-ItemProperty -Path $RunRegPath -Name $AppName -ErrorAction SilentlyContinue).$AppName
        if ($runVal) {
            Remove-ItemProperty -Path $RunRegPath -Name $AppName -ErrorAction SilentlyContinue
        }
    }
    if (Test-Path $UninstallRegPath) {
        Remove-Item $UninstallRegPath -Recurse -Force -ErrorAction SilentlyContinue
    }

    if (Test-Path $TargetDir) {
        foreach ($f in ($PayloadFiles + @('uninstall.ps1'))) {
            $fp = Join-Path $TargetDir $f
            if (Test-Path $fp) {
                Remove-Item $fp -Force -ErrorAction SilentlyContinue
            }
        }
        $left = Get-ChildItem $TargetDir -Force -ErrorAction SilentlyContinue
        if (-not $left) {
            Remove-Item $TargetDir -Force -ErrorAction SilentlyContinue
        }
    }

    if ($RemoveData -and (Test-Path $DataDir)) {
        Remove-Item $DataDir -Recurse -Force -ErrorAction SilentlyContinue
        Write-Host "Removed user data directory: $DataDir"
    } elseif (Test-Path $DataDir) {
        Write-Host "Preserved user history & config in $DataDir (pass -Purge to delete)."
    }

    Write-Host "$AppName uninstalled."
}

if ($Uninstall) {
    Invoke-UninstallDayDial -TargetDir $InstallDir -RemoveData ([bool]$Purge)
    return
}

if (-not [Environment]::Is64BitOperatingSystem) {
    throw 'DayDial prebuilt binaries require 64-bit Windows (x64).'
}

$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ('daydial-install-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

try {
    $tagName = $Version
    $zipPath = $null

    if ($LocalZip) {
        if (-not (Test-Path $LocalZip)) {
            throw "Local zip not found: $LocalZip"
        }
        $zipPath = (Resolve-Path $LocalZip).Path
        if ($tagName -eq 'latest') { $tagName = 'local' }
        Write-Host "Installing DayDial from local archive: $zipPath"
    } else {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $headers = @{ 'User-Agent' = 'daydial-installer' }
        $apiUrl = if ($Version -eq 'latest') {
            "https://api.github.com/repos/$Repo/releases/latest"
        } else {
            $tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
            "https://api.github.com/repos/$Repo/releases/tags/$tag"
        }

        Write-Host "Fetching DayDial release metadata ($Version)..."
        $release = Invoke-RestMethod -Uri $apiUrl -Headers $headers
        $tagName = $release.tag_name
        $zipAsset = $release.assets | Where-Object { $_.name -match '^daydial-.*-windows-x64\.zip$' } | Select-Object -First 1
        if (-not $zipAsset) {
            throw "Could not find windows-x64 zip asset in release $tagName."
        }
        $shaAsset = $release.assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' } | Select-Object -First 1

        $zipPath = Join-Path $tmpDir $zipAsset.name
        Write-Host "Downloading $($zipAsset.name) ($tagName)..."
        Invoke-WebRequest -Uri $zipAsset.browser_download_url -OutFile $zipPath -Headers $headers -UseBasicParsing

        if ($shaAsset) {
            $shaPath = Join-Path $tmpDir 'SHA256SUMS.txt'
            Invoke-WebRequest -Uri $shaAsset.browser_download_url -OutFile $shaPath -Headers $headers -UseBasicParsing
            $expected = $null
            foreach ($line in (Get-Content $shaPath)) {
                if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
                    if ($Matches[2] -eq $zipAsset.name) {
                        $expected = $Matches[1].ToLowerInvariant()
                        break
                    }
                }
            }
            if (-not $expected) {
                throw "Checksum entry for $($zipAsset.name) not found in SHA256SUMS.txt."
            }
            $actual = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actual -ne $expected) {
                throw "SHA-256 verification failed! Expected $expected, got $actual."
            }
            Write-Host "SHA-256 verified ($($actual.Substring(0, 12))...)."
        }
    }

    $extractDir = Join-Path $tmpDir 'extracted'
    Expand-Archive -Path $zipPath -DestinationPath $extractDir -Force

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Stop-RunningDayDial -TargetDir $InstallDir

    foreach ($f in $PayloadFiles) {
        $src = Join-Path $extractDir $f
        if (Test-Path $src) {
            $dst = Join-Path $InstallDir $f
            Copy-Item -Path $src -Destination $dst -Force
            Unblock-File -Path $dst -ErrorAction SilentlyContinue
        }
    }

    $exePath = Join-Path $InstallDir 'daydial.exe'
    if (-not (Test-Path $exePath)) {
        throw "daydial.exe not found in extracted archive."
    }

    # Write local offline uninstaller so Windows "Installed Apps" works without internet
    $uninstScriptPath = Join-Path $InstallDir 'uninstall.ps1'
    $escInstallDir = $InstallDir.Replace("'", "''")
    $escDataDir = $DataDir.Replace("'", "''")
    $escShortcutPath = $ShortcutPath.Replace("'", "''")
    $escUninstallRegPath = $UninstallRegPath.Replace("'", "''")
    $escRunRegPath = $RunRegPath.Replace("'", "''")
    $uninstContent = @"
param([switch]`$Purge)
`$ErrorActionPreference = 'SilentlyContinue'
`$installDir = '$escInstallDir'
`$dataDir = '$escDataDir'
`$shortcut = '$escShortcutPath'
`$uninstKey = '$escUninstallRegPath'
`$runKey = '$escRunRegPath'

Get-Process -Name 'daydial' -ErrorAction SilentlyContinue | Where-Object {
    try { (Split-Path `$_.Path -Parent).TrimEnd('\').ToLowerInvariant() -eq `$installDir.TrimEnd('\').ToLowerInvariant() } catch { `$true }
} | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300

if (Test-Path `$shortcut) { Remove-Item `$shortcut -Force }
`$envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', `$true)
if (`$envKey) {
    try {
        `$cur = [string]`$envKey.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if (`$cur) {
            `$norm = `$installDir.TrimEnd('\', '/').ToLowerInvariant()
            `$kept = @(`$cur -split ';' | Where-Object { `$_.Trim() -ne '' -and `$_.Trim().TrimEnd('\', '/').ToLowerInvariant() -ne `$norm })
            `$envKey.SetValue('Path', (`$kept -join ';'), [Microsoft.Win32.RegistryValueKind]::ExpandString)
        }
    } finally {
        `$envKey.Dispose()
    }
}
Remove-ItemProperty -Path `$runKey -Name 'DayDial' -ErrorAction SilentlyContinue
Remove-Item -Path `$uninstKey -Recurse -Force -ErrorAction SilentlyContinue
if (`$Purge -and (Test-Path `$dataDir)) { Remove-Item `$dataDir -Recurse -Force }
Start-Process -FilePath 'cmd.exe' -ArgumentList "/c ping 127.0.0.1 -n 2 >nul & rmdir /s /q `"`$installDir`"" -WindowStyle Hidden
"@
    # Write UTF-8 with BOM so Windows PowerShell 5.1 and PowerShell 7+ both handle non-ASCII user profile paths.
    [System.IO.File]::WriteAllText($uninstScriptPath, $uninstContent, (New-Object System.Text.UTF8Encoding($true)))

    # Register in HKCU Uninstall so DayDial appears in Windows Settings -> Installed Apps
    $displayVer = $tagName.TrimStart('v')
    if ($displayVer -notmatch '^\d+\.\d+') {
        $peVer = ''
        try {
            $peVer = [string](Get-Item $exePath).VersionInfo.ProductVersion
        } catch {}
        if ($peVer -match '(\d+\.\d+(?:\.\d+)?)') {
            $displayVer = $Matches[1]
        } else {
            $displayVer = '0.3.1'
        }
    }
    $sizeKb = [int][Math]::Ceiling(((Get-Item $exePath).Length) / 1024.0)
    New-Item -Path $UninstallRegPath -Force | Out-Null
    Set-ItemProperty -Path $UninstallRegPath -Name 'DisplayName' -Value $AppName
    Set-ItemProperty -Path $UninstallRegPath -Name 'DisplayVersion' -Value $displayVer
    Set-ItemProperty -Path $UninstallRegPath -Name 'Publisher' -Value 'Yanagi42'
    Set-ItemProperty -Path $UninstallRegPath -Name 'InstallLocation' -Value $InstallDir
    Set-ItemProperty -Path $UninstallRegPath -Name 'DisplayIcon' -Value "$exePath,0"
    Set-ItemProperty -Path $UninstallRegPath -Name 'URLInfoAbout' -Value "https://github.com/$Repo"
    Set-ItemProperty -Path $UninstallRegPath -Name 'UninstallString' -Value "powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$uninstScriptPath`""
    Set-ItemProperty -Path $UninstallRegPath -Name 'QuietUninstallString' -Value "powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$uninstScriptPath`""
    Set-ItemProperty -Path $UninstallRegPath -Name 'EstimatedSize' -Value $sizeKb -Type DWord
    Set-ItemProperty -Path $UninstallRegPath -Name 'NoModify' -Value 1 -Type DWord
    Set-ItemProperty -Path $UninstallRegPath -Name 'NoRepair' -Value 1 -Type DWord

    if (-not $NoPath) {
        Add-ToUserPath -TargetDir $InstallDir
    }

    if (-not $NoShortcut) {
        $shortcutDir = Split-Path $ShortcutPath -Parent
        New-Item -ItemType Directory -Force -Path $shortcutDir | Out-Null
        $wsh = New-Object -ComObject WScript.Shell
        $sc = $wsh.CreateShortcut($ShortcutPath)
        $sc.TargetPath = $exePath
        $sc.WorkingDirectory = $InstallDir
        $sc.Description = 'DayDial - Native Windows Screen-Time & Focus Chronometer'
        $sc.Save()
    }

    if ($Autostart) {
        New-Item -Path $RunRegPath -Force | Out-Null
        Set-ItemProperty -Path $RunRegPath -Name $AppName -Value "`"$exePath`" --silent"
    }

    Write-Host ''
    Write-Host "DayDial $tagName installed to $InstallDir" -ForegroundColor Green
    Write-Host "User data directory: $DataDir (preserved across upgrades and uninstalls)"
    if (-not $NoPath) {
        Write-Host 'Added to User PATH (run `daydial today`, `daydial status`, or `daydial doctor` in any new terminal).'
    }
    if (-not $NoShortcut) {
        Write-Host 'Created Start Menu shortcut and registered in Windows Installed Apps.'
    }

    if (-not $NoLaunch) {
        Write-Host 'Launching DayDial...'
        Start-Process -FilePath $exePath -WorkingDirectory $InstallDir
    }
} finally {
    Remove-Item $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
