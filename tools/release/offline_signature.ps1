# Detached CMS over a canonical, independently recomputed SHA-256 manifest.
[CmdletBinding()]
param([Parameter(Mandatory=$true)][ValidateSet('Sign','Verify')][string]$Mode,
      [Parameter(Mandatory=$true)][string]$Archive,
      [Parameter(Mandatory=$true)][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$ExpectedCert)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
Add-Type -AssemblyName System.Security
$zip = Get-Item -LiteralPath $Archive
if ($zip.Extension -ne '.zip' -or $zip.Name -notmatch '^[a-zA-Z0-9_.-]+$') { throw 'Expected a canonical ZIP filename' }
$manifest = $zip.FullName + '.sha256'
$signature = $manifest + '.p7s'
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip.FullName).Hash.ToLowerInvariant()
$bytes = [Text.Encoding]::ASCII.GetBytes($hash + '  ' + $zip.Name + "`n")
$content = [Security.Cryptography.Pkcs.ContentInfo]::new($bytes)
if ($Mode -eq 'Sign') {
    if ($env:NF_WINDOWS_CERT_STORE_SHA1 -notmatch '^[a-fA-F0-9]{40}$') { throw 'Public certificate selector required' }
    $cert = Get-Item -LiteralPath ('Cert:\CurrentUser\My\' + $env:NF_WINDOWS_CERT_STORE_SHA1)
    $signer = [Security.Cryptography.Pkcs.CmsSigner]::new($cert)
    $signer.DigestAlgorithm = [Security.Cryptography.Oid]::new('2.16.840.1.101.3.4.2.1')
    $signed = [Security.Cryptography.Pkcs.SignedCms]::new($content,$true)
    $signed.ComputeSignature($signer,$true)
    [IO.File]::WriteAllBytes($manifest,$bytes)
    [IO.File]::WriteAllBytes($signature,$signed.Encode())
}
if ([Convert]::ToBase64String([IO.File]::ReadAllBytes($manifest)) -cne [Convert]::ToBase64String($bytes)) { throw 'Manifest does not describe these ZIP bytes' }
$cms = [Security.Cryptography.Pkcs.SignedCms]::new($content,$true)
$cms.Decode([IO.File]::ReadAllBytes($signature))
if ($cms.SignerInfos.Count -ne 1 -or $cms.SignerInfos[0].DigestAlgorithm.Value -ne '2.16.840.1.101.3.4.2.1') { throw 'Expected one SHA256 signature' }
$cms.CheckSignature($false)
$sha=[Security.Cryptography.SHA256]::Create()
try { $actual=[BitConverter]::ToString($sha.ComputeHash($cms.SignerInfos[0].Certificate.RawData)).Replace('-','').ToLowerInvariant() } finally { $sha.Dispose() }
if ($actual -cne $ExpectedCert.ToLowerInvariant()) { throw 'Offline ZIP has the wrong publisher' }
[ordered]@{status='verified'; sha256=$hash; cert_sha256=$actual; mechanism='detached-cms-sha256'} | ConvertTo-Json -Compress
