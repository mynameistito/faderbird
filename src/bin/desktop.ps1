# Local Windows accessibility client. No MCP connection or foreground keystrokes.
param([switch]$FunctionsOnly)
$ErrorActionPreference = 'Stop'

function Set-FaderbirdSlider($pattern, [string]$text) {
    $value = [double]::Parse($text, [Globalization.NumberStyles]::Float,
        [Globalization.CultureInfo]::InvariantCulture)
    $range = $pattern.Current
    if ([double]::IsNaN($value) -or [double]::IsInfinity($value) -or
        $value -lt $range.Minimum -or $value -gt $range.Maximum) {
        throw 'Value outside slider range.'
    }
    $pattern.SetValue($value)
}

if ($FunctionsOnly) { return }
[Console]::InputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
try {
    $request = [Console]::ReadLine() | ConvertFrom-Json
    # The tray and console can own other windows, including the handle
    # reported by Process.MainWindowHandle. Match the desktop by title and PID.
    # Open CLI uses a canonical path. Get-Process may report the same
    # executable with or without the extended drive or UNC prefix.
    function Get-FaderbirdImagePath([string]$image) {
        $path = [IO.Path]::GetFullPath($image)
        if ($path.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
            return '\\' + $path.Substring(8)
        }
        if ($path -match '^\\\\\?\\[A-Za-z]:\\') { return $path.Substring(4) }
        return $path
    }
    $exe = Get-FaderbirdImagePath $request.exe
    $owners = @(Get-Process -Name Faderbird -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and (Get-FaderbirdImagePath $_.Path) -eq $exe } | Select-Object -ExpandProperty Id)
    $missing = 'Expected one visible Faderbird window. Run faderbird ui open first.'
    if (!$owners.Count) { throw $missing }
    Add-Type -AssemblyName UIAutomationClient
    $desktop = [System.Windows.Automation.AutomationElement]::RootElement
    $named = [System.Windows.Automation.PropertyCondition]::new(
        [System.Windows.Automation.AutomationElement]::NameProperty, 'Faderbird')
    $windows = @($desktop.FindAll([System.Windows.Automation.TreeScope]::Children, $named) |
        Where-Object { $_.Current.ProcessId -in $owners -and !$_.Current.IsOffscreen })
    if ($windows.Count -ne 1) { throw $missing }
    $root = $windows[0]
    $ownerId = $root.Current.ProcessId
    # A password field may itself contain accessible children. Prune the
    # whole subtree before reading labels or matching selectors.
    function Get-FaderbirdControl($parent) {
        foreach ($node in $parent.FindAll([System.Windows.Automation.TreeScope]::Children,
                [System.Windows.Automation.Condition]::TrueCondition)) {
            if ($node.Current.ProcessId -ne $ownerId -or $node.Current.IsPassword) { continue }
            $node
            Get-FaderbirdControl $node
        }
    }
    $nodes = @(Get-FaderbirdControl $root)
    if ($request.op -eq 'list') {
        $rows = foreach ($node in $nodes) {
            $info = $node.Current
            $patterns = @($node.GetSupportedPatterns() | ForEach-Object { $_.ProgrammaticName.Replace('PatternIdentifiers.Pattern', '') })
            if (!$info.AutomationId -and !$info.Name -and !$patterns.Count) { continue }
            $selector = if ($info.AutomationId -and $info.AutomationId -cnotmatch '^(name|node):') {
                $info.AutomationId
            } else { 'node:' + ($node.GetRuntimeId() -join '.') }
            $row = [ordered]@{ selector=$selector; id=$info.AutomationId; name=$info.Name; type=$info.ControlType.ProgrammaticName;
                enabled=$info.IsEnabled; patterns=$patterns }
            $pattern = $null
            if ($node.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pattern)) {
                $row.toggle = $pattern.Current.ToggleState.ToString()
            }
            if ($node.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern)) {
                $row.selected = $pattern.Current.IsSelected
            }
            if ($node.TryGetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern, [ref]$pattern)) {
                $row.value = $pattern.Current.Value
            }
            $row
        }
        [Console]::WriteLine((ConvertTo-Json -InputObject @($rows) -Depth 4 -Compress))
        exit 0
    }
    $key = $request.key
    $targets = @($nodes | Where-Object {
        if ($request.by -eq 'name') { $_.Current.Name -ceq $key }
        elseif ($request.by -eq 'node') { ($_.GetRuntimeId() -join '.') -ceq $key }
        else { $_.Current.AutomationId -ceq $key }
    })
    if ($targets.Count -ne 1) { throw 'Expected one matching control. Run faderbird ui list.' }
    $node = $targets[0]
    if (!$node.Current.IsEnabled -or $node.Current.IsPassword) { throw 'Control unavailable.' }
    $pattern = $null
    switch ($request.op) {
        'press' {
            if ($node.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$pattern)) { $pattern.Invoke() }
            elseif ($node.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pattern)) { $pattern.Toggle() }
            elseif ($node.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern)) { $pattern.Select() }
            else { throw 'Control cannot be pressed.' }
        }
        'set' {
            if ($node.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pattern)) {
                if ($request.value -notin 'on','off') { throw 'Expected on or off.' }
                if ($pattern.Current.ToggleState.ToString() -eq 'Indeterminate') { throw 'Indeterminate switch.' }
                if ($pattern.Current.ToggleState.ToString() -ne $request.value) { $pattern.Toggle() }
            } elseif ($node.TryGetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern, [ref]$pattern)) {
                Set-FaderbirdSlider $pattern $request.value
            } else {
                $node.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue($request.value)
            }
        }
        'focus' { $node.SetFocus() }
        'scroll' { $node.GetCurrentPattern([System.Windows.Automation.ScrollItemPattern]::Pattern).ScrollIntoView() }
    }
    [Console]::WriteLine('{"dispatched":true}')
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
