$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath (Join-Path $PSScriptRoot '..')
$metadata = cargo.exe metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'Could not read Cargo metadata' }
$version = $metadata.packages[0].version
$compiler = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    (Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Inno Setup 6\ISCC.exe')
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object {Test-Path -LiteralPath $_} | Select-Object -First 1
if (!$compiler) { throw 'Install Inno Setup 6 to compile the Windows installer.' }
& $compiler /Q "/DVersion=$version" packaging/windows.iss
if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed' }
$installer = "dist/Faderbird-$version-windows-x64-setup.exe"
if (!(Test-Path -LiteralPath $installer)) { throw 'Missing installer' }
$actual = & ./target/release/faderbird-cli.exe --version
if ($actual -ne "faderbird $version") { throw 'CLI version mismatch' }
Get-FileHash -LiteralPath $installer
