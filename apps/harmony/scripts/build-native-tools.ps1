# Shared, read-only discovery. Never inspect project signing configuration or key material.
$ErrorActionPreference = 'Stop'
$Harmony = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$Repo = [IO.Path]::GetFullPath((Join-Path $Harmony '../..'))
$TargetTriple = 'aarch64-unknown-linux-ohos'
function Get-Sdk {
    if (-not $env:DEVECO_SDK_HOME) { throw '[sdk] Set DEVECO_SDK_HOME to the licensed DevEco sdk directory (not a public OpenHarmony NDK).' }
    $sdk = Join-Path $env:DEVECO_SDK_HOME 'default'
    $metadata = @('sdk-pkg.json','sdk-package.json') | ForEach-Object { Join-Path $sdk $_ } | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $metadata) { throw '[sdk] Missing default SDK package metadata in DEVECO_SDK_HOME.' }
    $d = (Get-Content -LiteralPath $metadata -Raw | ConvertFrom-Json).data
    if ($d.displayName -notmatch 'HarmonyOS' -or $d.displayName -match 'OpenHarmony' -or
        (@($d.apiVersion,$d.platformVersion) -notcontains '26.0.0' -and [string]$d.apiVersion -ne '26') -or
        (@($d.releaseType,$d.stage) -notcontains 'Release') -or -not (Test-Path -LiteralPath (Join-Path $sdk 'hms') -PathType Container)) {
        throw '[sdk] The installed SDK is not a commercial HarmonyOS 26.0.0 Release suite.'
    }
    # Huawei HarmonyOS 7.0.0(26) Release compatibility table; a child's tool version alone is not a suite identity.
    $pairs = @{'821'='6.26.4'; '851'='6.26.8'; '865'='6.26.9'}
    $suite = [regex]::Match([string]$d.version,'^(?:7\.0\.0|26\.0\.0)\.(821|851|865)$')
    if (-not $suite.Success) { throw '[sdk] Installed suite build has no reviewed 26.0.0 release tool pairing.' }
    $script:NfExpectedHvigor = $pairs[$suite.Groups[1].Value]
    $ndk = Join-Path $sdk 'openharmony/native'
    $required = @('llvm/bin/clang.exe','llvm/bin/clang++.exe','llvm/bin/llvm-ar.exe','llvm/bin/llvm-nm.exe','build/cmake/ohos.toolchain.cmake','sysroot/usr/include/napi/native_api.h','sysroot/usr/include/uv.h',
        'sysroot/usr/include/network/netstack/net_ssl/net_ssl_c.h','sysroot/usr/include/network/netstack/net_ssl/net_ssl_c_type.h','sysroot/usr/lib/aarch64-linux-ohos/libnet_ssl.so')
    foreach ($f in $required) { if (-not (Test-Path -LiteralPath (Join-Path $ndk $f) -PathType Leaf)) { throw "[ndk] Missing $f from the licensed suite." } }
    Write-Host "[sdk] Commercial SDK $($d.platformVersion) / $($d.version) Release; arm64 NDK present."
    return $ndk
}
function Get-RustTools {
    $match = [regex]::Match((Get-Content -LiteralPath (Join-Path $Repo 'rust-toolchain.toml') -Raw), '(?m)^\s*channel\s*=\s*"(\d+\.\d+\.\d+)"')
    if (-not $match.Success) { throw '[rust] Root rust-toolchain.toml must pin a release.' }
    $pin = $match.Groups[1].Value
    $rustc = (Get-Command rustc.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if (-not $rustc) {
        foreach ($candidate in @(".m0-tools/rust-gnu-$pin/toolchain/bin/rustc.exe",'.m0-tools/rust/bin/rustc.exe')) {
            $p = Join-Path $Repo $candidate; if (Test-Path -LiteralPath $p) { $rustc = $p; break }
        }
    }
    if (-not $rustc) { throw "[rust] Install rustc/cargo $pin and target $TargetTriple." }
    $cargo = Join-Path (Split-Path -Parent $rustc) 'cargo.exe'
    $pattern = '^\w+ ' + [regex]::Escape($pin) + '(?: |$)'
    if ((& $rustc -V) -notmatch $pattern -or (& $cargo -V) -notmatch $pattern) { throw "[rust] rustc and cargo must both match the root pin $pin." }
    $libdir = & $rustc --print target-libdir --target $TargetTriple
    if ($LASTEXITCODE -ne 0 -or -not $libdir -or -not (Get-ChildItem -LiteralPath $libdir -Filter 'libstd-*.rlib' -ErrorAction SilentlyContinue | Select-Object -First 1)) {
        throw "[rust] rustc/cargo $pin present, target std missing. Provision rustup target add $TargetTriple --toolchain $pin (or the equivalent verified component)."
    }
    Write-Host "[rust] rustc/cargo $pin with $TargetTriple std."
    return @{ rustc = $rustc; cargo = $cargo; pin = $pin }
}
function Get-HapTools {
    $tools = @{}
    $versions = @{ node='24\.14\.1'; ohpm='26\.0\.0\.630'; hvigorw='6\.26\.(4|8|9)' }
    if ($script:NfExpectedHvigor) { $versions.hvigorw = [regex]::Escape($script:NfExpectedHvigor) }
    foreach ($name in @('node','ohpm','hvigorw')) {
        $command = Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $command) { throw "[hvigor] Missing suite $name on PATH. Require Node 24.14.1, ohpm 26.0.0.630, Hvigor 6.26.4/.8/.9." }
        $out = (& $command.Source --version | Out-String).Trim()
        if ($LASTEXITCODE -ne 0 -or $out -notmatch ('(?<![0-9.])' + $versions[$name] + '(?![0-9.])')) { throw "[hvigor] $name version does not match the commercial 26.0.0 release tool matrix." }
        $tools[$name] = $command.Source
        Write-Host "[hvigor] $name $($Matches[0])"
    }
    return $tools
}
function Get-VerifyTools {
    $root = Join-Path $env:DEVECO_SDK_HOME 'default'
    $jar = @('openharmony/toolchains/lib/hap-sign-tool.jar','hms/toolchains/lib/hap-sign-tool.jar') | ForEach-Object { Join-Path $root $_ } | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    $java = (Get-Command java -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if (-not $jar -or -not $java) { throw '[verification] SDK hap-sign-tool.jar and a matching JRE java on PATH are required.' }
    return @{ java = $java; jar = $jar }
}
