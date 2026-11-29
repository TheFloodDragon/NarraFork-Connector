# Build a native x64 GNU developer candidate. Production NSIS uses the MSVC job.
[CmdletBinding()] param(
    [Parameter(Mandatory)][string] $RustBin,
    [Parameter(Mandatory)][string] $LlvmBin,
    [Parameter(Mandatory)][string] $CargoHome,
    [Parameter(Mandatory)][string] $TargetDir,
    [switch] $Offline,
    [switch] $RunNativeTests
)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
$rust=(Resolve-Path -LiteralPath $RustBin).Path
$llvm=(Resolve-Path -LiteralPath $LlvmBin).Path
$env:CARGO_HOME=(Resolve-Path -LiteralPath $CargoHome).Path
$target=[IO.Path]::GetFullPath($TargetDir)
$env:CARGO_TARGET_DIR=$target
$env:Path="$llvm;$rust;"+$env:Path
$env:RUSTC="$rust\rustc.exe"
$env:RUSTDOC="$rust\rustdoc.exe"
$env:CARGO_BUILD_JOBS='2'; $env:CARGO_INCREMENTAL='0'
$ld=(Join-Path $llvm 'ld.lld.exe').Replace('\','/')
$dt=(Join-Path $llvm 'llvm-dlltool.exe').Replace('\','/')
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=$ld
$env:CARGO_ENCODED_RUSTFLAGS=@("-Clinker=$ld",'-Clinker-flavor=ld.lld','-Clink-self-contained=yes',"-Cdlltool=$dt") -join [char]31
$env:CC='x86_64-w64-mingw32-clang'; $env:CXX='x86_64-w64-mingw32-clang++'
$env:AR='llvm-ar'; $env:RC='llvm-windres'; $env:WINDRES='x86_64-w64-mingw32-windres'
$identity=& $env:RUSTC -vV
if($LASTEXITCODE -ne 0 -or !($identity -ccontains 'host: x86_64-pc-windows-gnu')){throw 'Expected the native Windows x64 GNU Rust toolchain.'}
$manifest=Join-Path $PSScriptRoot 'Cargo.toml'
$flags=@('--locked','--release','--manifest-path',$manifest)
if($Offline){ $flags+='--offline' }
# No explicit --target: this applies the working linker to host build scripts too.
& "$rust\cargo.exe" build @flags
if($LASTEXITCODE -ne 0){exit $LASTEXITCODE}
$release=Join-Path $target 'release'
$loaders=@(Get-ChildItem -Path (Join-Path $release 'build\connector-windows\*\out\WebView2Loader.dll'),(Join-Path $release 'build\connector-windows-*\out\WebView2Loader.dll') -File -ErrorAction SilentlyContinue)
$valid=@($loaders | Where-Object { (Get-FileHash -LiteralPath $_.FullName).Hash -eq '86545B66CDB0603BC26B626FB9AD610CB6E71F28D468F5EA66DF23B03DDA96D5' })
if(!$valid.Count){throw 'Verified WebView2 x64 loader not found in the official host build output.'}
$loaderOut=Join-Path $release 'WebView2Loader.dll'
if(!(Test-Path -LiteralPath $loaderOut) -or (Get-FileHash -LiteralPath $loaderOut).Hash -ne (Get-FileHash -LiteralPath $valid[0].FullName).Hash){
    Copy-Item -LiteralPath $valid[0].FullName -Destination $loaderOut -Force
}
foreach($filename in @('connector-windows.exe','WebView2Loader.dll')){
    $f=Get-Item -LiteralPath (Join-Path $release $filename)
    [pscustomobject]@{Kind='unsigned-developer';File=$f.FullName;Bytes=$f.Length;SHA256=(Get-FileHash -LiteralPath $f.FullName).Hash}
}
if($RunNativeTests){
    $env:Path="$release;"+$env:Path
    & "$rust\cargo.exe" test @flags -- --include-ignored --test-threads=1
    if($LASTEXITCODE -ne 0){exit $LASTEXITCODE}
}
# Does not claim UI automation, successful web login, installed notifications or signing.
# Test with a separate ordinary user and a disposable profile using tests/manager-smoke.ps1.
# Do not run the application elevated as part of the build.
exit 0
