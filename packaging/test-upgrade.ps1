# Exercise the compiled installer in disposable Windows CI. Never run setup
# against a contributor's own per-user install or uninstall registration.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'The upgrade test requires a disposable GitHub-hosted runner.'
}
Set-Location -LiteralPath (Join-Path $PSScriptRoot '..')
$setup = @(Get-ChildItem -Path 'dist\VoxArc-*-windows-x64-setup.exe' -File)
if ($setup.Count -ne 1) { throw 'Expected one Windows installer.' }
$folder = Join-Path $env:RUNNER_TEMP ('VoxArc upgrade ' + [guid]::NewGuid())
function Install-TestVoxArc {
    $parameters = @('/VERYSILENT', '/NORESTART', '/SP-', '/NOICONS', '/SUPPRESSMSGBOXES', ('/DIR="' + $folder + '"'))
    $process = Start-Process -FilePath $setup[0].FullName -ArgumentList $parameters -WindowStyle Hidden -PassThru
    if (!$process.WaitForExit(90000) -or $process.ExitCode -ne 0) {
        throw 'Silent installation failed or timed out.'
    }
    foreach ($name in @('VoxArc.exe', 'voxarcctl.exe', 'THIRD-PARTY-NOTICES.txt')) {
        $path = Join-Path $folder $name
        $from = if ($name.EndsWith('.exe')) { Join-Path 'target\release' $name } else { $name }
        if ((Get-FileHash -LiteralPath $path).Hash -ne (Get-FileHash -LiteralPath $from).Hash) {
            throw "Installed content differs for $name"
        }
    }
}

Install-TestVoxArc
$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName = Join-Path $folder 'VoxArc.exe'
$info.Arguments = '--mcp-stdio'
$info.UseShellExecute = $false
$info.RedirectStandardInput = $true
$info.CreateNoWindow = $true
$proxy = [Diagnostics.Process]::Start($info)
try {
    Install-TestVoxArc
    if ($proxy.HasExited) { throw 'Upgrading interrupted the stdio proxy.' }
    $version = & (Join-Path $folder 'voxarcctl.exe') --version
    if ($LASTEXITCODE -or $version -ne (& .\target\release\voxarcctl.exe --version)) {
        throw 'The upgraded CLI cannot report its version.'
    }
} finally {
    $proxy.StandardInput.Close()
    if (!$proxy.WaitForExit(10000)) { throw 'The proxy did not exit on EOF.' }
}
