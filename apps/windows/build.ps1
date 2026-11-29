#requires -Version 5.1
<#
.SYNOPSIS
Build both Windows x64 M0 development portable packages. No global SDK install.
.EXAMPLE
.\build.ps1 -Offline -VerifySdkOnly
.EXAMPLE
.\build.ps1 -Offline
#>
[CmdletBinding()]
param([switch]$Offline, [switch]$VerifySdkOnly)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSEdition -ne 'Desktop') { throw 'Use Windows PowerShell 5.1 (powershell.exe).' }
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem

$lock = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'sdk.lock.json') -Raw -Encoding UTF8 | ConvertFrom-Json
if ($lock.id -cne 'Microsoft.Web.WebView2' -or $lock.version -notmatch '^\d+(\.\d+){3}$') { throw 'Unexpected SDK lock identity.' }
$id = $lock.id.ToLowerInvariant()
$packageName = "$id.$($lock.version).nupkg"
$officialUrl = "https://api.nuget.org/v3-flatcontainer/$id/$($lock.version)/$packageName"
if ($lock.source -cne $officialUrl) { throw 'SDK source is not the canonical NuGet package URL.' }
$cacheDir = Join-Path $PSScriptRoot '.cache'
$packagePath = Join-Path $cacheDir $packageName
$output = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\artifacts\windows'))
$sdkEntries = @(
    'lib/net462/Microsoft.Web.WebView2.Core.dll',
    'lib/net462/Microsoft.Web.WebView2.WinForms.dll',
    'runtimes/win-x64/native/WebView2Loader.dll',
    'LICENSE.txt', 'NOTICE.txt'
)
$exeName = 'NarraFork.M0.exe'
$payloadNames = @($exeName) + @($sdkEntries | ForEach-Object { [IO.Path]::GetFileName($_) })

function Open-VerifiedSdk([string]$Path) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        if ($stream.Length -ne $lock.bytes) { throw "SDK length mismatch: $Path" }
        $hash = [Security.Cryptography.SHA512]::Create()
        try { $actual = [Convert]::ToBase64String($hash.ComputeHash($stream)) } finally { $hash.Dispose() }
        if ($actual -cne $lock.sha512Base64) { throw "SDK SHA-512 mismatch: $Path" }
        $stream.Position = 0
        # The archive owns the same read-locked stream that was verified, not a reopened file.
        return [IO.Compression.ZipArchive]::new($stream, [IO.Compression.ZipArchiveMode]::Read)
    } catch { $stream.Dispose(); throw }
}

function Get-LockedSdk {
    if ([IO.File]::Exists($packagePath)) { return (Open-VerifiedSdk $packagePath) }
    if ($Offline) { throw "Offline: verified package required in $packagePath" }
    [void][IO.Directory]::CreateDirectory($cacheDir)
    $tmp = Join-Path $cacheDir ('.download-' + [Guid]::NewGuid().ToString('N') + '.nupkg')
    $oldTls = [Net.ServicePointManager]::SecurityProtocol
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $req = [Net.HttpWebRequest]::Create($officialUrl)
        $req.AllowAutoRedirect = $false
        $response = $req.GetResponse()
        try {
            if ([int]$response.StatusCode -ne 200) { throw "NuGet returned HTTP $([int]$response.StatusCode)." }
            $src = $response.GetResponseStream()
            $dst = [IO.File]::Open($tmp, [IO.FileMode]::CreateNew)
            try {
                $buf = [byte[]]::new(81920)
                while (($n = $src.Read($buf, 0, $buf.Length)) -gt 0) {
                    if ($dst.Length + $n -gt $lock.bytes) { throw 'SDK download exceeds the locked size.' }
                    $dst.Write($buf, 0, $n)
                }
            } finally { $dst.Dispose() }
        } finally { $response.Dispose() }
        (Open-VerifiedSdk $tmp).Dispose()
        try { [IO.File]::Move($tmp, $packagePath) }
        catch [IO.IOException] { if (-not [IO.File]::Exists($packagePath)) { throw } }
    } finally {
        [Net.ServicePointManager]::SecurityProtocol = $oldTls
        if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) }
    }
    return (Open-VerifiedSdk $packagePath)
}

function Get-FileMeasurement([string]$Path) {
    $file = Get-Item -LiteralPath $Path
    return [ordered]@{ path = $file.Name; bytes = $file.Length; sha256 = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }
}

