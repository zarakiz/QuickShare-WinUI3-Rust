using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Win32;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Json;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage.Pickers;
using WinRT.Interop;

namespace QuickShareClone.App;

public sealed partial class MainWindow : Window
{
    private readonly NativeCore.StateCallback _callbackDelegate;
    private readonly List<string> _stagedPaths = new();
    private EngineSnapshot? _lastSnapshot;
    private bool _suppressVisEvent;
    private string? _activeTransferId;
    private bool _transferDismissed;

    public MainWindow()
    {
        InitializeComponent();
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);

        _callbackDelegate = OnEngineStateChanged;
        NativeCore.qs_init(_callbackDelegate);

        Closed += (_, _) => NativeCore.qs_shutdown();

        var initial = NativeCore.GetSnapshot();
        if (initial != null)
        {
            ApplySnapshot(initial);
        }
    }

    private void OnEngineStateChanged(IntPtr jsonPtr)
    {
        if (jsonPtr == IntPtr.Zero) return;
        string? json = Marshal.PtrToStringUTF8(jsonPtr);
        if (json == null) return;

        var snap = NativeCore.ParseSnapshot(json);
        if (snap == null) return;

        DispatcherQueue.TryEnqueue(() => ApplySnapshot(snap));
    }

    private void ApplySnapshot(EngineSnapshot snap)
    {
        _lastSnapshot = snap;
        DeviceNameText.Text = snap.DeviceName;

        _suppressVisEvent = true;
        switch (snap.Mode)
        {
            case VisibilityMode.PairedDevices:
                ModePairedRadio.IsChecked = true;
                CountdownBadge.Visibility = Visibility.Collapsed;
                IdleStatusSubtitle.Text = "僅限已配對過的裝置可與您分享";
                break;
            case VisibilityMode.Everyone:
                ModeEveryoneRadio.IsChecked = true;
                CountdownBadge.Visibility = Visibility.Collapsed;
                IdleStatusSubtitle.Text = "附近所有人皆可看到您並傳送檔案";
                break;
            case VisibilityMode.EveryoneTenMinutes:
                ModeTenMinRadio.IsChecked = true;
                CountdownBadge.Visibility = Visibility.Visible;
                CountdownText.Text = $"剩餘 {NativeCore.FormatDuration(snap.RemainingTenMinSeconds)}";
                IdleStatusSubtitle.Text = $"附近所有人可暫時與您分享（剩餘 {NativeCore.FormatDuration(snap.RemainingTenMinSeconds)}）";
                break;
        }
        _suppressVisEvent = false;

        NearbyDevicesList.ItemsSource = snap.NearbyDevices;
        NoDevicesText.Visibility = snap.NearbyDevices.Count == 0 ? Visibility.Visible : Visibility.Collapsed;

        PairedDevicesList.ItemsSource = snap.PairedDevices;
        NoPairedText.Visibility = snap.PairedDevices.Count == 0 ? Visibility.Visible : Visibility.Collapsed;

        _suppressVisEvent = true;
        DebugModeToggle.IsOn = snap.DebugLogging;
        AutoStartToggle.IsOn = IsAutoStartEnabled();
        _suppressVisEvent = false;

        UpdateTransferUI(snap.ActiveTransfer);
    }

    private void UpdateTransferUI(TransferSnapshot? t)
    {
        if (t == null || (_transferDismissed && t.TransferId == _activeTransferId))
        {
            IdleStatusPanel.Visibility = Visibility.Visible;
            ApprovalPanel.Visibility = Visibility.Collapsed;
            TransferPanel.Visibility = Visibility.Collapsed;
            return;
        }

        if (t.TransferId != _activeTransferId)
        {
            _activeTransferId = t.TransferId;
            _transferDismissed = false;
        }

        if (t.Direction == "incoming" && t.Status == "waiting_for_pin_acceptance")
        {
            IdleStatusPanel.Visibility = Visibility.Collapsed;
            ApprovalPanel.Visibility = Visibility.Visible;
            TransferPanel.Visibility = Visibility.Collapsed;

            ApprovalPeerText.Text = $"來自 {t.PeerName}";
            ApprovalSummaryText.Text = $"{t.TotalFiles} 個檔案 ({NativeCore.FormatBytes(t.TotalBytes)})";
            ApprovalPinText.Text = t.PinCode;
            return;
        }

        IdleStatusPanel.Visibility = Visibility.Collapsed;
        ApprovalPanel.Visibility = Visibility.Collapsed;
        TransferPanel.Visibility = Visibility.Visible;

        TransferPinBadge.Text = $"PIN {t.PinCode}";
        TransferPeerText.Text = t.Direction == "incoming" ? $"寄件者：{t.PeerName}" : $"收件者：{t.PeerName}";
        TransferFileText.Text = $"{t.CurrentFile} ({t.FilesDone}/{t.TotalFiles})";

        double pct = t.TotalBytes > 0 ? (double)t.BytesTransferred * 100.0 / t.TotalBytes : 0;
        TransferProgressBar.Value = Math.Clamp(pct, 0, 100);
        TransferBytesText.Text = $"{NativeCore.FormatBytes(t.BytesTransferred)} / {NativeCore.FormatBytes(t.TotalBytes)} ({pct:F0}%)";
        TransferSpeedText.Text = NativeCore.FormatSpeed(t.SpeedBps);

        bool isFinished = t.Status is "completed" or "declined" or "cancelled" or "failed";
        CancelTransferBtn.Visibility = isFinished ? Visibility.Collapsed : Visibility.Visible;
        DoneTransferBtn.Visibility = isFinished ? Visibility.Visible : Visibility.Collapsed;
        OpenFolderBtn.Visibility = (t.Status == "completed" && t.Direction == "incoming") ? Visibility.Visible : Visibility.Collapsed;

        TransferTitleText.Text = t.Status switch
        {
            "connecting" => "正在連線...",
            "waiting_for_pin_acceptance" => "等待對方確認...",
            "transferring" => t.Direction == "incoming" ? "正在接收檔案..." : "正在傳送檔案...",
            "completed" => t.Direction == "incoming" ? "接收完成" : "傳送完成",
            "declined" => "對方已拒絕接收",
            "cancelled" => "已取消傳輸",
            "failed" => "傳輸失敗",
            _ => "處理中..."
        };

        TransferEtaText.Text = t.Status switch
        {
            "transferring" when t.EtaSeconds > 0 => $"預估剩餘時間：{NativeCore.FormatDuration(t.EtaSeconds)}",
            "transferring" => "預估剩餘時間：計算中...",
            "failed" when !string.IsNullOrEmpty(t.ErrorMessage) => t.ErrorMessage,
            _ => ""
        };
    }

    private void VisMode_Checked(object sender, RoutedEventArgs e)
    {
        if (_suppressVisEvent) return;
        if (sender is RadioButton rb && byte.TryParse(rb.Tag?.ToString(), out byte mode))
        {
            NativeCore.qs_set_visibility(mode);
        }
    }

    private void AcceptBtn_Click(object sender, RoutedEventArgs e)
    {
        if (_activeTransferId != null)
        {
            NativeCore.qs_accept_transfer(_activeTransferId, PairDeviceCheck.IsChecked == true);
        }
    }

    private void DeclineBtn_Click(object sender, RoutedEventArgs e)
    {
        if (_activeTransferId != null)
        {
            NativeCore.qs_decline_transfer(_activeTransferId);
        }
    }

    private void CancelTransferBtn_Click(object sender, RoutedEventArgs e)
    {
        if (_activeTransferId != null)
        {
            NativeCore.qs_cancel_transfer(_activeTransferId);
        }
    }

    private void DoneTransferBtn_Click(object sender, RoutedEventArgs e)
    {
        _transferDismissed = true;
        UpdateTransferUI(_lastSnapshot?.ActiveTransfer);
    }

    private void OpenFolderBtn_Click(object sender, RoutedEventArgs e)
    {
        var dir = _lastSnapshot?.ActiveTransfer?.SavedDir ?? _lastSnapshot?.SaveDir;
        if (!string.IsNullOrEmpty(dir) && Directory.Exists(dir))
        {
            Process.Start(new ProcessStartInfo("explorer.exe", dir) { UseShellExecute = true });
        }
    }

    private void DropZone_DragOver(object sender, DragEventArgs e)
    {
        if (e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            e.AcceptedOperation = DataPackageOperation.Copy;
        }
    }

    private async void DropZone_Drop(object sender, DragEventArgs e)
    {
        if (e.DataView.Contains(StandardDataFormats.StorageItems))
        {
            var items = await e.DataView.GetStorageItemsAsync();
            foreach (var item in items)
            {
                if (!string.IsNullOrEmpty(item.Path) && !_stagedPaths.Contains(item.Path))
                {
                    _stagedPaths.Add(item.Path);
                }
            }
            RefreshStagedBar();
        }
    }

    private async void PickFilesBtn_Click(object sender, RoutedEventArgs e)
    {
        var picker = new FileOpenPicker();
        picker.FileTypeFilter.Add("*");
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
        var files = await picker.PickMultipleFilesAsync();
        foreach (var f in files)
        {
            if (!_stagedPaths.Contains(f.Path))
            {
                _stagedPaths.Add(f.Path);
            }
        }
        RefreshStagedBar();
    }

    private async void PickFolderBtn_Click(object sender, RoutedEventArgs e)
    {
        var picker = new FolderPicker();
        picker.FileTypeFilter.Add("*");
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
        var folder = await picker.PickSingleFolderAsync();
        if (folder != null && !_stagedPaths.Contains(folder.Path))
        {
            _stagedPaths.Add(folder.Path);
        }
        RefreshStagedBar();
    }

    private void ClearStagedBtn_Click(object sender, RoutedEventArgs e)
    {
        _stagedPaths.Clear();
        RefreshStagedBar();
    }

    private void RefreshStagedBar()
    {
        if (_stagedPaths.Count == 0)
        {
            StagedFilesBar.Visibility = Visibility.Collapsed;
            return;
        }
        StagedFilesBar.Visibility = Visibility.Visible;
        StagedSummaryText.Text = $"已選取 {_stagedPaths.Count} 個項目（點擊下方裝置即可傳送）";
        StagedDetailText.Text = string.Join(", ", _stagedPaths.Select(Path.GetFileName));
    }

    private async void NearbyDevicesList_ItemClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is not NearbyDevice dev) return;
        if (_stagedPaths.Count == 0)
        {
            var dialog = new ContentDialog
            {
                Title = "請先選取檔案",
                Content = "請先拖放檔案或點擊「選取檔案 / 資料夾」，再選擇要傳送的目標裝置。",
                CloseButtonText = "確定",
                XamlRoot = Content.XamlRoot
            };
            await dialog.ShowAsync();
            return;
        }

        var json = JsonSerializer.Serialize(_stagedPaths);
        NativeCore.qs_send_files(dev.Id, json);
    }

    private void SettingsBtn_Click(object sender, RoutedEventArgs e)
    {
        if (_lastSnapshot != null)
        {
            SettingsDeviceNameBox.Text = _lastSnapshot.DeviceName;
            SettingsSaveDirBox.Text = _lastSnapshot.SaveDir;
        }
        SettingsOverlay.Visibility = Visibility.Visible;
    }

    private void CloseSettingsBtn_Click(object sender, RoutedEventArgs e)
    {
        SettingsOverlay.Visibility = Visibility.Collapsed;
    }

    private void SaveDeviceNameBtn_Click(object sender, RoutedEventArgs e)
    {
        NativeCore.qs_set_device_name(SettingsDeviceNameBox.Text);
    }

    private async void ChangeSaveDirBtn_Click(object sender, RoutedEventArgs e)
    {
        var picker = new FolderPicker();
        picker.FileTypeFilter.Add("*");
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
        var folder = await picker.PickSingleFolderAsync();
        if (folder != null)
        {
            NativeCore.qs_set_save_dir(folder.Path);
            SettingsSaveDirBox.Text = folder.Path;
        }
    }

    private void RemovePairedBtn_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button btn && btn.Tag is string id)
        {
            NativeCore.qs_remove_paired_device(id);
        }
    }

    private void DebugModeToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_suppressVisEvent) return;
        NativeCore.qs_set_debug_logging(DebugModeToggle.IsOn);
    }

    private const string RunKeyPath = @"Software\Microsoft\Windows\CurrentVersion\Run";
    private const string AppRunValueName = "QuickShareClone";

    private static bool IsAutoStartEnabled()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunKeyPath, false);
            return key?.GetValue(AppRunValueName) is string val && !string.IsNullOrEmpty(val);
        }
        catch
        {
            return false;
        }
    }

    private void AutoStartToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_suppressVisEvent) return;
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunKeyPath, true);
            if (key == null) return;
            if (AutoStartToggle.IsOn)
            {
                var exePath = Environment.ProcessPath;
                if (!string.IsNullOrEmpty(exePath))
                {
                    key.SetValue(AppRunValueName, $"\"{exePath}\"");
                }
            }
            else
            {
                key.DeleteValue(AppRunValueName, false);
            }
        }
        catch
        {
            // Ignore registry errors gracefully
        }
    }
}
