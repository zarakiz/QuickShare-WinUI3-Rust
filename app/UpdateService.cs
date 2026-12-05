using System.Diagnostics;
using System.IO.Compression;
using System.Net.Http;
using System.Text;
using System.Text.Json;

namespace QuickShareClone.App;

public sealed class UpdateCheckResult
{
    public bool HasUpdate { get; init; }
    public string LatestVersion { get; init; } = "";
    public string? DownloadUrl { get; init; }
    public string? ReleaseNotes { get; init; }
    public string? Error { get; init; }
}

public static class UpdateService
{
    public const string CurrentVersion = "0.3.0";
    private const string LatestReleaseApiUrl = "https://api.github.com/repos/zarakiz/QuickShare-WinUI3-Rust/releases/latest";

    private static readonly HttpClient Http = CreateHttpClient();

    private static HttpClient CreateHttpClient()
    {
        var client = new HttpClient { Timeout = TimeSpan.FromSeconds(15) };
        client.DefaultRequestHeaders.UserAgent.ParseAdd($"QuickShareClone/{CurrentVersion}");
        client.DefaultRequestHeaders.Accept.ParseAdd("application/vnd.github+json");
        return client;
    }

    public static async Task<UpdateCheckResult> CheckForUpdatesAsync()
    {
        try
        {
            using var resp = await Http.GetAsync(LatestReleaseApiUrl);
            if (!resp.IsSuccessStatusCode)
            {
                return new UpdateCheckResult { Error = $"檢查更新失敗 (HTTP {(int)resp.StatusCode})" };
            }

            var json = await resp.Content.ReadAsStringAsync();
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;

            string tag = root.TryGetProperty("tag_name", out var tagEl) ? tagEl.GetString() ?? "" : "";
            string cleanLatest = tag.TrimStart('v', 'V');
            string? notes = root.TryGetProperty("body", out var bodyEl) ? bodyEl.GetString() : null;

            string? zipUrl = null;
            if (root.TryGetProperty("assets", out var assetsEl) && assetsEl.ValueKind == JsonValueKind.Array)
            {
                foreach (var asset in assetsEl.EnumerateArray())
                {
                    string? name = asset.TryGetProperty("name", out var nEl) ? nEl.GetString() : null;
                    string? url = asset.TryGetProperty("browser_download_url", out var uEl) ? uEl.GetString() : null;
                    if (!string.IsNullOrEmpty(name) && name.EndsWith(".zip", StringComparison.OrdinalIgnoreCase) && !string.IsNullOrEmpty(url))
                    {
                        zipUrl = url;
                        break;
                    }
                }
            }

            bool hasUpdate = IsNewerVersion(cleanLatest, CurrentVersion) && !string.IsNullOrEmpty(zipUrl);
            return new UpdateCheckResult
            {
                HasUpdate = hasUpdate,
                LatestVersion = string.IsNullOrEmpty(cleanLatest) ? tag : cleanLatest,
                DownloadUrl = zipUrl,
                ReleaseNotes = notes
            };
        }
        catch (Exception ex)
        {
            return new UpdateCheckResult { Error = $"檢查更新失敗：{ex.Message}" };
        }
    }

    private static bool IsNewerVersion(string latest, string current)
    {
        if (Version.TryParse(latest, out var latestVer) && Version.TryParse(current, out var currentVer))
        {
            return latestVer > currentVer;
        }
        return false;
    }

    public static async Task<string?> DownloadAndLaunchUpdaterAsync(string zipUrl, Action<string> reportStatus)
    {
        try
        {
            string tempRoot = Path.Combine(Path.GetTempPath(), "QuickShareCloneUpdate");
            if (Directory.Exists(tempRoot))
            {
                Directory.Delete(tempRoot, recursive: true);
            }
            Directory.CreateDirectory(tempRoot);

            string zipPath = Path.Combine(tempRoot, "update.zip");
            string extractDir = Path.Combine(tempRoot, "extracted");

            reportStatus("正在下載更新檔案...");
            using (var dlClient = new HttpClient { Timeout = TimeSpan.FromMinutes(5) })
            {
                dlClient.DefaultRequestHeaders.UserAgent.ParseAdd($"QuickShareClone/{CurrentVersion}");
                using var stream = await dlClient.GetStreamAsync(zipUrl);
                using var fs = File.Create(zipPath);
                await stream.CopyToAsync(fs);
            }

            reportStatus("正在解壓縮更新...");
            ZipFile.ExtractToDirectory(zipPath, extractDir, overwriteFiles: true);

            // Handle both flat zip and single-nested-folder zip
            string sourceDir = extractDir;
            string exeName = "QuickShareClone.App.exe";
            if (!File.Exists(Path.Combine(sourceDir, exeName)))
            {
                var subExe = Directory.GetFiles(extractDir, exeName, SearchOption.AllDirectories).FirstOrDefault();
                if (subExe != null)
                {
                    sourceDir = Path.GetDirectoryName(subExe)!;
                }
            }

            string targetDir = AppContext.BaseDirectory.TrimEnd('\\', '/');
            int pid = Environment.ProcessId;
            string scriptPath = Path.Combine(tempRoot, "apply_update.ps1");

            string script = $@"
$ErrorActionPreference = 'SilentlyContinue'
$pidToWait = {pid}
for ($i = 0; $i -lt 30; $i++) {{
    if (-not (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue)) {{ break }}
    Start-Sleep -Milliseconds 300
}}
Start-Sleep -Milliseconds 400
Copy-Item -Path '{EscapePs(sourceDir)}\*' -Destination '{EscapePs(targetDir)}' -Recurse -Force
Start-Process -FilePath '{EscapePs(Path.Combine(targetDir, exeName))}'
Start-Sleep -Seconds 1
Remove-Item -Path '{EscapePs(tempRoot)}' -Recurse -Force
";
            await File.WriteAllTextAsync(scriptPath, script, Encoding.UTF8);

            reportStatus("正在套用更新並重新啟動...");
            Process.Start(new ProcessStartInfo
            {
                FileName = "powershell.exe",
                Arguments = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{scriptPath}\"",
                UseShellExecute = false,
                CreateNoWindow = true
            });

            return null;
        }
        catch (Exception ex)
        {
            return $"更新失敗：{ex.Message}";
        }
    }

    private static string EscapePs(string path) => path.Replace("'", "''");
}
