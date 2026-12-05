# QuickShareClone (WinUI 3 + Rust)

免登入、支援即時傳輸速度顯示的 Windows 原生 Google 快速分享（Quick Share）仿製工具，相容 Android 原生快速分享協定。

## 功能特色

* **免 Google 帳號登入**：啟動即可使用，所有設定與已配對裝置皆儲存在本機 `%LOCALAPPDATA%\QuickShareClone\config.json`。
* **即時傳輸速度與剩餘時間**：傳輸過程中即時顯示 `MB/s` 與預估剩餘時間（ETA）。
* **三種接收模式**：
  * **已配對過的裝置**：僅接受曾配對信任的裝置，並自動接收不需重複點擊確認。
  * **所有人**：對區域網路內所有裝置開放接收。
  * **10 分鐘所有人**：暫時開放所有人 10 分鐘（顯示即時倒數），超時後自動退回「已配對過的裝置」。
* **原生協定相容**：
  * mDNS（`_FC9F5ED42C8A._tcp.local.`）探索與廣播
  * Windows BLE `0xFEF3`（Nearby Fast Initiation）廣播
  * UKEY2（ECDH P-256 + HKDF-SHA256）與 D2D `SecureMessage`（AES-256-CBC + HMAC-SHA256）加密傳輸
  * 2 MB `BufWriter` 緩衝寫入，實測區網接收可達 100+ MB/s

## 專案架構

* `core/`：Rust 傳輸核心（編譯為 `quickshare_core.dll`，透過 C-ABI FFI 供前端呼叫）
* `app/`：WinUI 3 (C# / Windows App SDK) 原生介面

## 建置需求

* Windows 10 / 11 (x64)
* [Rust toolchain](https://rustup.rs/)（含 MSVC Build Tools）
* [.NET 8+ SDK](https://dotnet.microsoft.com/) 與 Windows App SDK

## 編譯與打包

### 方式一：一鍵測試、建置並打包 ZIP
```powershell
.\scripts\build-release.ps1
```
完成後會在 `dist\QuickShareClone-win-x64.zip` 產生可攜式發行包（內含 `QuickShareClone.App.exe`、`quickshare_core.dll` 與防火牆設定腳本）。

### 方式二：手動分步編譯
```powershell
# 1. 測試並編譯 Rust 核心 DLL
cargo test --manifest-path core\Cargo.toml
cargo build --release --manifest-path core\Cargo.toml
Copy-Item core\target\release\quickshare_core.dll app\quickshare_core.dll -Force

# 2. 編譯 WinUI 3 應用程式
dotnet restore app\QuickShareClone.App.csproj -r win-x64
dotnet build app\QuickShareClone.App.csproj --no-restore -c Release -p:Platform=x64
```

也可以直接從本倉庫的 **[Releases 發行版本](https://github.com/zarakiz/QuickShare-WinUI3-Rust/releases)** 下載最新打包好的 `QuickShareClone-win-x64.zip`（解壓縮後執行 `QuickShareClone.App.exe`）。

## 注意事項與防火牆設定

1. 手機與電腦需處於**同一個區域網路（Wi-Fi）**，且建議開啟電腦藍牙以獲得最佳探索體驗。
2. 首次執行時請允許 Windows Defender 防火牆放行 `QuickShareClone.App.exe` 的連入連線（或以系統管理員執行 `scripts\setup-firewall.ps1` 一鍵放行），否則手機端會無法連入電腦 TCP 連接埠。
3. 無法與官方版快速分享同時執行，兩者共用 mDNS 與藍牙廣播會互相衝突，可能導致手機找不到電腦，請先關閉原版。
4. 若需開啟底層封包除錯日誌，可直接於程式右上角「**設定 → 偵錯模式**」切換開關，日誌會寫入 `%LOCALAPPDATA%\QuickShareClone\debug.log`。
