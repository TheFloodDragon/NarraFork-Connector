# Windows PowerShell 7+ only. This bridge never provisions an SDK, creates signing material,
# reads project .sign settings, installs to a device, or downgrades a failed signed build.
[CmdletBinding()]
param(
    [ValidateSet('Preflight','BuildUnsigned','SignVerify','Verify')]
    [string]$Mode = 'Preflight',
    [string]$UnsignedHap,
    [string]$IntermediateManifest,
    [string]$SignedHap
)

$ErrorActionPreference = 'Stop'
$Harmony = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$Repo = [IO.Path]::GetFullPath((Join-Path $Harmony '../..'))
$TargetTriple = 'aarch64-unknown-linux-ohos'
$TestBundle = 'org.narrafork.connector.test'
$ToolsetHvigor = @{
    '26.0.0.821' = '6.26.4'
    '26.0.0.851' = '6.26.8'
    '26.0.0.865' = '6.26.9'
}
$script:Python = $null
$script:PythonCli = Join-Path $Repo 'tools/release/ci_harmony_test.py'
$script:PrivateTemp = $null
$script:PrivateTempParent = $null
$script:PrivateTempOwned = $false
$script:DistDir = Join-Path $Repo 'dist-harmony-test'
$script:DistCreated = $false
$script:BuildSuccess = $false
$script:OwnedUnsigned = $false
$script:OwnedIntermediate = $false
$script:OwnedFinalHap = $null
$script:OwnedManifest = $null
$script:SignSuccess = $false
$script:SigningCredentials = $null
$script:CurrentStage = 'startup'
$script:FailureReport = $null
$script:LocationPushed = $false

function Set-BridgeStage([string]$Name) {
    $script:CurrentStage = $Name
    $script:FailureReport = $null
}

function Get-Sha256([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-ByteSha256([byte[]]$Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash($Bytes))).Replace('-','').ToLowerInvariant() }
    finally { $sha.Dispose() }
}

function Resolve-ExistingRealPath([string]$Path, [string]$Stage) {
    if ([string]::IsNullOrWhiteSpace($Path)) { throw "[$Stage] Required path is not configured." }
    $full = [IO.Path]::GetFullPath($Path)
    if (-not (Test-Path -LiteralPath $full)) { throw "[$Stage] Required path does not exist." }
    $root = [IO.Path]::GetPathRoot($full)
    $current = $root
    $rest = $full.Substring($root.Length)
    foreach ($part in @($rest -split '[\\/]+' | Where-Object { $_ })) {
        $current = Join-Path $current $part
        $item = Get-Item -LiteralPath $current -Force
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            $target = $item.ResolveLinkTarget($true)
            if (-not $target) { throw "[$Stage] Cannot resolve a linked input path." }
            $current = $target.FullName
        }
    }
    return [IO.Path]::GetFullPath($current)
}

function Test-PathInside([string]$Path, [string]$Root) {
    $fullPath = [IO.Path]::GetFullPath($Path).TrimEnd([IO.Path]::DirectorySeparatorChar,[IO.Path]::AltDirectorySeparatorChar)
    $fullRoot = [IO.Path]::GetFullPath($Root).TrimEnd([IO.Path]::DirectorySeparatorChar,[IO.Path]::AltDirectorySeparatorChar)
    $comparison = [StringComparison]::OrdinalIgnoreCase
    return $fullPath.Equals($fullRoot,$comparison) -or $fullPath.StartsWith($fullRoot + [IO.Path]::DirectorySeparatorChar,$comparison)
}

function Assert-OutsideCheckout([string]$Path, [string]$Stage) {
    if (Test-PathInside $Path $script:WorkspaceReal) { throw "[$Stage] Read-only SDK and input paths must be outside GITHUB_WORKSPACE." }
}

function Assert-WorkspacePath([string]$Path, [string]$Stage) {
    $full = [IO.Path]::GetFullPath($Path)
    if (-not (Test-PathInside $full $script:WorkspaceReal)) { throw "[$Stage] Writable build paths must remain inside GITHUB_WORKSPACE." }
    $relative = $full.Substring($script:WorkspaceReal.Length).TrimStart([IO.Path]::DirectorySeparatorChar,[IO.Path]::AltDirectorySeparatorChar)
    $current = $script:WorkspaceReal
    foreach ($part in @($relative -split '[\\/]+' | Where-Object { $_ })) {
        $current = Join-Path $current $part
        if (Test-Path -LiteralPath $current) {
            $item = Get-Item -LiteralPath $current -Force
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "[$Stage] Writable build path contains a linked component." }
        }
    }
}

function Get-Python {
    $cmd = Get-Command python.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $cmd) { $cmd = Get-Command python -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1 }
    if (-not $cmd) { throw '[python] Python is required; this bridge does not install it.' }
    return $cmd.Source
}

function Invoke-PythonJson([string[]]$Arguments, [string]$Stage) {
    Set-BridgeStage $Stage
    $lines = @(& $script:Python -B $script:PythonCli @Arguments 2>&1)
    $code = $LASTEXITCODE
    $text = ($lines | ForEach-Object { [string]$_ }) -join [Environment]::NewLine
    if ($code -ne 0) {
        $script:FailureReport = "[$Stage] Python helper failed (exit $code)."
        throw $script:FailureReport
    }
    try { return ($text | ConvertFrom-Json -AsHashtable) }
    catch {
        $script:FailureReport = "[$Stage] Python helper returned invalid JSON (exit 0)."
        throw $script:FailureReport
    }
}

function Invoke-UiAssetCheck([switch]$RequireStaged) {
    Set-BridgeStage 'ui-assets'
    $arguments = @('-B',(Join-Path $PSScriptRoot 'ui_assets.py'))
    if ($RequireStaged) { $arguments += '--require-staged' } else { $arguments += '--source-only' }
    & $script:Python @arguments
    if ($LASTEXITCODE -ne 0) {
        $script:FailureReport = '[ui-assets] Harmony UI manifest or staged files failed validation.'
        throw $script:FailureReport
    }
}

function Invoke-HarmonySourceCheck {
    Set-BridgeStage 'harmony-source'
    & $script:Python -B (Join-Path $PSScriptRoot 'check-host-source.py')
    if ($LASTEXITCODE -ne 0) {
        $script:FailureReport = '[harmony-source] Harmony production and probe source checks failed.'
        throw $script:FailureReport
    }
}

