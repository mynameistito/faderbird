# A comma-decimal culture must not affect CLI arguments. Both 15 and -12
# are in range, so accepting commas as group separators would cause writes.
[Threading.Thread]::CurrentThread.CurrentCulture = [Globalization.CultureInfo]::GetCultureInfo('de-DE')
$slider = [pscustomobject]@{
    Current = [pscustomobject]@{ Minimum = -20.5; Maximum = 30.25 }
    Writes = [Collections.Generic.List[double]]::new()
}
$slider | Add-Member -MemberType ScriptMethod -Name SetValue -Value {
    param([double]$value)
    $this.Writes.Add($value)
}

$valid = @{
    '1.5' = 1.5
    '-1.25e1' = -12.5
    '2.5E-1' = 0.25
    '-20.5' = -20.5
    '30.25' = 30.25
}
foreach ($case in $valid.GetEnumerator()) {
    $slider.Writes.Clear()
    Set-FaderbirdSlider $slider $case.Key
    if ($slider.Writes.Count -ne 1 -or $slider.Writes[0] -ne $case.Value) {
        throw "Wrong slider write for $($case.Key)"
    }
}

foreach ($text in '1,5', '-1,2', 'NaN', 'Infinity', '-Infinity', '-20.501', '30.251') {
    $slider.Writes.Clear()
    $rejected = $false
    try { Set-FaderbirdSlider $slider $text } catch { $rejected = $true }
    if (!$rejected -or $slider.Writes.Count -ne 0) {
        throw "Expected rejection without a slider write for $text"
    }
}
[Console]::WriteLine('slider fixture passed')
