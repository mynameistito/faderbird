# Exercise the compiled installer in disposable Windows CI. Never run setup
# against a contributor's own per-user install or uninstall registration.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'The upgrade test requires a disposable GitHub-hosted runner.'
}
Set-Location -LiteralPath (Join-Path $PSScriptRoot '..')
$setup = @(Get-ChildItem -Path 'dist\Faderbird-*-windows-x64-setup.exe' -File)
if ($setup.Count -ne 1) { throw 'Expected one Windows installer.' }
$cliHome = Join-Path $env:RUNNER_TEMP ('Faderbird upgrade ' + [guid]::NewGuid())
$folder = Join-Path $cliHome 'AppData\Local\Programs\Faderbird'
function Install-TestFaderbird {
    param([switch]$Upgrade)
    $parameters = @('/VERYSILENT', '/NORESTART', '/SP-', '/NOICONS', '/SUPPRESSMSGBOXES')
    if (!$Upgrade) { $parameters += '/DIR="' + $folder + '"' }
    $process = Start-Process -FilePath $setup[0].FullName -ArgumentList $parameters -WindowStyle Hidden -PassThru
    if (!$process.WaitForExit(90000) -or $process.ExitCode -ne 0) {
        throw 'Silent installation failed or timed out.'
    }
    foreach ($name in @('Faderbird.exe', 'faderbird-cli.exe', 'THIRD-PARTY-NOTICES.txt', 'README.md')) {
        $path = Join-Path $folder $name
        $from = if ($name.EndsWith('.exe')) { Join-Path 'target\release' $name } else { $name }
        if ((Get-FileHash -LiteralPath $path).Hash -ne (Get-FileHash -LiteralPath $from).Hash) {
            throw "Installed content differs for $name"
        }
    }
}

function Test-FaderbirdProxy($client, [int]$id, [hashtable]$commands) {
    $request = @{jsonrpc='2.0'; id=$id; method='tools/list'} | ConvertTo-Json -Compress
    $client.StandardInput.WriteLine($request)
    $client.StandardInput.Flush()
    $response = $client.StandardOutput.ReadLineAsync()
    if (!$response.Wait(15000)) { throw 'The stdio proxy timed out.' }
    $message = $response.Result | ConvertFrom-Json -Depth 50
    if ($message.id -ne $id -or 'get_status' -notin $message.result.tools.name) {
        throw 'The stdio proxy lost its tool list.'
    }
    # Compare against the desktop's actual catalog, including after upgrade.
    $tools = @($message.result.tools.name)
    if ($tools.Count -ne $commands.Count -or
        (Compare-Object -ReferenceObject $tools -DifferenceObject @($commands.Values) -CaseSensitive)) {
        throw 'The installed CLI must expose one command for every MCP tool.'
    }
}

Install-TestFaderbird
# Exercise the public command without touching the runner's real home directory.
$setupCli = [Diagnostics.ProcessStartInfo]::new()
$setupCli.FileName = Join-Path $folder 'Faderbird.exe'
$setupCli.Arguments = '--install-cli'
$setupCli.UseShellExecute = $false
$setupCli.CreateNoWindow = $true
$setupCli.Environment['USERPROFILE'] = $cliHome
$cliPath = Join-Path $cliHome '.local/bin/faderbird.exe'
# Emulate launching this copy from outside the standard installation. Its
# bundled CLI must still use the sibling desktop, but publishing a shared
# command that would start a different desktop must fail before any write.
$setupCli.Environment['LOCALAPPDATA'] = Join-Path $cliHome 'Other Local'
$other = [Diagnostics.Process]::Start($setupCli)
if (!$other.WaitForExit(10000) -or $other.ExitCode -eq 0 -or (Test-Path -LiteralPath $cliPath)) {
    throw 'A nonstandard installation published a command for another desktop.'
}
$sibling = [Diagnostics.ProcessStartInfo]::new()
$sibling.FileName = Join-Path $folder 'faderbird-cli.exe'
$sibling.Arguments = 'self-test'
$sibling.UseShellExecute = $false
$sibling.CreateNoWindow = $true
$sibling.RedirectStandardOutput = $true
$sibling.Environment['USERPROFILE'] = $cliHome
$sibling.Environment['LOCALAPPDATA'] = $setupCli.Environment['LOCALAPPDATA']
$localTest = [Diagnostics.Process]::Start($sibling)
$report = $localTest.StandardOutput.ReadToEndAsync()
if (!$localTest.WaitForExit(30000) -or $localTest.ExitCode -ne 0 -or !$report.Result.Contains('Faderbird native audio self-test: PASS')) {
    throw 'The bundled command did not use its sibling desktop.'
}
$setupCli.Environment['LOCALAPPDATA'] = Join-Path $cliHome 'AppData\Local'
foreach ($attempt in 1..2) {
    $install = [Diagnostics.Process]::Start($setupCli)
    if (!$install.WaitForExit(10000) -or $install.ExitCode -ne 0) { throw 'CLI installation failed.' }
    if ((& $cliPath --version) -ne (& (Join-Path $folder 'faderbird-cli.exe') --version)) {
        throw 'The installed faderbird command does not match the bundled version.'
    }
}
# Exercise the public copy against this staged installation, without opening
# a desktop window or relying on a running server.
$probe = [Diagnostics.ProcessStartInfo]::new()
$probe.FileName = $cliPath
$probe.UseShellExecute = $false
$probe.CreateNoWindow = $true
$probe.RedirectStandardOutput = $true
$probe.Environment['USERPROFILE'] = $cliHome
$probe.Environment['LOCALAPPDATA'] = $setupCli.Environment['LOCALAPPDATA']
foreach ($check in @(
    @{ arguments = 'ui --help'; expected = 'faderbird ui open' },
    @{ arguments = 'tools --json'; expected = 'get_status' },
    @{ arguments = 'self-test'; expected = 'Faderbird native audio self-test: PASS' }
)) {
    $probe.Arguments = $check.arguments
    $commandTest = [Diagnostics.Process]::Start($probe)
    $output = $commandTest.StandardOutput.ReadToEndAsync()
    if (!$commandTest.WaitForExit(30000) -or $commandTest.ExitCode -ne 0 -or !$output.Result.Contains($check.expected)) {
        throw "Staged faderbird $($check.arguments) failed."
    }
    if ($check.arguments -eq 'tools --json') {
        $commands = @{}
        foreach ($entry in ($output.Result | ConvertFrom-Json)) {
            if (!$entry.command -or $entry.command -eq $entry.tool -or $commands.ContainsKey($entry.command)) {
                throw "Missing or duplicate faderbird command for $($entry.tool)."
            }
            $commands.Add($entry.command, $entry.tool)
        }
    }
}
Set-Content -LiteralPath $cliPath -Value 'Foreign command' -NoNewline
$conflict = [Diagnostics.Process]::Start($setupCli)
if (!$conflict.WaitForExit(10000) -or $conflict.ExitCode -eq 0 -or (Get-Content -LiteralPath $cliPath -Raw) -cne 'Foreign command') {
    throw 'CLI installation must preserve unrelated commands.'
}

