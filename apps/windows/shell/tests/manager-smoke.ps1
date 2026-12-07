#requires -Version 5.1
<#
.SYNOPSIS
Exercise the packaged Windows manager, without an endpoint, login or test bridge.
.DESCRIPTION
Use an unlocked disposable VM, with all non-loopback adapters disconnected, a
fresh local standard user and Evergreen WebView2 already installed. Stage the
reviewed native x64 connector-windows.exe and read its expected SHA-256 from
that build's receipt. Run in 64-bit Windows PowerShell. The script never changes
network interfaces or user accounts. Restore the VM snapshot between runs: the
normal app creates real local state, which this test deliberately does not erase.

The JSON report distinguishes passed, ready (preflight only), blocked (exit 2)
and failed (exit 1). Only passed exercises UI. No server pane, authentication,
network isolation of a connected machine, signing or installer coverage is implied.
.EXAMPLE
.\manager-smoke.ps1 -ExePath C:\stage\connector-windows.exe -ExpectedSha256 $receiptSha256 -DisposableLocalUser -PreflightOnly
.EXAMPLE
.\manager-smoke.ps1 -ExePath C:\stage\connector-windows.exe -ExpectedSha256 $receiptSha256 -DisposableLocalUser
#>
[CmdletBinding()]
param([string]$ExePath, [string]$ExpectedSha256, [switch]$DisposableLocalUser,
      [switch]$PreflightOnly, [ValidateRange(5, 180)][int]$TimeoutSeconds = 45)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$report = [ordered]@{ scenario = 'offline-empty-manager'; status = 'blocked'; phase = 'preflight';
    checks = [ordered]@{}; blockers = @(); binarySha256 = $null; webView2Version = $null;
    started = $false; managerDocument = $false; addOpened = $false; addCancelled = $false;
    closedByWindowPattern = $false; residentWithoutWindow = $false; restoredBySecondLaunch = $false;
    explicitExit = $false; processExitCode = $null; forcedCleanup = $false }
$child = $null
$second = $null
$file = $null
$exitCode = 2

