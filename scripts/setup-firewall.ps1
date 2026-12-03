# Run as Administrator to allow QuickShareClone through Windows Defender Firewall
$ErrorActionPreference = "Stop"
$exePath = Join-Path $PSScriptRoot "..\app\bin\x64\Release\net8.0-windows10.0.19041.0\QuickShareClone.App.exe"
if (-not (Test-Path $exePath)) {
    $exePath = Join-Path $PSScriptRoot "QuickShareClone.App.exe"
}
if (-not (Test-Path $exePath)) {
    Write-Error "找不到 QuickShareClone.App.exe，請先建置專案或將此腳本放在執行檔同目錄下。"
    exit 1
}
$resolved = (Resolve-Path $exePath).Path

$existing = Get-NetFirewallRule -DisplayName "QuickShareClone" -ErrorAction SilentlyContinue
if ($existing) {
    Remove-NetFirewallRule -DisplayName "QuickShareClone"
}
New-NetFirewallRule -DisplayName "QuickShareClone" `
    -Direction Inbound `
    -Program $resolved `
    -Action Allow `
    -Profile Private,Public | Out-Null

Write-Host "已成功新增 Windows 防火牆允許規則：$resolved" -ForegroundColor Green
