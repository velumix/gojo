$ErrorActionPreference = 'Stop'

$projectDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\Gojo'
$binaryPath = Join-Path $installDir 'gojo.exe'

New-Item -ItemType Directory -Path $installDir -Force | Out-Null
& (Join-Path $projectDir 'tools\stop-installed-gojo.ps1') -InstallDir $installDir

Push-Location $projectDir
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw 'Cargo release build failed.'
    }
}
finally {
    Pop-Location
}

$releaseExe = Join-Path $projectDir 'target\release\gojo.exe'
if (-not (Test-Path -LiteralPath $releaseExe)) {
    throw "Built executable not found: $releaseExe"
}

Copy-Item -LiteralPath $releaseExe -Destination $binaryPath -Force
Copy-Item -LiteralPath (Join-Path $projectDir 'README.md') -Destination (Join-Path $installDir 'README.md') -Force
Copy-Item -LiteralPath (Join-Path $projectDir 'docs\Getting Started.txt') -Destination (Join-Path $installDir 'Getting Started.txt') -Force
Copy-Item -LiteralPath (Join-Path $projectDir 'LICENSE') -Destination (Join-Path $installDir 'LICENSE') -Force
Copy-Item -LiteralPath (Join-Path $projectDir 'tools\stop-installed-gojo.ps1') -Destination (Join-Path $installDir 'stop-installed-gojo.ps1') -Force
New-Item -ItemType Directory -Path (Join-Path $projectDir 'build') -Force | Out-Null
Copy-Item -LiteralPath $releaseExe -Destination (Join-Path $projectDir 'build\gojo.exe') -Force

# Add install dir to user PATH if not already present
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$pathEntries = @()
if ($userPath) {
    $pathEntries = $userPath -split ';' | Where-Object { $_ -and $_.Trim() -ne '' }
}
$alreadyInPath = $pathEntries | Where-Object { $_.TrimEnd('\') -ieq $installDir.TrimEnd('\') }
if (-not $alreadyInPath) {
    $newUserPath = (@($pathEntries) + $installDir) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $newUserPath, 'User')
}

$shell = New-Object -ComObject WScript.Shell

# Startup shortcut (--watch background tray watcher)
$startupDir = [Environment]::GetFolderPath('Startup')
$startupShortcutPath = Join-Path $startupDir 'Gojo.lnk'
$startupShortcut = $shell.CreateShortcut($startupShortcutPath)
$startupShortcut.TargetPath = $binaryPath
$startupShortcut.Arguments = '--watch'
$startupShortcut.WorkingDirectory = $installDir
$startupShortcut.WindowStyle = 7
$startupShortcut.Save()

# Start Menu shortcut (Desktop App)
$startMenuDir = Join-Path ([Environment]::GetFolderPath('Programs')) 'Gojo'
New-Item -ItemType Directory -Path $startMenuDir -Force | Out-Null
$startMenuShortcutPath = Join-Path $startMenuDir 'Gojo Desktop App.lnk'
$startMenuShortcut = $shell.CreateShortcut($startMenuShortcutPath)
$startMenuShortcut.TargetPath = $binaryPath
$startMenuShortcut.WorkingDirectory = $installDir
$startMenuShortcut.Description = 'Gojo — Roblox Studio Desktop App, MCP Proxy & Sync Toolkit'
$startMenuShortcut.Save()

# Desktop shortcut (Desktop App)
$desktopDir = [Environment]::GetFolderPath('Desktop')
$desktopShortcutPath = Join-Path $desktopDir 'Gojo.lnk'
$desktopShortcut = $shell.CreateShortcut($desktopShortcutPath)
$desktopShortcut.TargetPath = $binaryPath
$desktopShortcut.WorkingDirectory = $installDir
$desktopShortcut.Description = 'Gojo — Roblox Studio Desktop App, MCP Proxy & Sync Toolkit'
$desktopShortcut.Save()

$watcher = Start-Process -FilePath $binaryPath -ArgumentList '--watch' -WorkingDirectory $installDir -WindowStyle Hidden -PassThru
Start-Sleep -Seconds 2
$watcher.Refresh()
if ($watcher.HasExited) {
    throw 'Gojo stopped immediately. Installation verification failed.'
}

Write-Host "Installed Gojo v0.3.0: $binaryPath"
Write-Host "Start Menu shortcut: $startMenuShortcutPath"
Write-Host "Desktop shortcut:    $desktopShortcutPath"
Write-Host "Startup watcher:     $startupShortcutPath"
Write-Host "User PATH updated:   $installDir"
Write-Host "Log file:            $env:LOCALAPPDATA\Gojo\gojo.log"