function Record-Check([string]$Name, [bool]$Ok) {
    $report.checks[$Name] = $Ok
    if (-not $Ok) { $report.blockers += $Name }
}
function Test-Disconnected {
    @([Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces() | Where-Object {
        $_.NetworkInterfaceType -ne 'Loopback' -and $_.OperationalStatus -eq 'Up'
    }).Count -eq 0
}
function Test-NativeImage([IO.Stream]$Stream) {
    $r = [IO.BinaryReader]::new($Stream, [Text.Encoding]::ASCII, $true)
    try {
        if ($Stream.Length -lt 256 -or $r.ReadUInt16() -ne 0x5A4D) { return $false }
        $Stream.Position = 0x3c
        $pe = [long]$r.ReadUInt32()
        if ($pe -lt 64 -or $pe + 24 + 232 -gt $Stream.Length) { return $false }
        $Stream.Position = $pe
        if ($r.ReadUInt32() -ne 0x4550 -or $r.ReadUInt16() -ne 0x8664) { return $false }
        $Stream.Position = $pe + 20
        if ($r.ReadUInt16() -lt 232 -or ($r.ReadUInt16() -band 0x2000)) { return $false }
        $optional = $pe + 24
        if ($r.ReadUInt16() -ne 0x20b) { return $false }
        $Stream.Position = $optional + 108
        if ($r.ReadUInt32() -le 14) { return $true }
        $Stream.Position = $optional + 112 + 14 * 8
        return ($r.ReadUInt32() -eq 0 -and $r.ReadUInt32() -eq 0)  # no CLR header
    } finally { $r.Dispose() }
}
function Get-LocalBinary([string]$InputPath) {
    if (-not $InputPath) { return }
    $path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InputPath)
    if ($path -notmatch '^[A-Za-z]:\\' -or [IO.Path]::GetFileName($path) -cne 'connector-windows.exe') { return }
    $root = [IO.Path]::GetPathRoot($path)
    if ([IO.DriveInfo]::new($root).DriveType -ne 'Fixed') { return }
    $at = $root
    foreach ($segment in $path.Substring($root.Length).Split('\')) {
        $at = [IO.Path]::Combine($at, $segment)
        if (-not [IO.File]::Exists($at) -and -not [IO.Directory]::Exists($at)) { return }
        if ([IO.File]::GetAttributes($at) -band [IO.FileAttributes]::ReparsePoint) { return }
    }
    return $path
}
function Wait-ForUi([scriptblock]$Observe) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
        if ($child.HasExited) { throw 'hostExited' }
        if (-not (Test-Disconnected)) { throw 'networkChanged' }
        try { $value = & $Observe; if ($value) { return $value } }
        catch [System.Windows.Automation.ElementNotAvailableException] { }
        Start-Sleep -Milliseconds 200
    }
    throw 'uiTimeout'
}
function Get-ManagerWindow {
    $child.Refresh()
    $handle = $child.MainWindowHandle
    if ($handle -eq [IntPtr]::Zero) { return }
    $elm = [System.Windows.Automation.AutomationElement]::FromHandle($handle)
    if ($elm.Current.ProcessId -eq $child.Id -and $elm.Current.ControlType -eq [System.Windows.Automation.ControlType]::Window -and
        $elm.Current.Name -ceq 'NarraFork Connector' -and -not $elm.Current.IsOffscreen) { return $elm }
}
function Find-Button($Document, [string]$Id) {
    $names = if ($Id -ceq 'add-server') { 'Add server', [regex]::Unescape('\u6dfb\u52a0\u670d\u52a1\u5668') }
             elseif ($Id -ceq 'dialog-cancel') { 'Cancel', [regex]::Unescape('\u53d6\u6d88') }
             elseif ($Id -ceq 'formal-save-marker') { 'Save server', [regex]::Unescape('\u4fdd\u5b58\u670d\u52a1\u5668') } else { throw 'unknownControl' }
    $type = [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
    $byId = [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $Id)
    $english = [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::NameProperty, $names[0])
    $chinese = [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::NameProperty, $names[1])
    $which = [System.Windows.Automation.OrCondition]::new($byId, [System.Windows.Automation.OrCondition]::new($english, $chinese))
    if ($Id -ceq 'formal-save-marker') { $which = [System.Windows.Automation.OrCondition]::new($english, $chinese) }
    $test = [System.Windows.Automation.AndCondition]::new($type, $which)
    $matches = @($Document.FindAll([System.Windows.Automation.TreeScope]::Descendants, $test) | Where-Object {
        -not $_.Current.IsOffscreen -and $_.Current.IsEnabled
    })
    if ($matches.Count -gt 1) { throw 'ambiguousControl' }
    if ($matches.Count -eq 1) { return $matches[0] }
}
function Invoke-Button($Button) {
    $Button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
}

function Get-CloseCommand([int]$Id) {
    # Only the native command links belonging to the process we launched, never a browser/foreign modal.
    $a = [System.Windows.Automation.AutomationElement]
    $scope = [System.Windows.Automation.TreeScope]
    $pidTest = [System.Windows.Automation.PropertyCondition]::new($a::ProcessIdProperty, [int]$child.Id)
    $dialog = [System.Windows.Automation.PropertyCondition]::new($a::ClassNameProperty, "#32770")
    $byId = [System.Windows.Automation.PropertyCondition]::new($a::AutomationIdProperty, [string]$Id)
    $type = [System.Windows.Automation.PropertyCondition]::new($a::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
    $button = [System.Windows.Automation.AndCondition]::new($byId, $type)
    foreach ($top in $a::RootElement.FindAll($scope::Children, $pidTest)) {
        $native = if ($top.Current.ClassName -ceq "#32770") { $top } else { $top.FindFirst($scope::Descendants, $dialog) }
        if ($null -eq $native -or $native.Current.ProcessId -ne $child.Id) { continue }
        $result = $native.FindFirst($scope::Descendants, $button)
        if ($null -ne $result -and $result.Current.ProcessId -eq $child.Id -and -not $result.Current.IsOffscreen -and $result.Current.IsEnabled) { return $result }
    }
}

try {
    Record-Check 'x64WindowsPowerShell' ($env:OS -eq 'Windows_NT' -and $PSVersionTable.PSEdition -eq 'Desktop' -and [Environment]::Is64BitProcess)
    $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
    Record-Check 'interactiveDesktop' ([Environment]::UserInteractive -and $session -gt 0)
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        $groups = @(& "$env:SystemRoot\System32\whoami.exe" /groups /FO CSV /NH | ConvertFrom-Csv -Header Label,Kind,Sid,Flags)
        $sids = @($groups | ForEach-Object { $_.Sid })
        # Include deny-only administrator membership, not just an elevated token.
        Record-Check 'standardLocalUser' ($LASTEXITCODE -eq 0 -and $identity.Name.StartsWith("$env:COMPUTERNAME\", [StringComparison]::OrdinalIgnoreCase) -and
            -not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -and $sids -notcontains 'S-1-5-32-544' -and $sids -contains 'S-1-16-8192')
    } finally { $identity.Dispose() }
    Record-Check 'disposableUserConfirmed' $DisposableLocalUser.IsPresent
    Record-Check 'disconnectedNonLoopbackAdapters' (Test-Disconnected)
    $overrides = @(Get-ChildItem Env: | Where-Object { $_.Name -like 'WEBVIEW2_*' }).Count -gt 0
    foreach ($hive in 'CurrentUser', 'LocalMachine') {
        foreach ($view in 'Registry32', 'Registry64') {
            $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]$hive, [Microsoft.Win32.RegistryView]$view)
            try {
                $policy = $base.OpenSubKey('SOFTWARE\Policies\Microsoft\Edge\WebView2')
                if ($null -ne $policy) {
                    try { $overrides = $overrides -or ($policy.SubKeyCount -gt 0 -or $policy.ValueCount -gt 0) }
                    finally { $policy.Dispose() }
                }
            } finally { $base.Dispose() }
        }
    }
    Record-Check 'noWebViewOverrides' (-not $overrides)
    $client = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    foreach ($key in "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$client", "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$client") {
        $entry = Get-ItemProperty -LiteralPath $key -Name pv -ErrorAction SilentlyContinue
        if ($entry -and $entry.pv -match '^\d+\.\d+\.\d+\.\d+$' -and [version]$entry.pv -gt [version]'0.0.0.0') { $report.webView2Version = $entry.pv; break }
    }
    Record-Check 'evergreenRuntime' ([bool]$report.webView2Version)
    $existing = @(Get-Process -Name 'connector-windows' -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session })
    Record-Check 'noRunningHostInSession' ($existing.Count -eq 0)
    $fresh = $true
    foreach ($folder in 'LocalApplicationData', 'ApplicationData') {
        $root = [Environment]::GetFolderPath([Environment+SpecialFolder]$folder)
        if ($root -notmatch '^[A-Za-z]:\\' -or (Test-Path -LiteralPath (Join-Path $root 'app.narrafork.connector'))) { $fresh = $false }
    }
    Record-Check 'freshAppData' $fresh
    $path = Get-LocalBinary $ExePath
    Record-Check 'formalLocalExe' ([bool]$path)
    Record-Check 'expectedSha256Provided' ([bool]($ExpectedSha256 -match '^[A-Fa-f0-9]{64}$'))
    if ($path) {
        # Keep this read-only share open through launch: no writes or replacements.
        $file = [IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        Record-Check 'nativeAmd64NotClr' (Test-NativeImage $file)
        $file.Position = 0
        $sha = [Security.Cryptography.SHA256]::Create()
        try { $report.binarySha256 = [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '').ToLowerInvariant() }
        finally { $sha.Dispose() }
        Record-Check 'sha256MatchesReceipt' ($report.binarySha256 -ieq $ExpectedSha256)
    }
    Add-Type -AssemblyName UIAutomationTypes, UIAutomationClient, WindowsBase
    Record-Check 'uiaClientAvailable' $true
    if ($report.blockers.Count -eq 0 -and $PreflightOnly) { $report.status = 'ready'; $exitCode = 0 }
    elseif ($report.blockers.Count -eq 0) {
        $report.status = 'failed'; $exitCode = 1; $report.phase = 'start'
        if (-not (Test-Disconnected)) { throw 'networkChanged' }
        $start = [Diagnostics.ProcessStartInfo]::new($path)
        $start.UseShellExecute = $false; $start.WorkingDirectory = [IO.Path]::GetDirectoryName($path)
        $start.CreateNoWindow = $true; $start.RedirectStandardOutput = $true; $start.RedirectStandardError = $true
        $child = [Diagnostics.Process]::Start($start); $report.started = $true
        $child.BeginOutputReadLine(); $child.BeginErrorReadLine()
        $report.phase = 'managerWindow'
        $window = Wait-ForUi { Get-ManagerWindow }
        $report.phase = 'managerDocument'
        $docType = [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::Document)
        $doc = Wait-ForUi { $window.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $docType) }
        $report.managerDocument = $true
        $report.phase = 'addButton'
        $add = Wait-ForUi { Find-Button $doc 'add-server' }
        if (Find-Button $doc 'dialog-cancel') { throw 'unexpectedDialog' }
        $report.phase = 'openAddWithoutSubmitting'
        Invoke-Button $add
        $cancel = Wait-ForUi { Find-Button $doc 'dialog-cancel' }
        # The static browser preview exposes a different action (Check address format).
        [void](Wait-ForUi { Find-Button $doc 'formal-save-marker' })
        $report.addOpened = $true
        Invoke-Button $cancel
        $report.phase = 'cancelAdd'
        [void](Wait-ForUi { if (-not (Find-Button $doc 'dialog-cancel')) { Find-Button $doc 'add-server' } })
        $report.addCancelled = $true
        $report.phase = 'closeManager'
        $window = Wait-ForUi { Get-ManagerWindow }
        $window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Close()
        $report.closedByWindowPattern = $true
        $report.phase = "chooseBackground"
        Invoke-Button (Wait-ForUi { Get-CloseCommand 100 })
        [void](Wait-ForUi { $child.Refresh(); $child.MainWindowHandle -eq [IntPtr]::Zero })
        $report.residentWithoutWindow = $true
        $report.phase = "restorePrimaryFromSecondLaunch"
        $second = [Diagnostics.Process]::Start($start)
        $second.BeginOutputReadLine(); $second.BeginErrorReadLine()
        if (-not $second.WaitForExit($TimeoutSeconds * 1000) -or $second.ExitCode -ne 0) { throw "secondLaunchFailed" }
        $window = Wait-ForUi { Get-ManagerWindow } # checks the ORIGINAL PID
        $report.restoredBySecondLaunch = $true
        $report.phase = "explicitExit"
        $window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Close()
        Invoke-Button (Wait-ForUi { Get-CloseCommand 101 })
        $report.explicitExit = $true
        if (-not $child.WaitForExit($TimeoutSeconds * 1000)) { throw 'exitTimeout' }
        $report.processExitCode = $child.ExitCode
        if ($child.ExitCode -ne 0 -or -not (Test-Disconnected)) { throw 'uncleanExit' }
        $report.status = 'passed'; $report.phase = 'complete'; $exitCode = 0
    }
} catch {
    # Do not dump exception messages, renderer text, account names or local paths.
    $report['exceptionType'] = $_.Exception.GetType().Name
    if ($report.phase -eq 'preflight') { $report.blockers += 'preflightError' }
} finally {
    if ($null -ne $second) {
        try { if (-not $second.HasExited) { $second.Kill(); $report.forcedCleanup = $true; [void]$second.WaitForExit(3000) } }
        finally { $second.Dispose() }
    }
    if ($null -ne $child) {
        try {
            if (-not $child.HasExited) {
                [void]$child.CloseMainWindow()
                if (-not $child.WaitForExit(3000)) { $child.Kill(); $report.forcedCleanup = $true; [void]$child.WaitForExit(3000) }
            }
            if ($child.HasExited) { $report.processExitCode = $child.ExitCode }
        } finally { $child.Dispose() }
    }
    if ($null -ne $file) { $file.Dispose() }
}
$report | ConvertTo-Json -Depth 4
exit $exitCode
