<#
.SYNOPSIS
  Build WindCAD for Windows x64: an installer (.msi) and a portable zip, both with Git inside.

.DESCRIPTION
  Applies the WindCAD name and icon to the checkout (brand.py, which rewrites files in place, so
  run this on a clean checkout), builds with packaging/windows/package.ps1, downloads a pinned
  MinGit (Git for Windows' small build) into the app's git folder, and packs both.

  Needs what package.ps1 needs, plus Python 3 and WiX v5 (dotnet tool install --global wix --version 5.0.2).
  Output: dist/windcad.
#>
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path

# The Git that ships inside WindCAD. To update it, change all three from a Git for Windows release.
$GitTag = 'v2.56.1.windows.2'
$GitVersion = '2.56.1.2'
$GitSha256 = 'e9a9cad9be796c049d2bf709aadb728d85615011675b8e0c67548bda66f30d28'

python (Join-Path $PSScriptRoot 'brand.py')
if ($LASTEXITCODE -ne 0) { throw 'brand.py failed' }
& (Join-Path $Root 'packaging\windows\package.ps1') -Arch x64 -Phase stage

$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root 'target' }
$Stage = Join-Path $TargetDir 'windows-package\x64'
$Work = Join-Path $TargetDir 'windcad'
$App = Join-Path $Work 'WindCAD'
$Dist = Join-Path $Root 'dist\windcad'
Remove-Item -Recurse -Force $Work, $Dist -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $App, $Dist | Out-Null

Copy-Item (Join-Path $Stage 'solidcraft.exe'), (Join-Path $Stage 'solidcraft-cli.exe') $App
foreach ($f in 'LICENSE-MIT', 'LICENSE-APACHE', 'LICENSE-BRAND', 'NOTICE', 'ATTRIBUTION.md', 'THIRD-PARTY-LICENSES.txt') {
  Copy-Item (Join-Path $Root $f) $App
}
(Get-Content -Raw (Join-Path $PSScriptRoot 'README-WindCAD.txt')).Replace('@GIT_VERSION@', $GitVersion).Replace('@GIT_TAG@', $GitTag) |
  Set-Content (Join-Path $App 'README-WindCAD.txt')

$GitZip = Join-Path $Work "MinGit-$GitVersion-64-bit.zip"
Invoke-WebRequest "https://github.com/git-for-windows/git/releases/download/$GitTag/MinGit-$GitVersion-64-bit.zip" -OutFile $GitZip
$hash = (Get-FileHash -Algorithm SHA256 $GitZip).Hash
if ($hash -ne $GitSha256) { throw "MinGit download has SHA-256 $hash, expected $GitSha256" }
Expand-Archive $GitZip -DestinationPath (Join-Path $App 'git')

$Version = (Get-Item (Join-Path $App 'solidcraft.exe')).VersionInfo.ProductVersion
if (-not $Version) { throw 'solidcraft.exe has no version' }
$Msi = Join-Path $Dist "WindCAD-$Version-windows-x64.msi"
wix build (Join-Path $PSScriptRoot 'windcad.wxs') -arch x64 -d "Version=$(($Version -split '-')[0])" `
  -d "AppDir=$App" -d "Icon=$(Join-Path $PSScriptRoot 'windcad.ico')" -o $Msi
if ($LASTEXITCODE -ne 0) { throw 'wix build failed' }
Remove-Item -Force -ErrorAction SilentlyContinue ([IO.Path]::ChangeExtension($Msi, '.wixpdb'))
Compress-Archive -Path $App -DestinationPath (Join-Path $Dist "WindCAD-$Version-windows-x64-portable.zip")
Get-ChildItem $Dist | Format-Table Name, Length