function Get-PeInfo([string]$Path) {
    $s = [IO.File]::OpenRead($Path)
    try {
        $r = [IO.BinaryReader]::new($s)
        if ($r.ReadUInt16() -ne 0x5A4D) { throw "Not a DOS/PE image: $Path" }
        $s.Position = 0x3C; $pe = $r.ReadInt32(); $s.Position = $pe
        if ($r.ReadUInt32() -ne 0x4550) { throw "Not a PE image: $Path" }
        $machine = $r.ReadUInt16()
        $optional = $pe + 24; $s.Position = $optional
        switch ($r.ReadUInt16()) { 0x10B { $dirs = 96 }; 0x20B { $dirs = 112 }; default { throw "Unknown PE header: $Path" } }
        $s.Position = $optional + 68; $subsystem = $r.ReadUInt16()
        $s.Position = $optional + $dirs - 4
        $certificateBytes = 0
        if ($r.ReadUInt32() -gt 4) {
            # IMAGE_DIRECTORY_ENTRY_SECURITY (4) stores a file offset and a size, not an RVA.
            $s.Position = $optional + $dirs + (4 * 8) + 4
            $certificateBytes = $r.ReadUInt32()
        }
        return [ordered]@{ machine = ('0x{0:X4}' -f $machine); subsystem = $subsystem; embeddedCertificateTableBytes = $certificateBytes }
    } finally { $s.Dispose() }
}

function New-PayloadZip([string]$Dir, [string]$Path) {
    $z = [IO.Compression.ZipFile]::Open($Path, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in $payloadNames) {
            $entry = $z.CreateEntry($name, [IO.Compression.CompressionLevel]::Optimal)
            $entry.LastWriteTime = [DateTimeOffset]::new(2000, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
            $dst = $entry.Open()
            try {
                $src = [IO.File]::OpenRead((Join-Path $Dir $name))
                try { $src.CopyTo($dst) } finally { $src.Dispose() }
            } finally { $dst.Dispose() }
        }
    } finally { $z.Dispose() }
}

function Build-Variant([string]$Variant) {
    $name = "x64-$Variant"
    $dir = Join-Path $stage $name
    [void][IO.Directory]::CreateDirectory($dir)
    foreach ($member in $sdkEntries) {
        $dest = Join-Path $dir ([IO.Path]::GetFileName($member))
        [IO.Compression.ZipFileExtensions]::ExtractToFile($sdk.GetEntry($member), $dest)
    }
    $exe = Join-Path $dir $exeName
    $options = @('/nologo', '/noconfig', '/target:winexe', '/platform:x64', '/optimize+', '/debug-', '/codepage:65001', "/out:$exe")
    $options += @($frameworkAssemblies | ForEach-Object { "/reference:$_.dll" })
    foreach ($dll in 'Microsoft.Web.WebView2.Core.dll', 'Microsoft.Web.WebView2.WinForms.dll') {
        $options += '/reference:' + (Join-Path $dir $dll)
    }
    if ($Variant -eq 'probe') { $options += '/resource:Fixture.html,m0.html', '/resource:Fixture.js,m0.js', 'Host.cs', 'Probe.cs' }
    else { $options += '/define:EMPTY', 'Host.cs', 'Empty.cs' }
    Push-Location -LiteralPath $PSScriptRoot
    try { & $compiler @options | Out-Host; if ($LASTEXITCODE -ne 0) { throw "csc $Variant failed (exit $LASTEXITCODE)." } }
    finally { Pop-Location }

    $rawBytes = [long]0
    $files = @(foreach ($fileName in $payloadNames) {
        $path = Join-Path $dir $fileName
        $item = Get-FileMeasurement $path
        $rawBytes += $item.bytes
        if ($fileName -match '\.(exe|dll)$') {
            $item.pe = Get-PeInfo $path
            if ($fileName -in @($exeName, 'WebView2Loader.dll') -and $item.pe.machine -ne '0x8664') { throw "Not x64: $fileName" }
            if ($fileName -eq $exeName -and ($item.pe.subsystem -ne 2 -or $item.pe.embeddedCertificateTableBytes -ne 0)) { throw 'Expected an unsigned GUI executable.' }
        }
        $item
    })
    $zipPath = Join-Path $stage ($name + '.zip')
    New-PayloadZip $dir $zipPath
    return [ordered]@{
        variant = $Variant; directory = $name; architecture = 'x64'; executable = $exeName; executableSignature = 'unsigned'
        files = $files; rawBytes = $rawBytes; zip = Get-FileMeasurement $zipPath
        installedBytes = $null; firstRunAdditionalDownloadBytes = $null
    }
}

