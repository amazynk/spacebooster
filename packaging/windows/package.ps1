# Builds Spacebooster's Windows packages into dist\:
#   Spacebooster-<version>-windows-x64.zip  (portable: spacebooster.exe, README)
#   Spacebooster-<version>-x64.msi          (when the WiX Toolset's `wix` is on PATH)
# Run from anywhere:  powershell -File packaging\windows\package.ps1 [-NoBuild] [-Version x.y.z]
# The MSI is unsigned; sign it (and the exe) with signtool for a release.
param([switch]$NoBuild, [string]$Version)
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
Set-Location $root
if (-not $Version) {
    $Version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
}
if (-not $NoBuild) {
    cargo build --release --locked -p spacebooster-cli
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
}
New-Item -ItemType Directory -Force dist | Out-Null
$name = "Spacebooster-$Version-windows-x64"
$stage = Join-Path target "package\$name"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item target\release\spacebooster.exe $stage
Copy-Item README.md $stage
$zip = "dist\$name.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path "$stage\*" -DestinationPath $zip
(Get-FileHash $zip -Algorithm SHA256).Hash.ToLower() + "  $name.zip" | Set-Content "$zip.sha256"
Write-Output $zip

if (Get-Command wix -ErrorAction SilentlyContinue) {
    $msi = "dist\Spacebooster-$Version-x64.msi"
    wix extension add -g WixToolset.Util.wixext | Out-Null
    wix build packaging\windows\spacebooster.wxs -arch x64 -ext WixToolset.Util.wixext `
        -d "Version=$Version" -d "BinDir=target\release" -o $msi
    if ($LASTEXITCODE -ne 0) { throw 'wix build failed' }
    Write-Output $msi
} else {
    Write-Warning 'wix not found: skipped the MSI (dotnet tool install --global wix)'
}