$info = [Diagnostics.ProcessStartInfo]::new()
$info.FileName = Join-Path $folder 'Faderbird.exe'
$info.Arguments = '--mcp-stdio'
$info.UseShellExecute = $false
$info.RedirectStandardInput = $true
$info.RedirectStandardOutput = $true
$info.CreateNoWindow = $true
# Only the disposable hosted runner above may exercise the real uninstall hook.
function Uninstall-TestFaderbird {
    $uninstaller = Join-Path $folder 'unins000.exe'
    $process = Start-Process -FilePath $uninstaller -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -WindowStyle Hidden -PassThru -Wait
    if ($process.ExitCode -ne 0 -or (Test-Path -LiteralPath $info.FileName)) {
        throw 'Silent uninstallation failed.'
    }
}

$run = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Software\Microsoft\Windows\CurrentVersion\Run')
try {
    if ($run.GetValueNames() -contains 'Faderbird') { throw 'Unexpected sign-in registration after installation.' }
    $command = '"' + $info.FileName + '" --login'
    $run.SetValue('Faderbird', $command)
    $proxy = [Diagnostics.Process]::Start($info)
    try {
        Test-FaderbirdProxy $proxy 1 $commands
        Set-Content -LiteralPath (Join-Path $folder 'README.md') -Value 'Previous installation'
        $legacyCli = Join-Path $folder 'voxarcctl.exe'
        Copy-Item -LiteralPath (Join-Path $folder 'faderbird-cli.exe') -Destination $legacyCli
        Install-TestFaderbird -Upgrade
        if (Test-Path -LiteralPath $legacyCli) { throw 'Upgrade left the old bundled CLI installed.' }
        if ($run.GetValue('Faderbird') -cne $command) { throw 'Upgrade lost the sign-in opt-in.' }
        if ($proxy.HasExited) { throw 'Upgrading interrupted the stdio proxy.' }
        Test-FaderbirdProxy $proxy 2 $commands
        $version = & (Join-Path $folder 'faderbird-cli.exe') --version
        if ($LASTEXITCODE -or $version -ne (& .\target\release\faderbird-cli.exe --version)) {
            throw 'The upgraded CLI cannot report its version.'
        }
    } finally {
        $proxy.StandardInput.Close()
        if (!$proxy.WaitForExit(10000)) { throw 'The proxy did not exit on EOF.' }
    }

    Uninstall-TestFaderbird
    if ($run.GetValueNames() -contains 'Faderbird') { throw 'Uninstall left an orphaned sign-in registration.' }

    # The installer remembers the junction spelling. The desktop stores the resolved path.
    $realFolder = $folder + ' physical'
    $folder = $folder + ' junction'
    New-Item -ItemType Directory -Path $realFolder | Out-Null
    New-Item -ItemType Junction -Path $folder -Target $realFolder | Out-Null
    $info.FileName = Join-Path $realFolder 'Faderbird.exe'
    Install-TestFaderbird
    $command = '"' + $info.FileName + '" --login'
    $run.SetValue('Faderbird', $command)
    Uninstall-TestFaderbird
    if ($run.GetValueNames() -contains 'Faderbird') { throw 'Junction uninstall left a sign-in registration.' }

    $folder = $realFolder + ' missing image'
    New-Item -ItemType Directory -Path $realFolder -Force | Out-Null
    New-Item -ItemType Junction -Path $folder -Target $realFolder | Out-Null
    Install-TestFaderbird
    $run.SetValue('Faderbird', $command)
    Remove-Item -LiteralPath $info.FileName
    Uninstall-TestFaderbird
    if ($run.GetValueNames() -contains 'Faderbird') { throw 'Missing executable left a sign-in registration.' }

    $folder = $realFolder + ' separate'
    $info.FileName = Join-Path $folder 'Faderbird.exe'
    $foreign = '"' + (Join-Path $folder 'Other\Faderbird.exe') + '" --login'
    $run.SetValue('Faderbird', $foreign)
    Install-TestFaderbird
    Uninstall-TestFaderbird
    if ($run.GetValue('Faderbird') -cne $foreign) { throw 'A different installation lost its sign-in registration.' }
} finally {
    if ($foreign -and $run.GetValue('Faderbird') -ceq $foreign) { $run.DeleteValue('Faderbird') }
    if ($command -and $run.GetValue('Faderbird') -ceq $command) { $run.DeleteValue('Faderbird') }
    $run.Dispose()
}
