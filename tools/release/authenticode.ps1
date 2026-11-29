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
if ($fileItem.PSIsContainer -or $fileItem.Extension -ne '.exe') { throw 'Expected a PE executable' }
if ($Mode -eq 'Sign') {
    if ($Microsoft -or $env:NF_WINDOWS_CERT_STORE_SHA1 -notmatch '^[a-fA-F0-9]{40}$') { throw 'Public store selector required' }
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
[ordered]@{ status='verified'; sha256=(Get-FileHash -Algorithm SHA256 -LiteralPath $fileItem.FullName).Hash.ToLowerInvariant(); cert_sha256=$actual; timestamped=$true } | ConvertTo-Json -Compress
