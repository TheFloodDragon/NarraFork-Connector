# Verification only; inputs are the built HAP and public signature metadata.
$ExpectedBundle = 'org.narrafork.connector'
function Get-HexHash([byte[]]$bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash($bytes))).Replace('-','').ToLowerInvariant() } finally { $sha.Dispose() }
}
function Assert-HapContents([string]$Path, [string]$Notice) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($Path)
    try {
        $names = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        foreach ($entry in $zip.Entries) {
            $n = $entry.FullName
            if (-not $names.Add($n) -or $n -match '(^/|\\|(^|/)\.\.?(/|$))') { throw '[content] Duplicate/ambiguous package entry.' }
            if ($n -match '(?i)(^|/)(probe|persistent[_-]?probe|m0probe|m0-probe)(/|\.|$)|\.(p12|pfx|jks|pem|key|p7b)$') { throw '[content] Unexpected probe or key-material filename in HAP.' }
            if ($n -match '^libs/([^/]+)/' -and $Matches[1] -cne 'arm64-v8a') { throw '[content] Found another native ABI in arm64 release.' }
        }
        $lib = $zip.GetEntry('libs/arm64-v8a/libnf_host.so')
        if (-not $lib -or $lib.Length -lt 64) { throw '[content] Missing libnf_host.so.' }
        $reader = [IO.BinaryReader]::new($lib.Open()); try { $elf = $reader.ReadBytes(64) } finally { $reader.Dispose() }
        if ($elf.Length -ne 64 -or [BitConverter]::ToString($elf,0,6) -ne '7F-45-4C-46-02-01' -or [BitConverter]::ToUInt16($elf,16) -ne 3 -or [BitConverter]::ToUInt16($elf,18) -ne 183) { throw '[content] Host is not a little-endian ELF64 AArch64 shared object.' }
        $notices = $zip.GetEntry('resources/rawfile/THIRD-PARTY-NOTICES.txt')
        if (-not $notices -or $notices.Length -eq 0) { throw '[content] Missing packaged third-party notices.' }
        $stream = $notices.Open(); $sha = [Security.Cryptography.SHA256]::Create()
        try { $actual = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-','') } finally { $sha.Dispose(); $stream.Dispose() }
        if ($actual -ne (Get-FileHash -Algorithm SHA256 -LiteralPath $Notice).Hash) { throw '[content] Packaged notices do not match the reviewed build input.' }
        $manifest = $zip.GetEntry('module.json')
        if (-not $manifest -or $manifest.Length -gt 1048576) { throw '[content] Missing or oversized compiled module.json.' }
        $reader = [IO.StreamReader]::new($manifest.Open()); try { $m = $reader.ReadToEnd() | ConvertFrom-Json } finally { $reader.Dispose() }
        if ($m.app.bundleName -cne $ExpectedBundle -or $m.module.name -cne 'entry' -or $m.module.type -cne 'entry' -or $m.app.debug -eq $true -or $m.module.debug -eq $true) { throw '[content] Not a production connector entry HAP.' }
    } finally { $zip.Dispose() }
}
function Confirm-ReleaseSignature([string]$Path, $Verifier, [string]$ProfilePin, [string]$CertPin) {
    if ($ProfilePin -notmatch '\A[0-9a-fA-F]{64}\z' -or $CertPin -notmatch '\A[0-9a-fA-F]{64}\z') { throw '[signing] Independently approved profile and leaf DER SHA-256 pins are required.' }
    $dir = Join-Path ([IO.Path]::GetTempPath()) ('nf-verify-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($dir)
    try {
        $chain = Join-Path $dir 'chain.cer'; $profile = Join-Path $dir 'profile.p7b'; $decoded = Join-Path $dir 'verified.json'
        & $Verifier.java -jar $Verifier.jar verify-app -inFile $Path -outCertchain $chain -outProfile $profile *> $null
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $chain -PathType Leaf) -or -not (Test-Path -LiteralPath $profile -PathType Leaf)) { throw '[signing] SDK verify-app failed; not a signed release.' }
        $profileHash = (Get-FileHash -LiteralPath $profile -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($profileHash -ne $ProfilePin) { throw '[signing] Unapproved public provisioning profile.' }
        & $Verifier.java -jar $Verifier.jar verify-profile -inFile $profile -outFile $decoded *> $null
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $decoded -PathType Leaf)) { throw '[signing] SDK verify-profile failed.' }
        # Read the actual verified CMS payload; do not depend on the verifier report's JSON wrapper.
        Add-Type -AssemblyName System.Security
        $cms = [Security.Cryptography.Pkcs.SignedCms]::new()
        $cms.Decode([IO.File]::ReadAllBytes($profile)); $cms.CheckSignature($true)
        $p = [Text.Encoding]::UTF8.GetString($cms.ContentInfo.Content) | ConvertFrom-Json
        if ($p.type -cne 'release' -or $p.'bundle-info'.'bundle-name' -cne $ExpectedBundle) { throw '[signing] Debug or wrong-bundle provisioning profile.' }
        $chainBytes = [IO.File]::ReadAllBytes($chain)
        $leafPem = [regex]::Match([Text.Encoding]::ASCII.GetString($chainBytes), '(?s)-----BEGIN CERTIFICATE-----\s*(?<der>[A-Za-z0-9+/=\s]+?)\s*-----END CERTIFICATE-----')
        if ($leafPem.Success) { $chainBytes = [Convert]::FromBase64String($leafPem.Groups['der'].Value) }
        $leaf = [Security.Cryptography.X509Certificates.X509Certificate2]::new($chainBytes)
        try {
            $certHash = Get-HexHash $leaf.RawData
            if ($certHash -ne $CertPin) { throw '[signing] Signer leaf certificate differs from the independently pinned DER fingerprint.' }
            $now = [DateTime]::UtcNow
            if ($now -lt $leaf.NotBefore.ToUniversalTime() -or $now -gt $leaf.NotAfter.ToUniversalTime()) { throw '[signing] Signer certificate is not currently valid.' }
        } finally { $leaf.Dispose() }
        return @{ profile = $profileHash; certificate = $certHash }
    } finally { foreach ($f in @('chain.cer','profile.p7b','verified.json')) { $p = Join-Path $dir $f; if (Test-Path -LiteralPath $p) { [IO.File]::Delete($p) } }; [IO.Directory]::Delete($dir) }
}
