#Requires -Version 7.0
# Install the locally built release for this user. Audio drivers are separate.
param([switch]$InstallCli, [switch]$ResumeMix)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Push-Location -LiteralPath $PSScriptRoot
try {
    New-Item -ItemType Directory -Force -Path target | Out-Null
    blood build delivery.main -o target/delivery.exe
    $arguments = @('install-local')
    if ($InstallCli) { $arguments += '--install-cli' }
    if ($ResumeMix) { $arguments += '--resume-mix' }
    ./target/delivery.exe @arguments
} finally {
    Pop-Location
}
