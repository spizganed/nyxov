# msix.ps1 <version> <folder with the programs> <output folder> [-Test]: the Microsoft Store package.
# The Store signs it. -Test: a publisher that Windows takes without a signature
# (as admin: Add-AppxPackage -AllowUnsigned -Path <file>).
param([Parameter(Mandatory)][string]$Version, [Parameter(Mandatory)][string]$Stage, [Parameter(Mandatory)][string]$Out, [switch]$Test)
$ErrorActionPreference = "Stop"
if ($Version -notmatch '^(\d+)\.(\d+)\.(\d+)$') { throw "no Store package for version $Version" }
# The first number of a Store version cannot be 0, so it is ours plus one: 0.3.7 is 1.3.7.
$store = "$([int]$matches[1] + 1).$($matches[2]).$($matches[3]).0"
$src = Join-Path $PSScriptRoot "..\packaging\windows"
$dir = Join-Path ([IO.Path]::GetTempPath()) "nyxov-msix"
if (Test-Path $dir) { Remove-Item $dir -Recurse -Force }
New-Item -ItemType Directory -Path $dir, $Out -Force | Out-Null
Copy-Item "$Stage\*" $dir -Recurse
Copy-Item "$src\Assets" $dir -Recurse
$xml = (Get-Content -Raw "$src\AppxManifest.xml").Replace('@VERSION@', $store)
if ($Test) { $xml = $xml -replace 'Publisher="[^"]*"', 'Publisher="CN=NyxovTest, OID.2.25.311729368913984317654407730594956997722=1"' }
[IO.File]::WriteAllText("$dir\AppxManifest.xml", $xml)
$makeappx = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\makeappx.exe" | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (-not $makeappx) { throw "makeappx.exe not found (Windows SDK)" }
$file = Join-Path $Out "Nyxov-$Version-store.msix"
& $makeappx.FullName pack /o /d $dir /p $file | Select-Object -Last 1
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Remove-Item $dir -Recurse -Force