function Invoke-SdkProcess([string]$FilePath, [string[]]$Arguments, [string]$Stage, [int]$TimeoutSeconds = 300) {
    Set-BridgeStage $Stage
    $proc = [Diagnostics.Process]::new()
    $psi = [Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $FilePath
    $psi.WorkingDirectory = if ($script:PrivateTemp) { $script:PrivateTemp } else { $Repo }
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($arg in $Arguments) {
        if ($null -eq $arg -or $arg.Contains([char]0)) {
            $script:FailureReport = "[$Stage] Official SDK command rejected an invalid argument (exit unavailable)."
            throw $script:FailureReport
        }
        [void]$psi.ArgumentList.Add([string]$arg)
    }
    $proc.StartInfo = $psi
    try {
        if (-not $proc.Start()) { throw "[$Stage] Official SDK process did not start." }
        # Drain both pipes without retaining or displaying SDK output; command arguments may contain credentials.
        $stdoutDrain = $proc.StandardOutput.BaseStream.CopyToAsync([IO.Stream]::Null)
        $stderrDrain = $proc.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
        if (-not $proc.WaitForExit($TimeoutSeconds * 1000)) {
            try { $proc.Kill($true) } catch { }
            try { $proc.WaitForExit() } catch { }
            $script:FailureReport = "[$Stage] Official SDK command timed out (exit unavailable)."
            throw $script:FailureReport
        }
        $proc.WaitForExit()
        $stdoutDrain.GetAwaiter().GetResult()
        $stderrDrain.GetAwaiter().GetResult()
        if ($proc.ExitCode -ne 0) {
            $script:FailureReport = "[$Stage] Official SDK command failed (exit $($proc.ExitCode))."
            throw $script:FailureReport
        }
    } catch {
        if ($_.Exception.Message.StartsWith("[$Stage]",[StringComparison]::Ordinal)) { throw }
        $script:FailureReport = "[$Stage] Official SDK command could not complete (exit unavailable)."
        throw $script:FailureReport
    } finally {
        try { $psi.ArgumentList.Clear() } catch { }
        $Arguments = $null
        $proc.Dispose()
    }
}

function Assert-ConfiguredCiContext {
    if ($env:GITHUB_ACTIONS -cne 'true' -or $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch') {
        throw '[context] Real build and signing modes require a GitHub Actions workflow_dispatch run.'
    }
    if ($env:NF_REPOSITORY_PRIVATE -cne 'true' -or $env:NF_HARMONY_TEST_ENABLED -cne 'true') {
        throw '[context] Real build and signing modes require the private-repository test opt-in.'
    }
    if ($env:GITHUB_REF_PROTECTED -cne 'true' -or [string]::IsNullOrWhiteSpace($env:NF_DEFAULT_BRANCH) -or
        $env:GITHUB_REF -cne ("refs/heads/" + $env:NF_DEFAULT_BRANCH)) {
        throw '[context] The dispatch ref must be the configured protected default branch.'
    }
    if ($env:GITHUB_SHA -notmatch '\A[0-9a-fA-F]{40}\z' -or
        $env:GITHUB_RUN_ID -notmatch '\A[0-9]{1,20}\z' -or
        $env:GITHUB_RUN_ATTEMPT -notmatch '\A[0-9]{1,10}\z' -or
        $env:GITHUB_RUN_NUMBER -notmatch '\A[0-9]{1,10}\z') {
        throw '[context] GitHub source and run identity are incomplete.'
    }
}

function Assert-CleanOwnedCheckout([switch]$RequireHarmonyLock) {
    if ([string]::IsNullOrWhiteSpace($env:GITHUB_WORKSPACE)) { throw '[checkout] GITHUB_WORKSPACE is required.' }
    if ($env:GIT_DIR -or $env:GIT_WORK_TREE -or $env:GIT_INDEX_FILE) { throw '[checkout] Git override variables are not permitted.' }
    $script:WorkspaceReal = Resolve-ExistingRealPath $env:GITHUB_WORKSPACE 'checkout'
    $repoReal = Resolve-ExistingRealPath $Repo 'checkout'
    if (-not $script:WorkspaceReal.Equals($repoReal,[StringComparison]::OrdinalIgnoreCase)) {
        throw '[checkout] The script must run in the root of its owned GITHUB_WORKSPACE checkout.'
    }
    $top = @(& git -C $Repo rev-parse --show-toplevel 2>$null)
    if ($LASTEXITCODE -ne 0 -or $top.Count -ne 1 -or
        -not [IO.Path]::GetFullPath([string]$top[0]).Equals($repoReal,[StringComparison]::OrdinalIgnoreCase)) {
        throw '[checkout] GITHUB_WORKSPACE is not the repository root.'
    }
    $status = @(& git -C $Repo status --porcelain=v1 --untracked-files=all 2>$null)
    if ($LASTEXITCODE -ne 0 -or $status.Count -ne 0) { throw '[checkout] A clean checkout is required.' }
    $head = @(& git -C $Repo rev-parse HEAD 2>$null)
    if ($LASTEXITCODE -ne 0 -or $head.Count -ne 1 -or
        ([string]$head[0]).ToLowerInvariant() -ne $env:GITHUB_SHA.ToLowerInvariant()) {
        throw '[checkout] HEAD does not match GITHUB_SHA.'
    }
    if ($RequireHarmonyLock) {
        $tracked = @(& git -C $Repo ls-files --error-unmatch -- apps/harmony/oh-package-lock.json5 2>$null)
        if ($LASTEXITCODE -ne 0 -or $tracked.Count -ne 1) { throw '[ohpm-lock] A reviewed, tracked oh-package-lock.json5 is required.' }
    }
}

function Get-TestInputs {
    Set-BridgeStage 'sdk-inputs'
    $sdkHome = Resolve-ExistingRealPath $env:NF_HARMONY_TEST_SDK_HOME 'sdk'
    $inputRoot = Resolve-ExistingRealPath $env:NF_HARMONY_TEST_INPUT_ROOT 'inputs'
    Assert-OutsideCheckout $sdkHome 'sdk'
    Assert-OutsideCheckout $inputRoot 'inputs'
    if (-not (Test-Path -LiteralPath $sdkHome -PathType Container) -or
        -not (Test-Path -LiteralPath $inputRoot -PathType Container)) { throw '[inputs] SDK and inventory roots must be directories.' }
    if ($env:NF_HARMONY_TEST_INVENTORY_SHA256 -notmatch '\A[0-9a-fA-F]{64}\z' -or
        $env:NF_HARMONY_TEST_SIGN_TOOL_SHA256 -notmatch '\A[0-9a-fA-F]{64}\z' -or
        $env:NF_HARMONY_TEST_PROFILE_SHA256 -notmatch '\A[0-9a-fA-F]{64}\z' -or
        $env:NF_HARMONY_TEST_CERT_SHA256 -notmatch '\A[0-9a-fA-F]{64}\z') {
        throw '[inputs] Independently configured SHA-256 pins are required.'
    }
    if (-not $ToolsetHvigor.ContainsKey($env:NF_HARMONY_TEST_TOOLSET_VERSION)) {
        throw '[inputs] The independently reviewed toolset version is unsupported.'
    }
    $default = Join-Path $sdkHome 'default'
    if (-not (Test-Path -LiteralPath $default -PathType Container) -or
        -not (Test-Path -LiteralPath (Join-Path $default 'hms') -PathType Container)) {
        throw '[sdk] Commercial HarmonyOS SDK default/hms content is required.'
    }
    $metadataCandidates = @(
        @('sdk-pkg.json','sdk-package.json') |
            ForEach-Object { Join-Path $default $_ } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Leaf }
    )
    if ($metadataCandidates.Count -ne 1) { throw '[sdk] Exactly one supported default SDK metadata file is required.' }
    try { $sdkData = (Get-Content -LiteralPath $metadataCandidates[0] -Raw | ConvertFrom-Json).data }
    catch { throw '[sdk] SDK package metadata is invalid.' }
    if (-not $sdkData -or [string]::IsNullOrWhiteSpace([string]$sdkData.version)) { throw '[sdk] SDK package version is missing.' }
    $displayName = [string]$sdkData.displayName
    if (-not $displayName.Contains('HarmonyOS',[StringComparison]::OrdinalIgnoreCase) -or
        $displayName.Contains('OpenHarmony',[StringComparison]::OrdinalIgnoreCase)) {
        throw '[sdk] The SDK package must identify commercial HarmonyOS, not OpenHarmony.'
    }
    if (@('26','26.0.0') -cnotcontains ([string]$sdkData.apiVersion) -or
        (@([string]$sdkData.releaseType,[string]$sdkData.stage) -cnotcontains 'Release')) {
        throw '[sdk] SDK metadata must specify API 26 Release.'
    }
    $ndk = Join-Path $default 'openharmony/native'
    $requiredNdk = @(
        'llvm/bin/clang.exe','llvm/bin/clang++.exe','llvm/bin/llvm-ar.exe','llvm/bin/llvm-nm.exe',
        'build/cmake/ohos.toolchain.cmake','sysroot/usr/include/napi/native_api.h','sysroot/usr/include/uv.h',
        'sysroot/usr/include/network/netstack/net_ssl/net_ssl_c.h',
        'sysroot/usr/include/network/netstack/net_ssl/net_ssl_c_type.h',
        'sysroot/usr/lib/aarch64-linux-ohos/libnet_ssl.so'
    )
    foreach ($relative in $requiredNdk) {
        if (-not (Test-Path -LiteralPath (Join-Path $ndk $relative) -PathType Leaf)) { throw "[ndk] Required arm64 HarmonyOS toolchain input is missing: $relative." }
    }
    $jarCandidates = @(
        @('openharmony/toolchains/lib/hap-sign-tool.jar','hms/toolchains/lib/hap-sign-tool.jar') |
            ForEach-Object { Join-Path $default $_ } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Leaf }
    )
    if ($jarCandidates.Count -ne 1) { throw '[sdk] Exactly one official SDK hap-sign-tool.jar is required.' }
    $catalog = Join-Path $inputRoot 'harmony-test.json'
    $notice = Join-Path $inputRoot 'THIRD-PARTY-NOTICES.txt'
    foreach ($file in @($catalog,$notice,$metadataCandidates[0],$jarCandidates[0])) {
        $real = Resolve-ExistingRealPath $file 'inputs'
        Assert-OutsideCheckout $real 'inputs'
        if (-not (Test-Path -LiteralPath $real -PathType Leaf)) { throw '[inputs] An SDK or inventory input is not a regular file.' }
    }
    $jarHash = Get-Sha256 $jarCandidates[0]
    if ($jarHash -ne $env:NF_HARMONY_TEST_SIGN_TOOL_SHA256.ToLowerInvariant()) {
        throw '[sdk] The installed official signing tool does not match its independent SHA-256 pin.'
    }
    $inventory = Invoke-PythonJson @(
        'inventory','--file',$catalog,'--digest',$env:NF_HARMONY_TEST_INVENTORY_SHA256,
        '--source',$env:GITHUB_SHA,'--toolset',$env:NF_HARMONY_TEST_TOOLSET_VERSION,'--sign-tool',$jarHash
    ) 'inventory'
    if (-not $inventory.sourceCommit -or
        [string]$inventory.sourceCommit -ne $env:GITHUB_SHA -or
        [string]$inventory.sdkVersion -cne [string]$sdkData.version -or
        [string]$inventory.toolsetVersion -cne $env:NF_HARMONY_TEST_TOOLSET_VERSION -or
        [string]$inventory.hvigorVersion -cne $ToolsetHvigor[$env:NF_HARMONY_TEST_TOOLSET_VERSION]) {
        throw '[inventory] Catalog, installed SDK version, and independent toolset identity do not agree.'
    }
    if ((Get-Sha256 $notice) -ne ([string]$inventory.noticeSha256).ToLowerInvariant()) {
        throw '[inventory] The reviewed notices file does not match its catalog digest.'
    }
    return @{
        sdkHome=$sdkHome; sdkRoot=$default; sdkData=$sdkData; ndk=$ndk; jar=$jarCandidates[0]
        jarHash=$jarHash; catalog=$catalog; notice=$notice; inputRoot=$inputRoot; inventory=$inventory
    }
}

