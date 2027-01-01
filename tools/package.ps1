# Builds the release files into dist\. Needs Inno Setup 7 (portable is fine) in tools\vendor\inno.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$ver = '0.1.0-alpha'
Push-Location $root
try {
    cargo build --locked --release --bin clippa
    if ($LASTEXITCODE) { throw 'build failed' }
    New-Item -ItemType Directory -Force dist | Out-Null
    & tools\vendor\inno\ISCC.exe /Q installer\clippa.iss
    if ($LASTEXITCODE) { throw 'installer failed' }
    Copy-Item target\release\clippa.exe "dist\Clippa-$ver-portable-x64.exe"
    $sums = Get-ChildItem dist\Clippa-$ver-*.exe | ForEach-Object { "$((Get-FileHash $_ -Algorithm SHA256).Hash.ToLower())  $($_.Name)" }
    [IO.File]::WriteAllText("$root\dist\SHA256SUMS.txt", ($sums -join "`n") + "`n")
    $sums
} finally { Pop-Location }
