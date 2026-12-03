using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace QuickShareClone.App;

public enum VisibilityMode
{
    PairedDevices = 0,
    Everyone = 1,
    EveryoneTenMinutes = 2
}

public sealed class PairedDevice
{
    [JsonPropertyName("id")] public string Id { get; set; } = "";
    [JsonPropertyName("name")] public string Name { get; set; } = "";
    [JsonPropertyName("public_key_hex")] public string PublicKeyHex { get; set; } = "";
    [JsonPropertyName("paired_at_unix")] public ulong PairedAtUnix { get; set; }
    [JsonPropertyName("mac_address")] public string MacAddress { get; set; } = "";
    [JsonPropertyName("last_ip")] public string LastIp { get; set; } = "";

    public string Subtitle => string.IsNullOrEmpty(MacAddress) ? Id : $"{MacAddress} ({LastIp})";
}

public sealed class NearbyDevice
{
    [JsonPropertyName("id")] public string Id { get; set; } = "";
    [JsonPropertyName("name")] public string Name { get; set; } = "";
    [JsonPropertyName("device_type")] public string DeviceType { get; set; } = "desktop";
    [JsonPropertyName("ip")] public string Ip { get; set; } = "";
    [JsonPropertyName("port")] public ushort Port { get; set; }
    [JsonPropertyName("visibility")] public byte Visibility { get; set; }
    [JsonPropertyName("is_paired")] public bool IsPaired { get; set; }
}

public sealed class TransferSnapshot
{
    [JsonPropertyName("transfer_id")] public string TransferId { get; set; } = "";
    [JsonPropertyName("direction")] public string Direction { get; set; } = "";
    [JsonPropertyName("status")] public string Status { get; set; } = "";
    [JsonPropertyName("peer_id")] public string PeerId { get; set; } = "";
    [JsonPropertyName("peer_name")] public string PeerName { get; set; } = "";
    [JsonPropertyName("is_paired")] public bool IsPaired { get; set; }
    [JsonPropertyName("pin_code")] public string PinCode { get; set; } = "";
    [JsonPropertyName("files_done")] public int FilesDone { get; set; }
    [JsonPropertyName("total_files")] public int TotalFiles { get; set; }
    [JsonPropertyName("current_file")] public string CurrentFile { get; set; } = "";
    [JsonPropertyName("bytes_transferred")] public ulong BytesTransferred { get; set; }
    [JsonPropertyName("total_bytes")] public ulong TotalBytes { get; set; }
    [JsonPropertyName("speed_bps")] public double SpeedBps { get; set; }
    [JsonPropertyName("eta_seconds")] public ulong EtaSeconds { get; set; }
    [JsonPropertyName("error_message")] public string? ErrorMessage { get; set; }
    [JsonPropertyName("saved_dir")] public string? SavedDir { get; set; }
}

public sealed class EngineSnapshot
{
    [JsonPropertyName("device_id")] public string DeviceId { get; set; } = "";
    [JsonPropertyName("device_name")] public string DeviceName { get; set; } = "";
    [JsonPropertyName("save_dir")] public string SaveDir { get; set; } = "";
    [JsonPropertyName("visibility_mode")] public string VisibilityModeRaw { get; set; } = "paired_devices";
    [JsonPropertyName("remaining_ten_min_seconds")] public ulong RemainingTenMinSeconds { get; set; }
    [JsonPropertyName("debug_logging")] public bool DebugLogging { get; set; }
    [JsonPropertyName("paired_devices")] public List<PairedDevice> PairedDevices { get; set; } = new();
    [JsonPropertyName("nearby_devices")] public List<NearbyDevice> NearbyDevices { get; set; } = new();
    [JsonPropertyName("active_transfer")] public TransferSnapshot? ActiveTransfer { get; set; }

    public VisibilityMode Mode => VisibilityModeRaw switch
    {
        "everyone" => VisibilityMode.Everyone,
        "everyone_ten_minutes" => VisibilityMode.EveryoneTenMinutes,
        _ => VisibilityMode.PairedDevices
    };
}

public static class NativeCore
{
    private const string DllName = "quickshare_core.dll";

    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    public delegate void StateCallback(IntPtr jsonPtr);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_init(StateCallback? callback);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern void qs_shutdown();

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr qs_get_state_json();

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern void qs_free_string(IntPtr s);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_set_visibility(byte mode);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_set_device_name([MarshalAs(UnmanagedType.LPUTF8Str)] string name);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_set_save_dir([MarshalAs(UnmanagedType.LPUTF8Str)] string path);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_set_debug_logging(bool enabled);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_remove_paired_device([MarshalAs(UnmanagedType.LPUTF8Str)] string deviceId);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_send_files(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string targetDeviceId,
        [MarshalAs(UnmanagedType.LPUTF8Str)] string pathsJson);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_accept_transfer(
        [MarshalAs(UnmanagedType.LPUTF8Str)] string transferId,
        bool pairDevice);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_decline_transfer([MarshalAs(UnmanagedType.LPUTF8Str)] string transferId);

    [DllImport(DllName, CallingConvention = CallingConvention.Cdecl)]
    public static extern bool qs_cancel_transfer([MarshalAs(UnmanagedType.LPUTF8Str)] string transferId);

    public static EngineSnapshot? ParseSnapshot(string json)
    {
        try
        {
            return JsonSerializer.Deserialize<EngineSnapshot>(json);
        }
        catch
        {
            return null;
        }
    }

    public static EngineSnapshot? GetSnapshot()
    {
        IntPtr ptr = qs_get_state_json();
        if (ptr == IntPtr.Zero) return null;
        try
        {
            string? json = Marshal.PtrToStringUTF8(ptr);
            return json is null ? null : ParseSnapshot(json);
        }
        finally
        {
            qs_free_string(ptr);
        }
    }

    public static string FormatBytes(ulong bytes)
    {
        string[] units = { "B", "KB", "MB", "GB", "TB" };
        double val = bytes;
        int idx = 0;
        while (val >= 1024 && idx < units.Length - 1)
        {
            val /= 1024;
            idx++;
        }
        return idx == 0 ? $"{bytes} B" : $"{val:F1} {units[idx]}";
    }

    public static string FormatSpeed(double bps)
    {
        if (bps <= 0) return "0.0 MB/s";
        string[] units = { "B/s", "KB/s", "MB/s", "GB/s" };
        double val = bps;
        int idx = 0;
        while (val >= 1024 && idx < units.Length - 1)
        {
            val /= 1024;
            idx++;
        }
        return $"{val:F1} {units[idx]}";
    }

    public static string FormatDuration(ulong seconds)
    {
        var ts = TimeSpan.FromSeconds(seconds);
        return ts.TotalHours >= 1
            ? $"{(int)ts.TotalHours}:{ts.Minutes:D2}:{ts.Seconds:D2}"
            : $"{ts.Minutes:D2}:{ts.Seconds:D2}";
    }
}
