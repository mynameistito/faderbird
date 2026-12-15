# Install the current release for this user. Audio drivers are separate.
param([switch]$InstallCli, [switch]$ResumeMix)
$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot 'target\release\faderbird.exe'
$cli = Join-Path $PSScriptRoot 'target\release\faderbird-cli.exe'
if (!(Test-Path -LiteralPath $exe) -or !(Test-Path -LiteralPath $cli)) {
    throw 'Build Faderbird first with cargo build --release --locked.'
}
$folder = Join-Path $env:LOCALAPPDATA 'Programs\Faderbird'
$destination = Join-Path $folder 'Faderbird.exe'
New-Item -ItemType Directory -Path $folder -Force | Out-Null
Copy-Item -LiteralPath $exe -Destination $destination -Force
Copy-Item -LiteralPath $cli -Destination $folder -Force
if ($InstallCli) {
    $install = Start-Process -FilePath $destination -ArgumentList '--install-cli' -WindowStyle Hidden -Wait -PassThru
    if ($install.ExitCode -ne 0) { throw 'Unable to install faderbird. Check for an existing command in your local bin folder.' }
}
foreach ($doc in 'README.md','LICENSE','THIRD_PARTY.md','THIRD-PARTY-NOTICES.txt') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $doc) -Destination $folder -Force
}
$assets = Join-Path $PSScriptRoot 'assets\brand'
if (Test-Path -LiteralPath $assets -PathType Container) {
    $artwork = New-Item -ItemType Directory -Path (Join-Path $folder 'assets\brand') -Force
    foreach ($mark in 'faderbird.png','faderbird.svg') {
        Copy-Item -LiteralPath (Join-Path $assets $mark) -Destination $artwork.FullName -Force
    }
}
$settings = Join-Path $env:LOCALAPPDATA 'VoxArc'
New-Item -ItemType Directory -Path $settings -Force | Out-Null
foreach ($file in 'session.json','mcp.json') {
    $legacy = Join-Path $env:LOCALAPPDATA "Blood\$file"
    $current = Join-Path $settings $file
    if ((Test-Path -LiteralPath $legacy) -and !(Test-Path -LiteralPath $current)) {
        Copy-Item -LiteralPath $legacy -Destination $current
    }
}
$programs = [Environment]::GetFolderPath('Programs')
$shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $programs 'Faderbird.lnk'))
$shortcut.TargetPath = $destination
$shortcut.WorkingDirectory = $folder
$shortcut.Description = 'Faderbird microphone mixer and NVIDIA Broadcast controls'
$shortcut.Save()
# The first launch prepares the mix but leaves audio stopped.
$launchArgs = @('--setup','--migrate-mic')
if ($ResumeMix) { $launchArgs += '--start-mix' }
Start-Process -FilePath $destination -WorkingDirectory $folder -ArgumentList $launchArgs -PassThru | Select-Object Id, ProcessName
