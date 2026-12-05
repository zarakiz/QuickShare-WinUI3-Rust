using System.Text.Json;
using System.Text.Json.Serialization;

namespace QuickShareClone.App;

[JsonConverter(typeof(JsonStringEnumConverter))]
public enum ReceiveBehavior
{
    ShowWindow = 0,
    FloatingWindow = 1,
    None = 2
}

public sealed class UiSettings
{
    public bool StartMinimizedToTray { get; set; }
    public ReceiveBehavior ReceiveBehavior { get; set; } = ReceiveBehavior.ShowWindow;
    public bool? IsDarkMode { get; set; }
    public bool AutoCheckUpdates { get; set; }
    public long LastUpdateCheckUnix { get; set; }
    public double FloatingOpacity { get; set; } = 0.95;
    public int? FloatingX { get; set; }
    public int? FloatingY { get; set; }

    public static string GetDataFolder()
    {
        return Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "QuickShareClone");
    }

    private static string SettingsPath => Path.Combine(GetDataFolder(), "ui_settings.json");

    public static UiSettings Load()
    {
        try
        {
            if (File.Exists(SettingsPath))
            {
                var json = File.ReadAllText(SettingsPath);
                var loaded = JsonSerializer.Deserialize<UiSettings>(json);
                if (loaded != null) return loaded;
            }
        }
        catch
        {
            // Fall back to defaults on corrupt or unreadable file
        }
        return new UiSettings();
    }

    public void Save()
    {
        try
        {
            var dir = GetDataFolder();
            Directory.CreateDirectory(dir);
            var json = JsonSerializer.Serialize(this, new JsonSerializerOptions { WriteIndented = true });
            File.WriteAllText(SettingsPath, json);
        }
        catch
        {
            // Ignore write errors gracefully
        }
    }
}
