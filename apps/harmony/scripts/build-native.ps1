# Windows PowerShell 5.1+. Does not install tools, change any signing setting, or start a device.
[CmdletBinding()] param([ValidateSet('Preflight','Build')][string]$Mode = 'Preflight')
. (Join-Path $PSScriptRoot 'build-native-tools.ps1')
Push-Location $Repo
try {
    $errors = @()
    try { $ndk = Get-Sdk } catch { $errors += $_.Exception.Message }
    try { $rust = Get-RustTools } catch { $errors += $_.Exception.Message }
    if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
    if ($Mode -eq 'Preflight') { Write-Host '[preflight] No compilation or signing performed.'; return }
    $bin = Join-Path $ndk 'llvm/bin'
    $sysroot = (Join-Path $ndk 'sysroot').Replace('\','/')
    $flags = "--target=aarch64-linux-ohos --sysroot=`"$sysroot`" -D__MUSL__ -fPIC"
    $targetDir = Join-Path $Harmony 'build/rust'
    $vars = @{
        RUSTC=$rust.rustc;
        CC_aarch64_unknown_linux_ohos=(Join-Path $bin 'clang.exe');
        CXX_aarch64_unknown_linux_ohos=(Join-Path $bin 'clang++.exe');
        AR_aarch64_unknown_linux_ohos=(Join-Path $bin 'llvm-ar.exe');
        CFLAGS_aarch64_unknown_linux_ohos=$flags; CXXFLAGS_aarch64_unknown_linux_ohos=$flags;
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER=(Join-Path $bin 'clang.exe');
        CARGO_ENCODED_RUSTFLAGS=(@('-C','link-arg=--target=aarch64-linux-ohos','-C',"link-arg=--sysroot=$sysroot",'-C','relocation-model=pic') -join [char]31)
    }
    $saved = @{}
    try {
        foreach ($k in $vars.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k,$vars[$k]) }
        # CMake links the platform TLS shim into libnf_host; do not link a second standalone Rust cdylib before that shim exists.
        & $rust.cargo rustc --locked --release --lib --crate-type staticlib -p connector-app --target $TargetTriple --target-dir $targetDir
        if ($LASTEXITCODE -ne 0) { throw '[compile:rust] Cargo failed; no HAP is ready.' }
    } finally { foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k,$saved[$k]) } }
    $archive = Join-Path $targetDir "$TargetTriple/release/libconnector_app.a"
    $nm = Join-Path $bin 'llvm-nm.exe'
    $required = @('nf_open','nf_open_with_proxy_key','nf_call','nf_call_native','nf_free','nf_close',
                  'nf_authenticate','nf_mfa','nf_restore','nf_cache_key','nf_session_copy',
                  'nf_startup_restore','nf_startup_authenticate','nf_credentials_saved','nf_cancel_auth',
                  'nf_auth_fence','nf_authenticate_guarded','nf_restore_guarded',
                  'nf_export_methods','nf_export_download','nf_reader_share_download',
                  'nf_download_start','nf_download_status','nf_download_cancel','nf_download_release','nf_download_commit')
    $names = @(& $nm --defined-only --extern-only --just-symbol-name $archive | Where-Object { $_ -cmatch '^nf_' })
    if ($LASTEXITCODE -ne 0) { throw '[compile:rust] Cannot inspect release archive.' }
    foreach ($name in $required) { if ($names -cnotcontains $name) { throw "[compile:rust] Missing ABI symbol: $name" } }
    Write-Host "[compile:rust] Verified $archive. No HAP or signature produced by this step."
} finally { Pop-Location }