$sdk = Get-LockedSdk
try {
    foreach ($member in $sdkEntries) {
        $entry = $sdk.GetEntry($member)
        if ($null -eq $entry -or $entry.Length -le 0) { throw "Missing SDK redistributable: $member" }
    }
    Write-Host ("Verified {0} {1} ({2} bytes, SHA-512), all five redistributables present." -f $lock.id, $lock.version, $lock.bytes)
    if ($VerifySdkOnly) { return }

    $compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    $release = (Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full').Release
    if ($release -lt 528040 -or -not [IO.File]::Exists($compiler)) { throw 'Building requires x64 .NET Framework 4.8 or later and its inbox csc.exe.' }
    $frameworkAssemblies = @('System', 'System.Core', 'System.Windows.Forms', 'System.Drawing', 'System.Web.Extensions')
    $stage = Join-Path $output ('.m0-build-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($stage)
    $keepStage = $false
    try {
        $packages = @((Build-Variant 'probe'), (Build-Variant 'empty'))
        $report = [ordered]@{
            schemaVersion = 1; platform = 'Windows'; architecture = 'x64'; implementation = 'C# WinForms + WebView2; direct csc verification host, not Tauri'
            distribution = 'Unsigned development portable ZIP, not NSIS, a signed standard package, or a full offline kit.'
            toolchain = [ordered]@{
                compiler = '%WINDIR%\Microsoft.NET\Framework64\v4.0.30319\csc.exe'
                compilerFileVersion = (Get-Item -LiteralPath $compiler).VersionInfo.FileVersion; installedFrameworkRelease = $release
                bitReproducible = $false; note = 'The legacy csc is not bit-deterministic. Rebuilds can change the EXE and ZIP hashes.'
            }
            sdk = $lock
            runtimeDependencies = [ordered]@{
                framework = '.NET Framework 4.8 or later with Windows Forms'; frameworkAssemblies = $frameworkAssemblies
                webView = 'A compatible installed x64 Microsoft Edge WebView2 Runtime (Evergreen) is required.'
                bundled = 'net462 SDK managed wrappers and native win-x64 loader only'; browserEngineIncluded = $false
                bootstrapperIncluded = $false; standaloneRuntimeInstallerIncluded = $false
            }
            measurement = 'Exact bytes and SHA-256 of the loose files and of each portable ZIP. Null = not measured, not zero.'
            signing = 'Both application executables have no embedded PE certificate table. Vendor certificate-table sizes are recorded without trust or catalog verification.'
            packages = $packages
            probeMinusEmptyBytes = [ordered]@{ raw = ($packages[0].rawBytes - $packages[1].rawBytes); zip = ($packages[0].zip.bytes - $packages[1].zip.bytes) }
        }
        [IO.File]::WriteAllText((Join-Path $stage 'package-report.json'), (($report | ConvertTo-Json -Depth 9) + "`n"), [Text.UTF8Encoding]::new($false))

        # Replace only our known outputs, after both builds and the report succeed. Never discard local run data.
        $outputs = @('x64-probe', 'x64-empty', 'x64-probe.zip', 'x64-empty.zip', 'package-report.json')
        $backup = Join-Path $stage '.previous'
        [void][IO.Directory]::CreateDirectory($backup)
        foreach ($name in $outputs) {
            $dest = Join-Path $output $name
            if (-not (Test-Path -LiteralPath $dest)) { continue }
            $existing = Get-Item -Force -LiteralPath $dest
            $wantDir = $name -in @('x64-probe', 'x64-empty')
            if ($existing.PSIsContainer -ne $wantDir -or ($existing.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unexpected output type: $dest" }
            if ($wantDir) {
                foreach ($child in (Get-ChildItem -Force -LiteralPath $dest)) {
                    if ($child.PSIsContainer -or $child.Name -notin $payloadNames -or ($child.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Move non-build file aside before rebuilding: $($child.FullName)" }
                }
            }
        }
        $saved = @(); $published = @()
        try {
            foreach ($name in $outputs) {
                $dest = Join-Path $output $name
                if (Test-Path -LiteralPath $dest) { Move-Item -LiteralPath $dest -Destination (Join-Path $backup $name); $saved += $name }
            }
            foreach ($name in $outputs) {
                Move-Item -LiteralPath (Join-Path $stage $name) -Destination (Join-Path $output $name)
                $published += $name
            }
        } catch {
            $failure = $_; $keepStage = $true
            foreach ($name in $published) { Move-Item -LiteralPath (Join-Path $output $name) -Destination (Join-Path $stage $name) }
            foreach ($name in $saved) { Move-Item -LiteralPath (Join-Path $backup $name) -Destination (Join-Path $output $name) }
            $keepStage = $false; throw $failure
        }
        Write-Host "Built both unsigned x64 portable packages. Report: $output\package-report.json"
    } finally {
        if ($keepStage) { Write-Warning "Publication rollback was interrupted. Previous outputs are preserved in $stage\.previous" }
        else { Remove-Item -LiteralPath $stage -Force -Recurse }
    }
} finally { $sdk.Dispose() }
