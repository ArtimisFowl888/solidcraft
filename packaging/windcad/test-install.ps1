<#
.SYNOPSIS
  Install the WindCAD MSI from dist/windcad, check the Git that came with it, and uninstall it.

.DESCRIPTION
  For a test machine or CI: it installs and then removes WindCAD for the current user. The File > Team
  tests are compiled into the installed folder and run with no other Git on the PATH, so they can only
  pass with the bundled one.
#>
$ErrorActionPreference = 'Stop'
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$Msi = (Get-ChildItem (Join-Path $Root 'dist\windcad\*.msi') | Select-Object -First 1).FullName
if (-not $Msi) { throw 'no MSI in dist\windcad: run build.ps1 first' }
$App = Join-Path $env:LOCALAPPDATA 'Programs\WindCAD'
$Shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\WindCAD.lnk'

function Invoke-Msiexec([string] $Action) {
  $log = Join-Path $env:TEMP 'windcad-msi.log'
  $p = Start-Process msiexec -ArgumentList $Action, "`"$Msi`"", '/qn', '/l*v', "`"$log`"" -Wait -PassThru
  if ($p.ExitCode -ne 0) {
    Get-Content $log -Tail 60
    throw "msiexec $Action failed with exit code $($p.ExitCode)"
  }
}
function Assert-Native([string] $What) { if ($LASTEXITCODE -ne 0) { throw "$What failed with exit code $LASTEXITCODE" } }

Invoke-Msiexec '/i'
foreach ($f in 'solidcraft.exe', 'solidcraft-cli.exe', 'git\cmd\git.exe', 'git\LICENSE.txt', 'LICENSE-BRAND', 'ATTRIBUTION.md', 'README-WindCAD.txt') {
  if (-not (Test-Path (Join-Path $App $f))) { throw "not installed: $f" }
}
if (-not (Test-Path $Shortcut)) { throw 'no Start menu shortcut' }

$Test = Join-Path $App 'team_git_test.exe'
rustc --edition 2024 --test (Join-Path $Root 'crates\ui-egui\src\team_git.rs') -o $Test
Assert-Native 'compiling the Team tests'
$oldPath = $env:PATH
try {
  $env:PATH = (($oldPath -split ';') | Where-Object { $_ -and -not (Test-Path (Join-Path $_ 'git.exe')) }) -join ';'
  if (Get-Command git -ErrorAction SilentlyContinue) { throw 'another git is still on the PATH' }
  & $Test
  Assert-Native 'the Team tests with the bundled Git'
  $git = Join-Path $App 'git\cmd\git.exe'
  & $git --version
  Assert-Native 'git --version'
  # The sign-in window for a Git server comes from Git Credential Manager.
  & $git credential-manager --version
  Assert-Native 'git credential-manager --version'
  & $git ls-remote https://github.com/git-for-windows/git.git HEAD
  Assert-Native 'an HTTPS connection with the bundled Git'
} finally {
  $env:PATH = $oldPath
}
Remove-Item -Force (Join-Path $App 'team_git_test*')

Invoke-Msiexec '/x'
if (Test-Path (Join-Path $App 'solidcraft.exe')) { throw 'uninstall left the app behind' }
if (Test-Path $Shortcut) { throw 'uninstall left the Start menu shortcut' }
Write-Output 'ok: installed, tested the bundled Git, and uninstalled'
