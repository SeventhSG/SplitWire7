# Builds SplitWire7 into .\dist (64-bit app plus 32 and 64-bit hooks).
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

cargo build --release -p sw7-app -p sw7-hook -p sw7-inject
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo build --release -p sw7-hook -p sw7-inject --target i686-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\SplitWire7.exe                    dist\SplitWire7.exe -Force
Copy-Item target\release\sw7hook.dll                          dist\sw7hook64.dll -Force
Copy-Item target\release\sw7-inject.exe                       dist\sw7-inject64.exe -Force
Copy-Item target\i686-pc-windows-msvc\release\sw7hook.dll     dist\sw7hook32.dll -Force
Copy-Item target\i686-pc-windows-msvc\release\sw7-inject.exe  dist\sw7-inject32.exe -Force
Get-ChildItem dist | Format-Table Name, Length
