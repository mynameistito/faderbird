# Local Windows accessibility client. No MCP connection or foreground keystrokes.
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
try {
    $request = ([Console]::ReadLine() | ConvertFrom-Json).args
    Add-Type -AssemblyName UIAutomationClient
    # The tray and console can own other windows, including the handle
    # reported by Process.MainWindowHandle. Match the desktop by title and PID.
    $desktop = [System.Windows.Automation.AutomationElement]::RootElement
    $named = [System.Windows.Automation.PropertyCondition]::new(
        [System.Windows.Automation.AutomationElement]::NameProperty, 'VoxArc')
    $owners = @(Get-Process -Name VoxArc -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id)
    $windows = @($desktop.FindAll([System.Windows.Automation.TreeScope]::Children, $named) |
        Where-Object { $_.Current.ProcessId -in $owners })
    if ($windows.Count -ne 1) { throw 'Open one VoxArc desktop window first.' }
    $root = $windows[0]
    $nodes = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants,
        [System.Windows.Automation.Condition]::TrueCondition)
    if ($request[0] -eq 'list') {
        $rows = foreach ($node in $nodes) {
            $info = $node.Current
            if ($info.IsPassword) { continue }
            $patterns = @($node.GetSupportedPatterns() | ForEach-Object { $_.ProgrammaticName.Replace('PatternIdentifiers.Pattern', '') })
            if (!$info.AutomationId -and !$info.Name -and !$patterns.Count) { continue }
            $selector = if ($info.AutomationId) { $info.AutomationId } else { 'node:' + ($node.GetRuntimeId() -join '.') }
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
    $key = $request[1]
    if (!$key) { throw 'Missing control ID.' }
    $targets = @($nodes | Where-Object {
        if ($key.StartsWith('name:')) { $_.Current.Name -ceq $key.Substring(5) }
        elseif ($key.StartsWith('node:')) { ($_.GetRuntimeId() -join '.') -ceq $key.Substring(5) }
        else { $_.Current.AutomationId -ceq $key }
    })
    if ($targets.Count -ne 1) { throw 'Expected one matching control. Run voxarc ui list.' }
    $node = $targets[0]
    if (!$node.Current.IsEnabled -or $node.Current.IsPassword) { throw 'Control unavailable.' }
    $pattern = $null
    switch ($request[0]) {
        'press' {
            if ($node.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$pattern)) { $pattern.Invoke() }
            elseif ($node.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pattern)) { $pattern.Toggle() }
            elseif ($node.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern)) { $pattern.Select() }
            else { throw 'Control cannot be pressed.' }
        }
        'set' {
            if ($node.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pattern)) {
                if ($request[2] -notin 'on','off') { throw 'Expected on or off.' }
                if ($pattern.Current.ToggleState.ToString() -eq 'Indeterminate') { throw 'Indeterminate switch.' }
                if ($pattern.Current.ToggleState.ToString() -ne $request[2]) { $pattern.Toggle() }
            } elseif ($node.TryGetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern, [ref]$pattern)) {
                $value = [double]::Parse($request[2], [Globalization.CultureInfo]::InvariantCulture)
                if ([double]::IsNaN($value) -or $value -lt $pattern.Current.Minimum -or $value -gt $pattern.Current.Maximum) { throw 'Value outside slider range.' }
                $pattern.SetValue($value)
            } else {
                $node.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue($request[2])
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
