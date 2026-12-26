# Stage the exact reviewed UI inventory from this checkout into the production HAP.
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$Checker = Join-Path $PSScriptRoot 'ui_assets.py'
$Python = $null
foreach ($name in @('python.exe','python3.exe','python','python3')) {
    $command = Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($command) { $Python = $command.Source; break }
}
if (-not $Python) { throw '[ui-assets] Python 3 is required to stage reviewed Harmony UI assets.' }
& $Python -B $Checker --stage
if ($LASTEXITCODE -ne 0) { throw '[ui-assets] Safe UI asset staging failed.' }
