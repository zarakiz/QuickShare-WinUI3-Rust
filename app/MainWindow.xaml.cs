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
    private readonly TrayIcon _trayIcon;
    private EngineSnapshot? _lastSnapshot;
    private bool _suppressVisEvent;
    private bool _reallyExit;

    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr hWnd);

    public MainWindow()
    {
        InitializeComponent();
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);

        var iconPath = Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico");
        if (File.Exists(iconPath))
        {
            AppWindow.SetIcon(iconPath);
        }

        _trayIcon = new TrayIcon(
            iconPath,
            onShow: () => DispatcherQueue.TryEnqueue(ShowAndActivate),
            onSetMode: mode => DispatcherQueue.TryEnqueue(() => NativeCore.qs_set_visibility((byte)mode)),
            onExit: () => DispatcherQueue.TryEnqueue(ExitApplication)
        );

        AppWindow.Closing += (_, args) =>
        {
            if (!_reallyExit)
            {
                args.Cancel = true;
                AppWindow.Hide();
            }
        };

        _callbackDelegate = OnEngineStateChanged;
        NativeCore.qs_init(_callbackDelegate);

        Closed += (_, _) =>
        {
            _trayIcon.Dispose();
            NativeCore.qs_shutdown();
        };

        var initial = NativeCore.GetSnapshot();
        if (initial != null)
        {
            ApplySnapshot(initial);
        }
    }

    private void ShowAndActivate()
    {
        AppWindow.Show();
        Activate();
        SetForegroundWindow(WindowNative.GetWindowHandle(this));
    }

    private void ExitApplication()
    {
        _reallyExit = true;
        _trayIcon.Dispose();
        NativeCore.qs_shutdown();
        Close();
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
        _trayIcon.SetCurrentMode(snap.Mode);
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
        AutoAcceptPairedToggle.IsOn = snap.AutoAcceptPaired;
        AutoStartToggle.IsOn = IsAutoStartEnabled();
        _suppressVisEvent = false;

        UpdateTransferUI(snap.Transfers);
    }

    private void UpdateTransferUI(List<TransferSnapshot> transfers)
    {
        if (transfers.Count == 0)
        {
            IdleStatusPanel.Visibility = Visibility.Visible;
            TransfersList.Visibility = Visibility.Collapsed;
            TransfersList.ItemsSource = null;
            return;
        }

        IdleStatusPanel.Visibility = Visibility.Collapsed;
        TransfersList.Visibility = Visibility.Visible;
        TransfersList.ItemsSource = transfers;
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
        if (sender is Button btn && btn.Tag is string id)
        {
            NativeCore.qs_accept_transfer(id, true);
        }
    }

    private void DeclineBtn_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button btn && btn.Tag is string id)
        {
            NativeCore.qs_decline_transfer(id);
        }
    }

    private void CancelTransferBtn_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button btn && btn.Tag is string id)
        {
            NativeCore.qs_cancel_transfer(id);
        }
    }

    private void DoneTransferBtn_Click(object sender, RoutedEventArgs e)
    {
        if (sender is Button btn && btn.Tag is string id)
        {
            NativeCore.qs_dismiss_transfer(id);
        }
    }

    private void OpenFolderBtn_Click(object sender, RoutedEventArgs e)
    {
        var dir = (sender as Button)?.Tag as string ?? _lastSnapshot?.SaveDir;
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

    private void AutoAcceptPairedToggle_Toggled(object sender, RoutedEventArgs e)
    {
        if (_suppressVisEvent) return;
        NativeCore.qs_set_auto_accept_paired(AutoAcceptPairedToggle.IsOn);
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
