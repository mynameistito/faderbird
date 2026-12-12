# Called from the app with a private working directory and no interpolated user input.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {
    $name = 'USBip-0.9.8.1-x64.exe'
    $path = Join-Path (Get-Location) $name
    if (!(Test-Path -LiteralPath $path)) {
        $url = "https://github.com/vadimgrn/usbip-win2/releases/download/v.0.9.8.1/$name"
        Invoke-WebRequest -Uri $url -UseBasicParsing -OutFile $path -TimeoutSec 120
    }
    # Hold a read-only lock across validation and launch.
    $lock = [IO.File]::Open($path, 'Open', 'Read', 'Read')
    try {
        if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne '38cad6d4432b52d5bb9409d9ad03b72fdffc4ada4cd3a48fbeca1a2752a8518a') {
            throw 'USBip package checksum mismatch. Setup stopped.'
        }
        $sig = Get-AuthenticodeSignature -LiteralPath $path
        if ($sig.Status -ne 'Valid') { throw "USBip signature validation failed ($($sig.Status))." }
        if ($VerifyOnly) { return }
        if (Get-Process -Name 'usbip-0.9.8.1-x64','usbip-0.9.8.1-x64.tmp' -ErrorAction SilentlyContinue) {
            throw 'Close the other USBip installer and try again.'
        }
        $options = '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/SP-','/COMPONENTS=main,client'
        $setup = Start-Process -FilePath $path -Verb RunAs -ArgumentList $options -PassThru -Wait -WindowStyle Hidden
        if ($setup.ExitCode -eq 3010) { throw 'Windows needs a restart to finish installing USBip.' }
        if ($setup.ExitCode -ne 0) { throw "USBip setup returned $($setup.ExitCode)." }
    } finally {
        $lock.Dispose()
    }
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