function Get-RustTools {
    Set-BridgeStage 'rust-toolchain'
    $toolchainFile = Join-Path $Repo 'rust-toolchain.toml'
    $match = [regex]::Match((Get-Content -LiteralPath $toolchainFile -Raw), '(?m)^\s*channel\s*=\s*"(\d+\.\d+\.\d+)"')
    if (-not $match.Success -or $match.Groups[1].Value -cne '1.100.1') { throw '[rust] The repository must pin Rust 1.100.1.' }
    $pin = $match.Groups[1].Value
    $rustcCmd = Get-Command rustc.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $rustcCmd) { $rustcCmd = Get-Command rustc -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1 }
    if (-not $rustcCmd) { throw '[rust] rustc/cargo 1.100.1 and the OHOS standard library are required; this bridge does not install tools.' }
    $rustc = $rustcCmd.Source
    $cargo = Join-Path (Split-Path -Parent $rustc) 'cargo.exe'
    if (-not (Test-Path -LiteralPath $cargo -PathType Leaf)) { throw '[rust] Matching cargo.exe is missing beside rustc.' }
    $versionPattern = '^\w+ ' + [regex]::Escape($pin) + '(?: |$)'
    $rustcVersion = @(& $rustc -V 2>&1) -join ' '
    if ($LASTEXITCODE -ne 0 -or $rustcVersion -notmatch $versionPattern) { throw '[rust] rustc does not match the pinned 1.100.1 toolchain.' }
    $cargoVersion = @(& $cargo -V 2>&1) -join ' '
    if ($LASTEXITCODE -ne 0 -or $cargoVersion -notmatch $versionPattern) { throw '[rust] cargo does not match the pinned 1.100.1 toolchain.' }
    $libdirLines = @(& $rustc --print target-libdir --target $TargetTriple 2>&1)
    if ($LASTEXITCODE -ne 0 -or $libdirLines.Count -ne 1) { throw '[rust] Cannot locate the OHOS target standard library.' }
    $libdir = [string]$libdirLines[0]
    if (-not (Get-ChildItem -LiteralPath $libdir -Filter 'libstd-*.rlib' -ErrorAction SilentlyContinue | Select-Object -First 1)) {
        throw '[rust] The OHOS target standard library is missing; this bridge does not install it.'
    }
    return @{ rustc=$rustc; cargo=$cargo; pin=$pin }
}

function Get-HapTools([string]$HvigorVersion) {
    Set-BridgeStage 'tool-versions'
    $tools = @{}
    $expected = @{ node='24.14.1'; ohpm='26.0.0.630'; hvigorw=$HvigorVersion }
    foreach ($name in @('node','ohpm','hvigorw')) {
        $command = Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $command) { throw "[tools] Missing $name; required versions are Node 24.14.1, OHPM 26.0.0.630, and the catalog-pinned Hvigor." }
        $lines = @(& $command.Source --version 2>&1)
        if ($LASTEXITCODE -ne 0) { throw "[tools] $name version check failed." }
        $text = ($lines | ForEach-Object { [string]$_ }) -join ' '
        $version = [regex]::Escape($expected[$name])
        if ($text -notmatch ('(?<![0-9.])v?' + $version + '(?![0-9.])')) { throw "[tools] $name does not match its independently reviewed version pin." }
        $tools[$name] = $command.Source
    }
    return $tools
}

function Assert-HarmonyLock([string]$LockPath) {
    if (-not (Test-Path -LiteralPath $LockPath -PathType Leaf)) { throw '[ohpm-lock] Missing the reviewed unified oh-package-lock.json5.' }
    $tracked = @(& git -C $Repo ls-files --error-unmatch -- apps/harmony/oh-package-lock.json5 2>$null)
    if ($LASTEXITCODE -ne 0 -or $tracked.Count -ne 1) { throw '[ohpm-lock] The unified lockfile must be tracked in the clean checkout.' }
    return Get-Sha256 $LockPath
}

function Invoke-PayloadAudit([string]$Hap, [string]$Notice, [string]$Stage) {
    return Invoke-PythonJson @('payload','--hap',$Hap,'--notice',$Notice) $Stage
}

function Invoke-InventoryBuildPreparation($Inputs) {
    $rust = Get-RustTools
    $tools = Get-HapTools ([string]$Inputs.inventory.hvigorVersion)
    $lockPath = Join-Path $Harmony 'oh-package-lock.json5'
    $lockHash = Assert-HarmonyLock $lockPath
    return @{ rust=$rust; tools=$tools; lockPath=$lockPath; lockHash=$lockHash }
}

