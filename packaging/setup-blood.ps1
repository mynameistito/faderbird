# Bootstrap the pinned compiler before running the Blood delivery program.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$version = '0.0.22'
$toolchain = Join-Path $env:RUNNER_TEMP "blood-$version"

switch ("$env:RUNNER_OS/$env:RUNNER_ARCH") {
    'Windows/X64' {
        $asset = "blood-$version-windows-x86_64.zip"
        $checksum = '52292dd17861f8f33edab7b8f395e52487d184c5da01c6e2392d2cb2132cfbff'
        $bin = Join-Path $toolchain 'bin'
        $compiler = Join-Path $bin 'blood.exe'
        $store = Join-Path $toolchain 'share/blood/std-store'
    }
    'macOS/ARM64' {
        $asset = "blood-$version-macos-arm64.tar.gz"
        $checksum = 'c25990eff1787df0a1be04a66173f5f46c32d0c9c90766ec3b28a70d6f17d5c4'
        $bin = $toolchain
        $compiler = Join-Path $bin 'blood'
        $store = Join-Path $toolchain 'std-store'
    }
    'Linux/X64' {
        $asset = "blood-$version-linux-x86_64.tar.gz"
        $checksum = 'f2189452575967f00d754e8a9c67dc6a915f9d8e8110b65514dcf52547e20b7b'
        $bin = $toolchain
        $compiler = Join-Path $bin 'blood'
        $store = Join-Path $toolchain 'std-store'
    }
    default { throw "Unsupported Blood runner $env:RUNNER_OS/$env:RUNNER_ARCH" }
}

$archive = Join-Path $env:RUNNER_TEMP $asset
curl --fail --silent --show-error --location --retry 3 --output $archive "https://github.com/anomalyco/blood/releases/download/v$version/$asset"
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $checksum) {
    throw "Checksum mismatch for $asset"
}
New-Item -ItemType Directory -Path $toolchain | Out-Null
if ($IsWindows) {
    Expand-Archive -LiteralPath $archive -DestinationPath $toolchain
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    $tools = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (!$tools) { throw 'The MSVC x64 toolchain and Windows SDK are required.' }
    & (Join-Path $tools 'Common7/Tools/Launch-VsDevShell.ps1') -Arch amd64 -HostArch amd64 -SkipAutomaticLocation
    if (!$env:LIB) { throw 'The Visual Studio developer shell did not set LIB.' }
    $llvm = Join-Path $env:ProgramFiles 'LLVM/bin'
    $clang = Join-Path $llvm 'clang.exe'
    if (!(Test-Path -LiteralPath $clang) -or !(Test-Path -LiteralPath (Join-Path $llvm 'lld-link.exe'))) {
        throw 'Clang and lld-link are required on the Windows runner.'
    }
    $llvm | Add-Content -LiteralPath $env:GITHUB_PATH -Encoding utf8
    "BLOOD_CC=$clang" | Add-Content -LiteralPath $env:GITHUB_ENV -Encoding utf8
    "LIB=$env:LIB" | Add-Content -LiteralPath $env:GITHUB_ENV -Encoding utf8
    "LIBPATH=$env:LIBPATH" | Add-Content -LiteralPath $env:GITHUB_ENV -Encoding utf8
    "INCLUDE=$env:INCLUDE" | Add-Content -LiteralPath $env:GITHUB_ENV -Encoding utf8
} else {
    tar -xzf $archive -C $toolchain
    $cc = if ($IsLinux) { 'clang-18' } else { 'clang' }
    $clang = (Get-Command $cc -CommandType Application | Select-Object -First 1).Source
    "BLOOD_CC=$clang" | Add-Content -LiteralPath $env:GITHUB_ENV -Encoding utf8
}
if (!(Test-Path -LiteralPath (Join-Path $store 'sysroot.k2') -PathType Leaf)) {
    throw 'Blood standard library is missing from the verified archive.'
}
if ((& $compiler --version) -notlike "blood $version (*") { throw 'Unexpected Blood version.' }
$bin | Add-Content -LiteralPath $env:GITHUB_PATH -Encoding utf8
"BLOOD_STD_STORE=$store" | Add-Content -LiteralPath $env:GITHUB_ENV -Encoding utf8
'BLOOD_TOOLCHAIN_AUTO=0' | Add-Content -LiteralPath $env:GITHUB_ENV -Encoding utf8
