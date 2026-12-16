# Only repair a stranded Faderbird device on its own USBip virtual controller.
$ErrorActionPreference = 'Stop'
try {
    $mic = 'USB\VID_1209&PID_0001\FaderbirdMic01'
    function Get-ParentId($id) {
        (Get-PnpDeviceProperty -InstanceId $id -KeyName DEVPKEY_Device_Parent).Data
    }
    $hub = Get-ParentId $mic
    $id = Get-ParentId $hub
    if ($id -notmatch '^ROOT\\USB\\[0-9A-F]{4}$' -or
        (Get-PnpDevice -PresentOnly -InstanceId $id).Service -ne 'usbip2_ude') {
        throw 'Could not verify the USBip controller for Faderbird Mic.'
    }
    $children = (Get-PnpDeviceProperty -InstanceId $hub -KeyName DEVPKEY_Device_Children).Data
    if (@($children).Count -ne 1 -or $children[0] -ne $mic) {
        throw 'Faderbird Mic must be the only device on the virtual hub.'
    }
    $ports = & (Join-Path $env:ProgramFiles 'USBip\usbip.exe') port
    if ($LASTEXITCODE -ne 0 -or $ports) {
        throw 'USBip may be in use. Close other Faderbird instances and finish USBip sessions before retrying.'
    }
    if ($Repair) {
        $tool = Join-Path $env:SystemRoot 'System32\pnputil.exe'
        $process = Start-Process -FilePath $tool -Verb RunAs -WindowStyle Hidden -ArgumentList '/restart-device',$id -Wait -PassThru
        if ($process.ExitCode -ne 0) { throw 'Windows could not restart the USBip controller. Restart Windows and retry.' }
    }
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