function Invoke-BuildUnsigned($Inputs) {
    Set-BridgeStage 'build-preflight'
    Assert-WorkspacePath $script:DistDir 'output'
    if (Test-Path -LiteralPath $script:DistDir) { throw '[output] dist-harmony-test already exists; refusing to overwrite prior or unrelated files.' }
    $rawfile = Join-Path $Harmony 'entry/src/main/resources/rawfile'
    if (Test-Path -LiteralPath $rawfile) {
        $rawItem = Get-Item -LiteralPath $rawfile -Force
        if (-not $rawItem.PSIsContainer -or ($rawItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw '[notices] Existing rawfile path is not a safe directory.'
        }
    }
    $noticeTarget = Join-Path $rawfile 'THIRD-PARTY-NOTICES.txt'
    Assert-WorkspacePath $rawfile 'notices'
    Assert-WorkspacePath $noticeTarget 'notices'
    if (Test-Path -LiteralPath $noticeTarget) { throw '[notices] Refusing to overwrite a pre-existing packaged notices file.' }
    Invoke-UiAssetCheck
    & (Join-Path $PSScriptRoot 'stage-ui.ps1')
    Invoke-UiAssetCheck -RequireStaged
    Invoke-HarmonySourceCheck
    $build = Invoke-InventoryBuildPreparation $Inputs

    $identity = Invoke-PythonJson @('prepare-test') 'prepare-test'
    if ([string]$identity.bundleName -cne $TestBundle -or
        [string]$identity.version -notmatch '\A[0-9][0-9A-Za-z._+-]{0,63}\z' -or
        [int64]$identity.versionCode -le 0) { throw '[prepare-test] Python helper returned an invalid test identity.' }

    [void][IO.Directory]::CreateDirectory($script:DistDir)
    $script:DistCreated = $true
    if (-not (Test-Path -LiteralPath $rawfile)) { [void][IO.Directory]::CreateDirectory($rawfile) }
    Copy-Item -LiteralPath $Inputs.notice -Destination $noticeTarget
    if ((Get-Sha256 $noticeTarget) -ne ([string]$Inputs.inventory.noticeSha256).ToLowerInvariant()) {
        throw '[notices] Packaged notices copy does not match the catalog digest.'
    }

    $bin = Join-Path $Inputs.ndk 'llvm/bin'
    $sysroot = (Join-Path $Inputs.ndk 'sysroot').Replace('\','/')
    $flags = "--target=aarch64-linux-ohos --sysroot=`"$sysroot`" -D__MUSL__ -fPIC"
    $targetDir = Join-Path $Harmony 'build/rust'
    Assert-WorkspacePath $targetDir 'rust-output'
    $environment = @{
        RUSTC=$build.rust.rustc
        CC=(Join-Path $bin 'clang.exe'); CXX=(Join-Path $bin 'clang++.exe'); AR=(Join-Path $bin 'llvm-ar.exe')
        CFLAGS=$flags; CXXFLAGS=$flags
        CC_aarch64_unknown_linux_ohos=(Join-Path $bin 'clang.exe')
        CXX_aarch64_unknown_linux_ohos=(Join-Path $bin 'clang++.exe')
        AR_aarch64_unknown_linux_ohos=(Join-Path $bin 'llvm-ar.exe')
        CFLAGS_aarch64_unknown_linux_ohos=$flags; CXXFLAGS_aarch64_unknown_linux_ohos=$flags
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER=(Join-Path $bin 'clang.exe')
        CARGO_ENCODED_RUSTFLAGS=(@('-C','link-arg=--target=aarch64-linux-ohos','-C',"link-arg=--sysroot=$sysroot",'-C','relocation-model=pic') -join [char]31)
    }
    $saved = @{}
    Set-BridgeStage 'compile-rust'
    try {
        foreach ($key in $environment.Keys) {
            $saved[$key] = [Environment]::GetEnvironmentVariable($key)
            [Environment]::SetEnvironmentVariable($key,[string]$environment[$key])
        }
        & $build.rust.cargo rustc --locked --release --lib --crate-type staticlib -p connector-app --target $TargetTriple --target-dir $targetDir
        if ($LASTEXITCODE -ne 0) {
            $script:FailureReport = "[compile:rust] Cargo failed (exit $LASTEXITCODE)."
            throw $script:FailureReport
        }
    } finally {
        foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key,$saved[$key]) }
    }
    $archive = Join-Path $targetDir "$TargetTriple/release/libconnector_app.a"
    $nm = Join-Path $bin 'llvm-nm.exe'
    $requiredSymbols = @('nf_open','nf_open_with_proxy_key','nf_call','nf_call_native','nf_free','nf_close',
                         'nf_authenticate','nf_mfa','nf_restore','nf_cache_key','nf_session_copy',
                         'nf_startup_restore','nf_startup_authenticate','nf_credentials_saved','nf_cancel_auth',
                         'nf_auth_fence','nf_authenticate_guarded','nf_restore_guarded',
                         'nf_export_methods','nf_export_download','nf_reader_share_download',
                         'nf_download_start','nf_download_status','nf_download_cancel','nf_download_release','nf_download_commit')
    Set-BridgeStage 'abi-symbols'
    $symbols = @(& $nm --defined-only --extern-only --just-symbol-name $archive 2>&1 | Where-Object { [string]$_ -cmatch '^nf_' })
    if ($LASTEXITCODE -ne 0) {
        $script:FailureReport = "[abi-symbols] SDK llvm-nm failed (exit $LASTEXITCODE)."
        throw $script:FailureReport
    }
    foreach ($symbol in $requiredSymbols) { if ($symbols -cnotcontains $symbol) { throw "[compile:rust] Required C ABI symbol is missing: $symbol." } }

    Set-BridgeStage 'ohpm-install'
    $ohpmLockHash = Get-Sha256 $build.lockPath
    if ($ohpmLockHash -ne $build.lockHash) { throw '[ohpm-lock] Lockfile changed before dependency installation.' }
    & $build.tools.ohpm install --all --no-save --lockfile_stable_order --strict_ssl true
    if ($LASTEXITCODE -ne 0) {
        $script:FailureReport = "[ohpm-install] OHPM failed (exit $LASTEXITCODE)."
        throw $script:FailureReport
    }
    if ((Get-Sha256 $build.lockPath) -ne $build.lockHash) { throw '[ohpm-lock] OHPM changed the reviewed lockfile.' }

    Set-BridgeStage 'hvigor-assemble'
    $outDir = Join-Path $Harmony 'entry/build/default/outputs/default'
    Assert-WorkspacePath $outDir 'hap-output'
    $existing = @()
    if (Test-Path -LiteralPath $outDir -PathType Container) { $existing = @(Get-ChildItem -LiteralPath $outDir -File -Filter '*.hap' -ErrorAction SilentlyContinue) }
    if ($existing.Count -ne 0) { throw '[package] Existing HAP output found; refusing to delete or reuse it.' }
    $buildStarted = [DateTime]::UtcNow
    & $build.tools.hvigorw --mode module -p product=default -p 'module=entry@default' -p buildMode=debug assembleHap --no-daemon --no-incremental
    if ($LASTEXITCODE -ne 0) {
        $script:FailureReport = "[hvigor-assemble] Hvigor failed (exit $LASTEXITCODE)."
        throw $script:FailureReport
    }
    $built = @()
    if (Test-Path -LiteralPath $outDir -PathType Container) {
        $built = @(Get-ChildItem -LiteralPath $outDir -File -Filter '*-unsigned.hap' -ErrorAction SilentlyContinue)
    }
    if ($built.Count -ne 1 -or $built[0].LastWriteTimeUtc -lt $buildStarted) {
        throw '[package] Expected one newly-created unsigned HAP from this Hvigor invocation.'
    }
    if ((Get-Sha256 $build.lockPath) -ne $build.lockHash) { throw '[ohpm-lock] Lockfile changed during HAP assembly.' }
    $payload = Invoke-PayloadAudit $built[0].FullName $Inputs.notice 'unsigned-payload'
    if ([string]$payload.bundleName -cne $TestBundle -or [string]$payload.version -cne [string]$identity.version -or
        [int64]$payload.versionCode -ne [int64]$identity.versionCode -or
        [string]$payload.noticeSha256 -cne ([string]$Inputs.inventory.noticeSha256).ToLowerInvariant()) {
        throw '[unsigned-payload] Built HAP identity or notices differ from the prepared checkout.'
    }
    $unsignedTarget = Join-Path $script:DistDir 'unsigned.hap'
    $intermediateTarget = Join-Path $script:DistDir 'intermediate.json'
    $script:OwnedUnsigned = $true
    [IO.File]::Copy($built[0].FullName,$unsignedTarget,$false)
    if ((Get-Sha256 $built[0].FullName) -ne (Get-Sha256 $unsignedTarget)) { throw '[package] Unsigned artifact checksum changed during copy.' }
    $intermediate = [ordered]@{
        schemaVersion=1; sourceCommit=$env:GITHUB_SHA.ToLowerInvariant(); runId=$env:GITHUB_RUN_ID
        runAttempt=$env:GITHUB_RUN_ATTEMPT; bundleName=$payload.bundleName; version=$payload.version
        versionCode=$payload.versionCode; bytes=$payload.bytes; sha256=$payload.sha256
        sdkVersion=$Inputs.inventory.sdkVersion; toolsetVersion=$Inputs.inventory.toolsetVersion
        hvigorVersion=$Inputs.inventory.hvigorVersion
    }
    $script:OwnedIntermediate = $true
    [IO.File]::WriteAllText($intermediateTarget,($intermediate | ConvertTo-Json -Depth 8),[Text.UTF8Encoding]::new($false))
    if ($env:GITHUB_OUTPUT) {
        $output = Resolve-ExistingRealPath $env:GITHUB_OUTPUT 'github-output'
        $runnerTemp = Resolve-ExistingRealPath $env:RUNNER_TEMP 'runner-temp'
        Assert-OutsideCheckout $output 'github-output'
        if (-not (Test-PathInside $output $runnerTemp) -or $output -match '[\r\n]' -or
            $unsignedTarget -match '[\r\n]' -or $intermediateTarget -match '[\r\n]') {
            throw '[github-output] Output file and values must be bounded runner paths without line breaks.'
        }
        [IO.File]::AppendAllText($output,"unsigned_path=$unsignedTarget`nintermediate_path=$intermediateTarget`n",[Text.UTF8Encoding]::new($false))
    }
    $script:BuildSuccess = $true
    Write-Output "Unsigned test HAP prepared: $unsignedTarget (not signed, not published)."
}

function Read-LimitedJson([string]$Path, [string]$Stage, [int64]$MaxBytes = 2097152) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "[$Stage] Required JSON input is missing." }
    $item = Get-Item -LiteralPath $Path -Force
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or $item.Length -le 0 -or $item.Length -gt $MaxBytes) {
        throw "[$Stage] JSON input is linked, empty, or oversized."
    }
    try { return (Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -AsHashtable) }
    catch { throw "[$Stage] JSON input is invalid." }
}

function Set-PrivateTempDirectory {
    Set-BridgeStage 'secrets-temp'
    if ([string]::IsNullOrWhiteSpace($env:RUNNER_TEMP)) { throw '[secrets] RUNNER_TEMP is required.' }
    $runnerTemp = Resolve-ExistingRealPath $env:RUNNER_TEMP 'runner-temp'
    Assert-OutsideCheckout $runnerTemp 'runner-temp'
    $candidate = Join-Path $runnerTemp ('nf-harmony-sign-' + [Guid]::NewGuid().ToString('N'))
    if (Test-Path -LiteralPath $candidate) { throw '[secrets] Unique temporary signing directory already exists.' }
    [void][IO.Directory]::CreateDirectory($candidate)
    $script:PrivateTemp = $candidate
    $script:PrivateTempParent = $runnerTemp
    $script:PrivateTempOwned = $true
    $script:PrivateTemp = Resolve-ExistingRealPath $candidate 'secrets'
    if (-not (Test-PathInside $script:PrivateTemp $runnerTemp) -or (Test-PathInside $script:PrivateTemp $script:WorkspaceReal)) {
        throw '[secrets] Temporary signing directory is not isolated.'
    }
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $icacls = Get-Command icacls.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $icacls) { throw '[secrets] icacls.exe is required to restrict temporary signing material.' }
    $aclArgs = @($script:PrivateTemp,'/inheritance:r','/grant:r',("*{0}:(OI)(CI)F" -f $sid),'*S-1-5-18:(OI)(CI)F','*S-1-5-32-544:(OI)(CI)F')
    Invoke-SdkProcess $icacls.Source $aclArgs 'secrets-acl' 30
}

function Remove-PrivateTempDirectory {
    if (-not $script:PrivateTempOwned) { return }
    $previousStage = $script:CurrentStage
    $script:CurrentStage = 'secrets-cleanup'
    try {
        if (-not $script:PrivateTemp -or -not $script:PrivateTempParent -or
            -not (Test-PathInside $script:PrivateTemp $script:PrivateTempParent) -or
            (Test-PathInside $script:PrivateTemp $script:WorkspaceReal)) {
            throw 'owned_path_invalid'
        }
        if (Test-Path -LiteralPath $script:PrivateTemp) {
            $item = Get-Item -LiteralPath $script:PrivateTemp -Force
            if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'owned_path_changed' }
            Remove-Item -LiteralPath $script:PrivateTemp -Recurse -Force -ErrorAction Stop
        }
        if (Test-Path -LiteralPath $script:PrivateTemp) { throw 'owned_path_remains' }
        $script:PrivateTemp = $null
        $script:PrivateTempParent = $null
        $script:PrivateTempOwned = $false
    } catch {
        $script:FailureReport = '[secrets-cleanup] Could not remove owned temporary signing material; job cannot succeed.'
        throw $script:FailureReport
    } finally {
        if (-not $script:FailureReport -or -not $script:FailureReport.StartsWith('[secrets-cleanup]',[StringComparison]::Ordinal)) {
            $script:CurrentStage = $previousStage
        }
    }
}

function Decode-SecretFile([string]$encoded, [string]$Destination, [int]$MaxBytes) {
    if ([string]::IsNullOrEmpty($encoded) -or $encoded.Length -gt ([int][Math]::Ceiling($MaxBytes * 4.0 / 3.0) + 8192) -or
        $encoded -notmatch '\A[A-Za-z0-9+/=\s]+\z') { throw '[secrets] A required encoded signing input is absent or oversized.' }
    try { $bytes = [Convert]::FromBase64String($encoded) }
    catch { throw '[secrets] A required encoded signing input is invalid.' }
    if ($bytes.Length -le 0 -or $bytes.Length -gt $MaxBytes) {
        [Array]::Clear($bytes,0,$bytes.Length)
        throw '[secrets] A decoded signing input exceeds its allowed size.'
    }
    try { [IO.File]::WriteAllBytes($Destination,$bytes) }
    finally {
        [Array]::Clear($bytes,0,$bytes.Length)
        $encoded = $null
    }
}

function Assert-IntermediateIdentity([string]$UnsignedPath, [string]$ManifestPath, $Inputs) {
    Set-BridgeStage 'intermediate-identity'
    $manifest = Read-LimitedJson $ManifestPath 'intermediate'
    if ($manifest.schemaVersion -ne 1 -or [string]$manifest.sourceCommit -cne $env:GITHUB_SHA.ToLowerInvariant() -or
        [string]$manifest.runId -cne $env:GITHUB_RUN_ID -or [string]$manifest.runAttempt -cne $env:GITHUB_RUN_ATTEMPT -or
        [string]$manifest.bundleName -cne $TestBundle -or [string]$manifest.version -notmatch '\A[0-9][0-9A-Za-z._+-]{0,63}\z' -or
        [string]$manifest.sdkVersion -cne [string]$Inputs.inventory.sdkVersion -or
        [string]$manifest.toolsetVersion -cne [string]$Inputs.inventory.toolsetVersion -or
        [string]$manifest.hvigorVersion -cne [string]$Inputs.inventory.hvigorVersion) {
        throw '[intermediate] Unsigned artifact identity does not match this protected workflow run.'
    }
    if (-not (Test-Path -LiteralPath $UnsignedPath -PathType Leaf)) { throw '[intermediate] Unsigned HAP is missing.' }
    $file = Get-Item -LiteralPath $UnsignedPath -Force
    if (($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or
        $file.Length -le 0 -or $file.Length -gt 268435456 -or
        (Get-Sha256 $UnsignedPath) -cne ([string]$manifest.sha256).ToLowerInvariant() -or
        [int64]$file.Length -ne [int64]$manifest.bytes) {
        throw '[intermediate] Unsigned HAP bytes do not match the build-stage identity.'
    }
    $payload = Invoke-PayloadAudit $UnsignedPath $Inputs.notice 'unsigned-payload'
    if ([string]$payload.bundleName -cne [string]$manifest.bundleName -or
        [string]$payload.version -cne [string]$manifest.version -or
        [int64]$payload.versionCode -ne [int64]$manifest.versionCode -or
        [string]$payload.sha256 -cne [string]$manifest.sha256) {
        throw '[intermediate] Python content audit disagrees with the build-stage identity.'
    }
    return $manifest
}

function New-VerifiedSignatureMetadata([string]$SignedInput, $Inputs, [string]$Stage) {
    Set-BridgeStage "${Stage}:sdk-verify"
    if (-not (Test-Path -LiteralPath $SignedInput -PathType Leaf)) { throw "[$Stage] Signed HAP input is missing." }
    $signedItem = Get-Item -LiteralPath $SignedInput -Force
    if (($signedItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or $signedItem.Length -le 0 -or $signedItem.Length -gt 268435456) {
        throw "[$Stage] Signed HAP input is linked, empty, or oversized."
    }
    $temp = $script:PrivateTemp
    $chain = Join-Path $temp 'verified-chain.cer'
    $profile = Join-Path $temp 'verified-profile.p7b'
    $sdkReport = Join-Path $temp 'sdk-profile-report.json'
    $javaCmd = Get-Command java.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $javaCmd) { $javaCmd = Get-Command java -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1 }
    if (-not $javaCmd) { throw "[$Stage] Java is required to invoke the official SDK verification tool." }

    Invoke-SdkProcess $javaCmd.Source @('-jar',$Inputs.jar,'verify-app','-inFile',$SignedInput,'-outCertChain',$chain,'-outProfile',$profile) "${Stage}:verify-app"
    foreach ($output in @($chain,$profile)) {
        if (-not (Test-Path -LiteralPath $output -PathType Leaf) -or (Get-Item -LiteralPath $output).Length -le 0) {
            throw "[$Stage] Official SDK verify-app did not produce its required certificate/profile output."
        }
    }
    Invoke-SdkProcess $javaCmd.Source @('-jar',$Inputs.jar,'verify-profile','-inFile',$profile,'-outFile',$sdkReport) "${Stage}:verify-profile"
    if (-not (Test-Path -LiteralPath $sdkReport -PathType Leaf) -or (Get-Item -LiteralPath $sdkReport).Length -le 0) {
        throw "[$Stage] Official SDK verify-profile did not produce a report."
    }

    Set-BridgeStage "$($Stage)-cms"
    Add-Type -AssemblyName System.Security.Cryptography.Pkcs
    $cms = [Security.Cryptography.Pkcs.SignedCms]::new()
    try {
        $cms.Decode([IO.File]::ReadAllBytes($profile))
        $cms.CheckSignature($true)
        $profileText = [Text.Encoding]::UTF8.GetString($cms.ContentInfo.Content)
        if ([Text.Encoding]::UTF8.GetByteCount($profileText) -gt 1048576) { throw "[$Stage] Verified CMS profile content is oversized." }
        try { $profileObject = $profileText | ConvertFrom-Json }
        catch { throw "[$Stage] Verified CMS profile content is not JSON." }
        if (-not $profileObject -or $profileObject.type -cne 'debug' -or
            $profileObject.'bundle-info'.'bundle-name' -cne $TestBundle) {
            throw "[$Stage] Verified CMS content is not the test-bundle debug profile."
        }
    } catch {
        if ($_.Exception.Message.StartsWith("[$Stage]",[StringComparison]::Ordinal)) { throw }
        throw "[$Stage] SignedCms decoding or cryptographic signature verification failed."
    }

    $chainBytes = [IO.File]::ReadAllBytes($chain)
    $chainText = [Text.Encoding]::ASCII.GetString($chainBytes)
    $pem = [regex]::Match($chainText,'(?s)-----BEGIN CERTIFICATE-----\s*(?<der>[A-Za-z0-9+/=\s]+?)\s*-----END CERTIFICATE-----')
    if ($pem.Success) {
        try { $leafBytes = [Convert]::FromBase64String(($pem.Groups['der'].Value -replace '\s','')) }
        catch { throw "[$Stage] SDK certificate chain contains an invalid PEM leaf." }
    } else { $leafBytes = $chainBytes }
    try { $leaf = [Security.Cryptography.X509Certificates.X509Certificate2]::new($leafBytes) }
    catch { throw "[$Stage] SDK certificate-chain output is not a leaf X.509 certificate." }
    try {
        $profileHash = Get-Sha256 $profile
        $certHash = Get-ByteSha256 $leaf.RawData
        $metadata = [ordered]@{
            profileSha256=$profileHash
            profile=$profileObject
            certificate=[ordered]@{
                sha256=$certHash
                notBefore=([DateTimeOffset]::new($leaf.NotBefore.ToUniversalTime())).ToUnixTimeSeconds()
                notAfter=([DateTimeOffset]::new($leaf.NotAfter.ToUniversalTime())).ToUnixTimeSeconds()
                algorithm=$leaf.PublicKey.Oid.Value
            }
        }
        $metadataPath = Join-Path $temp 'verified-policy-metadata.json'
        [IO.File]::WriteAllText($metadataPath,($metadata | ConvertTo-Json -Depth 32),[Text.UTF8Encoding]::new($false))
        $policy = Invoke-PythonJson @(
            'profile','--metadata',$metadataPath,
            '--profile-pin',$env:NF_HARMONY_TEST_PROFILE_SHA256,
            '--cert-pin',$env:NF_HARMONY_TEST_CERT_SHA256
        ) "${Stage}:profile-policy"
        if ($policy.policyOnly -ne $true -or $policy.sdkVerificationRequired -ne $true -or
            [string]$policy.bundleName -cne $TestBundle -or [string]$policy.profileType -cne 'debug' -or
            $policy.deviceTested -ne $false -or [int64]$policy.registeredDeviceCount -le 0 -or
            [string]$policy.profileSha256 -cne $profileHash -or [string]$policy.certificateSha256 -cne $certHash -or
            [string]$policy.registeredDeviceSetSha256 -notmatch '\A[0-9a-f]{64}\z') {
            throw "[$Stage] Python profile policy did not confirm the SDK-verified debug profile and pinned signer."
        }
        return @{ policy=$policy; profileHash=$profileHash; certHash=$certHash }
    } finally { $leaf.Dispose(); [Array]::Clear($chainBytes,0,$chainBytes.Length) }
}

function Clear-SigningEnvironment {
    foreach ($name in @('NF_HARMONY_TEST_KEYSTORE_B64','NF_HARMONY_TEST_CERTIFICATE_B64','NF_HARMONY_TEST_PROFILE_B64',
        'NF_HARMONY_TEST_KEY_ALIAS','NF_HARMONY_TEST_KEYSTORE_PASSWORD','NF_HARMONY_TEST_KEY_PASSWORD')) {
        [Environment]::SetEnvironmentVariable($name,$null)
    }
}

function Read-SigningCredentials {
    $keystore = [Environment]::GetEnvironmentVariable('NF_HARMONY_TEST_KEYSTORE_B64')
    $certificate = [Environment]::GetEnvironmentVariable('NF_HARMONY_TEST_CERTIFICATE_B64')
    $profile = [Environment]::GetEnvironmentVariable('NF_HARMONY_TEST_PROFILE_B64')
    $alias = [Environment]::GetEnvironmentVariable('NF_HARMONY_TEST_KEY_ALIAS')
    $storePassword = [Environment]::GetEnvironmentVariable('NF_HARMONY_TEST_KEYSTORE_PASSWORD')
    $keyPassword = [Environment]::GetEnvironmentVariable('NF_HARMONY_TEST_KEY_PASSWORD')
    if ([string]::IsNullOrEmpty($alias) -or $alias.Length -gt 256 -or $alias -match '[\x00-\x1F\x7F]' -or
        [string]::IsNullOrEmpty($storePassword) -or $storePassword.Length -gt 4096 -or $storePassword.Contains([char]0) -or
        [string]::IsNullOrEmpty($keyPassword) -or $keyPassword.Length -gt 4096 -or $keyPassword.Contains([char]0)) {
        throw '[secrets] Required alias or password input is absent or outside its allowed size.'
    }
    $encodedInputs = @(
        [pscustomobject]@{ Value=$keystore; MaxBytes=1048576 }
        [pscustomobject]@{ Value=$certificate; MaxBytes=262144 }
        [pscustomobject]@{ Value=$profile; MaxBytes=2097152 }
    )
    foreach ($entry in $encodedInputs) {
        if ([string]::IsNullOrEmpty([string]$entry.Value) -or $entry.Value.Length -gt ([int][Math]::Ceiling($entry.MaxBytes * 4.0 / 3.0) + 8192)) {
            throw '[secrets] A required encoded signing input is absent or oversized.'
        }
    }
    return @{
        alias=$alias; storePassword=$storePassword; keyPassword=$keyPassword
        keystoreB64=$keystore; certificateB64=$certificate; profileB64=$profile
    }
}

function Invoke-SignAndVerify($Inputs, $credentials) {
    Set-BridgeStage 'unsigned-input'
    $unsignedPath = if ($UnsignedHap) { [IO.Path]::GetFullPath($UnsignedHap) } else { Join-Path $script:DistDir 'unsigned.hap' }
    $intermediatePath = if ($IntermediateManifest) { [IO.Path]::GetFullPath($IntermediateManifest) } else { Join-Path $script:DistDir 'intermediate.json' }
    $unsignedPath = Resolve-ExistingRealPath $unsignedPath 'unsigned-input'
    $intermediatePath = Resolve-ExistingRealPath $intermediatePath 'intermediate-input'
    Assert-OutsideCheckout $unsignedPath 'unsigned-input'
    Assert-OutsideCheckout $intermediatePath 'intermediate-input'
    $identity = Assert-IntermediateIdentity $unsignedPath $intermediatePath $Inputs
    Assert-WorkspacePath $script:DistDir 'signed-output'
    if (Test-Path -LiteralPath $script:DistDir) {
        $dirItem = Get-Item -LiteralPath $script:DistDir -Force
        if (-not $dirItem.PSIsContainer -or ($dirItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or
            @(Get-ChildItem -LiteralPath $script:DistDir -Force).Count -ne 0) {
            throw '[output] dist-harmony-test must be an empty output directory for SignVerify.'
        }
    } else { [void][IO.Directory]::CreateDirectory($script:DistDir); $script:DistCreated = $true }

    Set-PrivateTempDirectory
    try {
        $storePath = Join-Path $script:PrivateTemp 'signing-keystore.p12'
        $certPath = Join-Path $script:PrivateTemp 'application-cert.cer'
        $profilePath = Join-Path $script:PrivateTemp 'debug-profile.p7b'
        $signedPath = Join-Path $script:PrivateTemp 'signed-test.hap'
        Decode-SecretFile $credentials.keystoreB64 $storePath 1048576
        Decode-SecretFile $credentials.certificateB64 $certPath 262144
        Decode-SecretFile $credentials.profileB64 $profilePath 2097152
        $credentials.keystoreB64 = $null
        $credentials.certificateB64 = $null
        $credentials.profileB64 = $null
        $javaCmd = Get-Command java.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $javaCmd) { $javaCmd = Get-Command java -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1 }
        if (-not $javaCmd) { throw '[sign:localSign] Java is required for the official SDK signing tool.' }
        $signArgs = @(
            '-jar',$Inputs.jar,'sign-app','-mode','localSign','-signAlg','SHA256withECDSA',
            '-keyAlias',$credentials.alias,'-appCertFile',$certPath,'-profileFile',$profilePath,'-profileSigned','1',
            '-inFile',$unsignedPath,'-keystoreFile',$storePath,'-outFile',$signedPath,
            '-keyPwd',$credentials.keyPassword,'-keystorePwd',$credentials.storePassword,'-signCode','1'
        )
        Invoke-SdkProcess $javaCmd.Source $signArgs 'sign:localSign' 600
        if (-not (Test-Path -LiteralPath $signedPath -PathType Leaf) -or (Get-Item -LiteralPath $signedPath).Length -le 0) {
            throw '[sign:localSign] Official SDK did not produce a signed HAP.'
        }
        $verified = New-VerifiedSignatureMetadata $signedPath $Inputs 'signed-hap'
        $finalName = "NarraFork-Connector-$($identity.version)-harmony-test-arm64-app-development.hap"
        $finalPath = Join-Path $script:DistDir $finalName
        $manifestPath = Join-Path $script:DistDir "NarraFork-Connector-$($identity.version)-harmony-test-arm64-app-development-build.json"
        if ((Test-Path -LiteralPath $finalPath) -or (Test-Path -LiteralPath $manifestPath)) {
            throw '[output] A final artifact with this version already exists; refusing to overwrite it.'
        }
        $script:OwnedFinalHap = $finalPath
        [IO.File]::Copy($signedPath,$finalPath,$false)
        $payload = Invoke-PayloadAudit $finalPath $Inputs.notice 'signed-payload'
        if ([string]$payload.bundleName -cne $TestBundle -or [string]$payload.version -cne [string]$identity.version -or
            [int64]$payload.versionCode -ne [int64]$identity.versionCode -or
            [string]$payload.noticeSha256 -cne ([string]$Inputs.inventory.noticeSha256).ToLowerInvariant() -or
            [string]$payload.sha256 -cne (Get-Sha256 $signedPath)) {
            throw '[signed-payload] Signed HAP content, identity, notices, or checksum validation failed.'
        }
        Set-BridgeStage 'signed-manifest'
        $policy = $verified.policy
        $record = [ordered]@{
            schemaVersion=1; sdkSignatureVerified=$true; signing='development-device-scoped'
            sourceCommit=$env:GITHUB_SHA.ToLowerInvariant(); runId=$env:GITHUB_RUN_ID; runAttempt=$env:GITHUB_RUN_ATTEMPT
            bundleName=$payload.bundleName; version=$payload.version; versionCode=$payload.versionCode; abi='arm64-v8a'
            hapSha256=$payload.sha256; bytes=$payload.bytes; profileSha256=$policy.profileSha256
            certificateSha256=$policy.certificateSha256; registeredDeviceCount=$policy.registeredDeviceCount
            registeredDeviceSetSha256=$policy.registeredDeviceSetSha256; deviceTested=$false
        }
        $script:OwnedManifest = $manifestPath
        [IO.File]::WriteAllText($manifestPath,($record | ConvertTo-Json -Depth 12),[Text.UTF8Encoding]::new($false))
    } finally {
        $signArgs = $null
        if ($credentials) {
            $credentials.keystoreB64=$null; $credentials.certificateB64=$null; $credentials.profileB64=$null
            $credentials.alias=$null; $credentials.storePassword=$null; $credentials.keyPassword=$null
        }
        Remove-PrivateTempDirectory
    }
    Set-BridgeStage 'github-output'
    $outputFile = Resolve-ExistingRealPath $env:GITHUB_OUTPUT 'github-output'
    $runnerTemp = Resolve-ExistingRealPath $env:RUNNER_TEMP 'runner-temp'
    Assert-OutsideCheckout $outputFile 'github-output'
    if (-not (Test-PathInside $outputFile $runnerTemp)) { throw '[github-output] GITHUB_OUTPUT must be inside RUNNER_TEMP.' }
    $outputValues = @($finalName,$finalPath,[IO.Path]::GetFileName($manifestPath),$manifestPath)
    foreach ($value in $outputValues) {
        if ([string]$value -match '[\r\n]') { throw '[github-output] Output values contain invalid line breaks.' }
    }
    $outputLines = "hap_name=$($outputValues[0])`nhap_path=$($outputValues[1])`nmanifest_name=$($outputValues[2])`nmanifest_path=$($outputValues[3])`n"
    [IO.File]::AppendAllText($outputFile,$outputLines,[Text.UTF8Encoding]::new($false))
    $script:SignSuccess = $true
    Write-Output "SDK-verified development HAP: $finalPath (device-tested: false)."
}

function Invoke-Verify([string]$InputHap, $Inputs) {
    Set-BridgeStage 'verify-input'
    if ([string]::IsNullOrWhiteSpace($InputHap)) { throw '[verify] -SignedHap must identify a real signed test HAP.' }
    $inputPath = Resolve-ExistingRealPath $InputHap 'signed-input'
    Assert-OutsideCheckout $inputPath 'signed-input'
    Set-PrivateTempDirectory
    try {
        $verified = New-VerifiedSignatureMetadata $inputPath $Inputs 'verify'
        $payload = Invoke-PayloadAudit $inputPath $Inputs.notice 'verify-payload'
        if ([string]$payload.bundleName -cne $TestBundle -or [string]$payload.noticeSha256 -cne ([string]$Inputs.inventory.noticeSha256).ToLowerInvariant()) {
            throw '[verify] Signed HAP is not the configured test bundle with catalog-pinned notices.'
        }
        $resultJson = [ordered]@{
            sdkSignatureVerified=$true; bundleName=$payload.bundleName; version=$payload.version
            versionCode=$payload.versionCode; sha256=$payload.sha256; bytes=$payload.bytes
            profileSha256=$verified.policy.profileSha256; certificateSha256=$verified.policy.certificateSha256
            registeredDeviceCount=$verified.policy.registeredDeviceCount
            registeredDeviceSetSha256=$verified.policy.registeredDeviceSetSha256; deviceTested=$false
        } | ConvertTo-Json -Depth 8
    } finally { Remove-PrivateTempDirectory }
    Write-Output $resultJson
}

try {
    $script:Python = Get-Python
    if (-not (Test-Path -LiteralPath $script:PythonCli -PathType Leaf)) { throw '[python] ci_harmony_test.py is missing from this checkout.' }
    if ($Mode -eq 'Preflight') {
        $preflight = Invoke-PythonJson @('preflight') 'preflight'
        $preflight | ConvertTo-Json -Depth 12
        return
    }
    if ($Mode -eq 'Verify' -and -not $SignedHap) { throw '[verify] Supply -SignedHap with the real signed test HAP.' }
    Set-BridgeStage 'context'
    Assert-ConfiguredCiContext
    if ($Mode -eq 'SignVerify') {
        Set-BridgeStage 'signing-secrets'
        $script:SigningCredentials = Read-SigningCredentials
        Clear-SigningEnvironment
    }
    Set-BridgeStage 'checkout'
    Assert-CleanOwnedCheckout -RequireHarmonyLock:($Mode -eq 'BuildUnsigned')
    Push-Location $Repo
    $script:LocationPushed = $true
    $inputs = Get-TestInputs
    switch ($Mode) {
        'BuildUnsigned' { Invoke-BuildUnsigned $inputs }
        'SignVerify' { Invoke-SignAndVerify $inputs $script:SigningCredentials }
        'Verify' { Invoke-Verify $SignedHap $inputs }
    }
} catch {
    $report = $script:FailureReport
    if ([string]::IsNullOrWhiteSpace($report)) { $report = "[$($script:CurrentStage)] Bridge failed; no successful artifact was accepted." }
    Write-Error $report
    exit 1
} finally {
    if ($Mode -eq 'SignVerify') {
        Clear-SigningEnvironment
        if ($script:SigningCredentials) {
            $script:SigningCredentials.keystoreB64=$null; $script:SigningCredentials.certificateB64=$null; $script:SigningCredentials.profileB64=$null
            $script:SigningCredentials.alias=$null; $script:SigningCredentials.storePassword=$null; $script:SigningCredentials.keyPassword=$null
            $script:SigningCredentials=$null
        }
    }
    $tempCleanupFailed = $false
    if ($script:PrivateTempOwned) {
        try { Remove-PrivateTempDirectory }
        catch { $tempCleanupFailed = $true }
    }
    if ($Mode -eq 'SignVerify' -and -not $script:SignSuccess) {
        if ($script:OwnedManifest -and (Test-Path -LiteralPath $script:OwnedManifest)) { Remove-Item -LiteralPath $script:OwnedManifest -Force -ErrorAction SilentlyContinue }
        if ($script:OwnedFinalHap -and (Test-Path -LiteralPath $script:OwnedFinalHap)) { Remove-Item -LiteralPath $script:OwnedFinalHap -Force -ErrorAction SilentlyContinue }
        if ($script:DistCreated -and (Test-Path -LiteralPath $script:DistDir) -and @(Get-ChildItem -LiteralPath $script:DistDir -Force).Count -eq 0) {
            Remove-Item -LiteralPath $script:DistDir -Force -ErrorAction SilentlyContinue
        }
    }
    if ($Mode -eq 'BuildUnsigned' -and -not $script:BuildSuccess) {
        if ($script:OwnedIntermediate -and (Test-Path -LiteralPath (Join-Path $script:DistDir 'intermediate.json'))) { Remove-Item -LiteralPath (Join-Path $script:DistDir 'intermediate.json') -Force -ErrorAction SilentlyContinue }
        if ($script:OwnedUnsigned -and (Test-Path -LiteralPath (Join-Path $script:DistDir 'unsigned.hap'))) { Remove-Item -LiteralPath (Join-Path $script:DistDir 'unsigned.hap') -Force -ErrorAction SilentlyContinue }
        if ($script:DistCreated -and (Test-Path -LiteralPath $script:DistDir) -and @(Get-ChildItem -LiteralPath $script:DistDir -Force).Count -eq 0) {
            Remove-Item -LiteralPath $script:DistDir -Force -ErrorAction SilentlyContinue
        }
    }
    if ($script:LocationPushed) { Pop-Location }
    if ($tempCleanupFailed) { Write-Error $script:FailureReport }
}
