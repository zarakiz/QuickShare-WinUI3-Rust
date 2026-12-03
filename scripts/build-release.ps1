$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path

Write-Host "[1/4] 執行 Rust 單元測試..." -ForegroundColor Cyan
cargo test --manifest-path "$root\core\Cargo.toml"

Write-Host "[2/4] 編譯 Rust Release DLL..." -ForegroundColor Cyan
cargo build --release --manifest-path "$root\core\Cargo.toml"
Copy-Item "$root\core\target\release\quickshare_core.dll" "$root\app\quickshare_core.dll" -Force

Write-Host "[3/4] 建置 WinUI 3 Release (x64)..." -ForegroundColor Cyan
dotnet restore "$root\app\QuickShareClone.App.csproj" -r win-x64
dotnet build "$root\app\QuickShareClone.App.csproj" --no-restore -c Release -p:Platform=x64

Write-Host "[4/4] 打包可攜式發行壓縮檔..." -ForegroundColor Cyan
$outDir = "$root\app\bin\x64\Release\net8.0-windows10.0.19041.0"
$distDir = "$root\dist"
New-Item -ItemType Directory -Path $distDir -Force | Out-Null
$zipPath = "$distDir\QuickShareClone-win-x64.zip"
if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
Copy-Item "$root\scripts\setup-firewall.ps1" "$outDir\setup-firewall.ps1" -Force
Compress-Archive -Path "$outDir\*" -DestinationPath $zipPath

Write-Host "打包完成：$zipPath" -ForegroundColor Green
