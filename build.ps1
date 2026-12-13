# Builds SplitWire7 into .\dist (64-bit app plus 32 and 64-bit hooks).
# -Release also makes the installer, a portable zip and checksums in .\release
# (the installer needs Inno Setup 7).
param([switch]$Release)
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
Get-ChildItem dist -File | Format-Table Name, Length

if (-not $Release) { return }

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
$iscc = @("$env:LOCALAPPDATA\Programs\InnoSetup7\ISCC.exe",
          "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe",
          "$env:ProgramFiles\Inno Setup 7\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "Inno Setup 7 (ISCC.exe) not found" }

New-Item -ItemType Directory -Force release | Out-Null
Get-ChildItem release -File | Remove-Item
& $iscc /Q "/DAppVersion=$version" installer\SplitWire7.iss
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$stage = Join-Path release "SplitWire7-$version"
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item dist\SplitWire7.exe, dist\sw7hook64.dll, dist\sw7hook32.dll, dist\sw7-inject64.exe, dist\sw7-inject32.exe $stage
Copy-Item LICENSE (Join-Path $stage "LICENSE.txt")
Compress-Archive -Path $stage -DestinationPath "release\SplitWire7-$version-portable-x64.zip" -Force
Remove-Item $stage -Recurse -Force

# LF line endings, so `sha256sum -c` works on Linux and in Git Bash too.
$sums = Get-ChildItem release -File | Where-Object Name -ne SHA256SUMS.txt | ForEach-Object {
    "{0}  {1}" -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name
}
[IO.File]::WriteAllText((Join-Path $PWD "release\SHA256SUMS.txt"), ($sums -join "`n") + "`n")
Get-ChildItem release -File | Format-Table Name, Length
