param(
    [switch]$SkipBuild,
    [switch]$NoAutoStart,
    [switch]$NoDesktopShortcut
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$installDir = Join-Path $env:LOCALAPPDATA "NeptuneTray"
$installedExe = Join-Path $installDir "neptune-tray.exe"
$builtExe = Join-Path $repoRoot "target\release\neptune-tray.exe"

# The downloadable package ships the executable next to this script, so there is nothing to build.
$packagedExe = Join-Path $repoRoot "neptune-tray.exe"
if (Test-Path $packagedExe) {
    $builtExe = $packagedExe
    $SkipBuild = $true
}

if (-not $SkipBuild) {
    Push-Location $repoRoot
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

if (-not (Test-Path $builtExe)) {
    throw "Release binary not found at $builtExe"
}

# Windows keeps the executable locked until the old process is really gone.
$running = Get-Process -Name "neptune-tray" -ErrorAction SilentlyContinue
if ($running) {
    $running | Stop-Process -Force
    $running | Wait-Process -Timeout 10 -ErrorAction SilentlyContinue
}

New-Item -ItemType Directory -Path $installDir -Force | Out-Null
Copy-Item -Path $builtExe -Destination $installedExe -Force
# Drop the "downloaded from the internet" mark so Windows does not ask again at every sign-in.
Unblock-File -Path $installedExe

if (-not $NoAutoStart) {
    # A fresh Windows profile may not have this key. Never recreate an existing one: that empties it.
    $runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
    if (-not (Test-Path $runKey)) {
        New-Item -Path $runKey -Force | Out-Null
    }
    Set-ItemProperty -Path $runKey -Name "NeptuneTray" -Value "`"$installedExe`"" -Type String
}

$wsh = New-Object -ComObject WScript.Shell

$startMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$startShortcut = $wsh.CreateShortcut((Join-Path $startMenuDir "Neptune Tray.lnk"))
$startShortcut.TargetPath = $installedExe
$startShortcut.WorkingDirectory = $installDir
$startShortcut.IconLocation = "$installedExe,0"
$startShortcut.Description = "ATK Neptune N9 V2 Ultimate Battery Indicator"
$startShortcut.Save()

if (-not $NoDesktopShortcut) {
    $desktopDir = [Environment]::GetFolderPath("Desktop")
    $deskShortcut = $wsh.CreateShortcut((Join-Path $desktopDir "Neptune Tray.lnk"))
    $deskShortcut.TargetPath = $installedExe
    $deskShortcut.WorkingDirectory = $installDir
    $deskShortcut.IconLocation = "$installedExe,0"
    $deskShortcut.Description = "ATK Neptune N9 V2 Ultimate Battery Indicator"
    $deskShortcut.Save()
}

# Launch independently via WMI so the process outlives any calling shell job object.
$res = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{
    CommandLine      = "`"$installedExe`""
    CurrentDirectory = $installDir
}
if ($res.ReturnValue -ne 0) {
    Start-Process -FilePath $installedExe -WorkingDirectory $installDir
}

# Wait briefly for Explorer to register both spacer slots in NotifyIconSettings, promote them
# to the right of the `^` chevron, and relaunch once if any slot was newly promoted.
Start-Sleep -Seconds 2
$newlyPromoted = $false
Get-ChildItem "HKCU:\Control Panel\NotifyIconSettings" -ErrorAction SilentlyContinue | ForEach-Object {
    $props = Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue
    if ($props.ExecutablePath -eq $installedExe -and $props.IsPromoted -ne 1) {
        Set-ItemProperty -Path $_.PSPath -Name "IsPromoted" -Value 1 -Type DWord -ErrorAction SilentlyContinue
        $newlyPromoted = $true
    }
}
if ($newlyPromoted) {
    Stop-Process -Name "neptune-tray" -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 400
    $res2 = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{
        CommandLine      = "`"$installedExe`""
        CurrentDirectory = $installDir
    }
    if ($res2.ReturnValue -ne 0) {
        Start-Process -FilePath $installedExe -WorkingDirectory $installDir
    }
    Start-Sleep -Seconds 1
}

Write-Output "Installed Neptune Tray to $installedExe"
