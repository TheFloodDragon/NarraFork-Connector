# Only a pre-provisioned non-exportable signing identity may be used. No PFX input.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateSet('Sign','Verify')][string]$Mode,
    [Parameter(Mandatory=$true)][string]$File,
    [string]$ExpectedCert = $env:NF_EXPECTED_CERT_SHA256,
    [switch]$Microsoft
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($ExpectedCert -notmatch '^[a-fA-F0-9]{64}$') { throw 'Expected public certificate SHA-256 required' }
if (-not [IO.Path]::IsPathRooted($env:NF_VERIFIED_SIGNTOOL)) { throw 'Pinned Windows SDK SignTool required' }
$tool = (Get-Item -LiteralPath $env:NF_VERIFIED_SIGNTOOL).FullName
$fileItem = Get-Item -LiteralPath $File
if ($fileItem.PSIsContainer) { throw 'Expected a PE file' }
if ($fileItem.Name -eq 'WebView2Loader.dll' -and ($Mode -ne 'Verify' -or -not $Microsoft)) { throw 'Never re-sign the Microsoft loader' }
if ($Mode -eq 'Sign' -and $Microsoft) { throw 'Only verify independently signed Microsoft inputs' }
$presigned = $false
if ($Mode -eq 'Sign' -and $env:NF_PRESIGNED_NSIS_MAP) {
    $map = Get-Content -Raw -LiteralPath $env:NF_PRESIGNED_NSIS_MAP | ConvertFrom-Json
    $raw = (Get-FileHash -Algorithm SHA256 -LiteralPath $fileItem.FullName).Hash.ToLowerInvariant()
    $selected = @($map.members | Where-Object { $_.unsigned_sha256 -ceq $raw })
    if ($selected.Count -gt 1) { throw 'Ambiguous unsigned NSIS member' }
    if ($selected.Count -eq 1) {
        $row = $selected[0]
        if ($row.leaf -ne 'uninstall.exe' -and $fileItem.Name -ine $row.leaf) { throw 'Wrong NSIS signing input name' }
        $approved = Get-Item -LiteralPath $row.source
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $approved.FullName).Hash -ine $row.sha256) { throw 'Approved signed NSIS member changed' }
        [IO.File]::Copy($approved.FullName,$fileItem.FullName,$true)
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $fileItem.FullName).Hash -ine $row.sha256) { throw 'NSIS signing copy changed' }
        # Some compilers finalize a temporary path without a PE extension. Verify
        # the byte-identical immutable .exe/.dll rather than guessing the temp suffix.
        $fileItem = $approved
        $presigned = $true
    }
}
if ($fileItem.Extension -notin '.exe','.dll') { throw 'Expected an approved PE executable or DLL' }
if ($Mode -eq 'Sign' -and -not $presigned) {
    if ($env:NF_WINDOWS_CERT_STORE_SHA1 -notmatch '^[a-fA-F0-9]{40}$') { throw 'Public store selector required' }
    $tsa = [uri]$env:NF_WINDOWS_TIMESTAMP_URL
    if (-not $tsa.IsAbsoluteUri -or $tsa.Scheme -ne 'https' -or $tsa.UserInfo -or $tsa.Fragment) { throw 'Approved HTTPS timestamp service required' }
    & $tool sign /fd SHA256 /sha1 $env:NF_WINDOWS_CERT_STORE_SHA1 /tr $tsa.AbsoluteUri /td SHA256 $fileItem.FullName | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Signing or RFC3161 timestamp failed' }
}
# /tw warns if no timestamp; SignTool returns 2 for warnings. Accept only zero.
& $tool verify /pa /all /tw $fileItem.FullName | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'SignTool verification failed or emitted a warning' }
$sig = Get-AuthenticodeSignature -LiteralPath $fileItem.FullName
if ($sig.Status -ne 'Valid' -or $null -eq $sig.SignerCertificate -or $null -eq $sig.TimeStamperCertificate) { throw 'No valid trusted timestamped signature' }
$sha = [Security.Cryptography.SHA256]::Create()
try { $actual = [BitConverter]::ToString($sha.ComputeHash($sig.SignerCertificate.RawData)).Replace('-','').ToLowerInvariant() } finally { $sha.Dispose() }
if ($actual -cne $ExpectedCert.ToLowerInvariant()) { throw 'Unexpected signing certificate' }
if ($Microsoft -and $sig.SignerCertificate.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName,$false) -ne 'Microsoft Corporation') { throw 'Runtime was not signed by Microsoft Corporation' }
# The pinned bundler restores the unsigned binary after each bundle. Retain the
# independently verified, pre-embedding bytes, never an app extracted from a kit.
if ($Mode -eq 'Sign' -and $fileItem.Name -eq 'connector-windows.exe' -and $env:NF_SIGNED_APP_REFERENCE) {
    [IO.File]::Copy($fileItem.FullName, $env:NF_SIGNED_APP_REFERENCE, $false)
}
[ordered]@{ status='verified'; sha256=(Get-FileHash -Algorithm SHA256 -LiteralPath $fileItem.FullName).Hash.ToLowerInvariant(); cert_sha256=$actual; timestamped=$true } | ConvertTo-Json -Compress
