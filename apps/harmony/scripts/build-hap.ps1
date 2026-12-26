# Run from a dedicated licensed Windows runner; never installs on devices or configures signing.
[CmdletBinding()] param(
    [ValidateSet('Preflight','Unsigned','Signed')][string]$Mode = 'Preflight',
    [string]$ReleaseProfileSha256 = $env:NF_RELEASE_PROFILE_SHA256,
    [string]$ReleaseCertificateSha256 = $env:NF_HARMONY_CERT_SHA256
)
. (Join-Path $PSScriptRoot 'build-native-tools.ps1')
. (Join-Path $PSScriptRoot 'build-hap-verify.ps1')
function Get-SourceCheckPython {
    foreach ($name in @('python.exe','python3.exe','python','python3')) {
        $command = Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($command) { return $command.Source }
    }
    throw '[source] Python 3 is required for Harmony source and UI asset checks.'
}
function Invoke-HarmonySourceChecker {
    $python = Get-SourceCheckPython
    & $python -B (Join-Path $PSScriptRoot 'check-host-source.py')
    if ($LASTEXITCODE -ne 0) { throw '[source] Harmony source checker failed.' }
}
function Invoke-UiAssetSourceCheck {
    $python = Get-SourceCheckPython
    & $python -B (Join-Path $PSScriptRoot 'ui_assets.py') --source-only
    if ($LASTEXITCODE -ne 0) { throw '[ui-assets] Harmony UI asset source check failed.' }
}
Push-Location $Harmony
$lock = $null
try {
    Invoke-UiAssetSourceCheck
    $output = Join-Path $Harmony 'build/artifacts'; $flavor = $Mode.ToLowerInvariant()
    $base = Join-Path $output "entry-release-arm64-$flavor"
    if ($Mode -ne 'Preflight') {
        [void][IO.Directory]::CreateDirectory($output)
        $lock = [IO.File]::Open((Join-Path $output '.release-build.lock'),[IO.FileMode]::OpenOrCreate,[IO.FileAccess]::Write,[IO.FileShare]::None)
        # Do not leave an old success manifest/HAP for callers after this attempt fails.
        foreach ($ext in @('json','hap')) { [IO.File]::Delete("$base.$ext") }
    }
    $blocks = @()
    try { $null = Get-Sdk } catch { $blocks += $_.Exception.Message }
    try { $null = Get-RustTools } catch { $blocks += $_.Exception.Message }
    try { $tools = Get-HapTools } catch { $blocks += $_.Exception.Message }
    if ($Mode -eq 'Signed') {
        try { $verifier = Get-VerifyTools } catch { $blocks += $_.Exception.Message }
        if ($ReleaseProfileSha256 -notmatch '\A[0-9a-fA-F]{64}\z' -or $ReleaseCertificateSha256 -notmatch '\A[0-9a-fA-F]{64}\z') { $blocks += '[signing] Signed mode requires NF_RELEASE_PROFILE_SHA256 and NF_HARMONY_CERT_SHA256 from independent trusted release configuration.' }
    }
    $ohLock = Join-Path $Harmony 'oh-package-lock.json5'
    if (-not (Test-Path -LiteralPath $ohLock -PathType Leaf)) { $blocks += '[ohpm-lock] Missing the reviewed unified oh-package-lock.json5 from the licensed suite. Do not synthesize a release lock.' }
    $notice = Join-Path $Harmony 'entry/src/main/resources/rawfile/THIRD-PARTY-NOTICES.txt'
    if ($Mode -ne 'Preflight' -and (-not (Test-Path -LiteralPath $notice -PathType Leaf) -or (Get-Item -LiteralPath $notice).Length -eq 0)) { $blocks += '[notices] Supply the generated, reviewed THIRD-PARTY-NOTICES.txt before building a release.' }
    if ($blocks.Count) { throw ($blocks -join [Environment]::NewLine) }
    if ($Mode -eq 'Preflight') {
        Invoke-HarmonySourceChecker
        Write-Host '[preflight] Build prerequisites present. No HAP, signing or installation checked.'
        return
    }
    & (Join-Path $PSScriptRoot 'stage-ui.ps1')
    Invoke-HarmonySourceChecker
    & (Join-Path $PSScriptRoot 'build-native.ps1') -Mode Build
    # No credentials or signing options are passed. Only the already configured external signer is used by Hvigor.
    $locked = (Get-FileHash -LiteralPath $ohLock -Algorithm SHA256).Hash
    & $tools.ohpm install --all --no-save --lockfile_stable_order --strict_ssl true
    if ($LASTEXITCODE -ne 0) { throw '[compile:ohpm] Dependency installation failed.' }
    if ((Get-FileHash -LiteralPath $ohLock -Algorithm SHA256).Hash -ne $locked) { throw '[ohpm-lock] Dependency resolution changed the reviewed lockfile; no packaging or signing.' }
    $outDir = Join-Path $Harmony 'entry/build/default/outputs/default'
    foreach ($old in @(Get-ChildItem -LiteralPath $outDir -File -Filter '*.hap' -ErrorAction SilentlyContinue)) { [IO.File]::Delete($old.FullName) }
    & $tools.hvigorw --mode module -p product=default -p 'module=entry@default' -p buildMode=release assembleHap --no-daemon --no-incremental
    if ($LASTEXITCODE -ne 0) { throw '[compile:hvigor] Release assembly did not finish; check the preceding Hvigor stage (compile/package/sign).' }
    $built = @(Get-ChildItem -LiteralPath $outDir -File -Filter "*-$flavor.hap" -ErrorAction SilentlyContinue)
    if ($built.Count -ne 1) { throw "[package:$flavor] Expected exactly one freshly generated $flavor HAP. Signed mode never downgrades to unsigned." }
    $hap = $built[0].FullName
    if ((Get-FileHash -LiteralPath $ohLock -Algorithm SHA256).Hash -ne $locked) { throw '[ohpm-lock] Lockfile changed during assembly.' }
    Assert-HapContents $hap $notice
    $profileHash = $null; $certHash = $null
    if ($Mode -eq 'Signed') { $pins = Confirm-ReleaseSignature $hap $verifier $ReleaseProfileSha256 $ReleaseCertificateSha256; $profileHash = $pins.profile; $certHash = $pins.certificate }
    try {
        [IO.File]::Copy($hap,"$base.hap",$false)
        if ((Get-FileHash $hap).Hash -ne (Get-FileHash "$base.hap").Hash) { throw '[package] Artifact checksum changed during copy.' }
        $record = [ordered]@{ schemaVersion=1; buildMode='release'; signing=$flavor; bundleName=$ExpectedBundle; abi='arm64-v8a'; hapSha256=(Get-FileHash "$base.hap").Hash.ToLowerInvariant(); profileSha256=$profileHash; certificateSha256=$certHash; sizeBytes=(Get-Item "$base.hap").Length }
        [IO.File]::WriteAllText("$base.json",($record | ConvertTo-Json),[Text.UTF8Encoding]::new($false))
    } catch { foreach ($ext in @('json','hap')) { [IO.File]::Delete("$base.$ext") }; throw }
    Write-Host "[package:$flavor] $base.hap (manifest: $base.json). Device and channel acceptance not assessed."
} finally { if ($lock) { $lock.Dispose() }; Pop-Location }
