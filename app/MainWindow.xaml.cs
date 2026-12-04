using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Media;
using Microsoft.Win32;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Json;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage.Pickers;
using Windows.UI;
using WinRT.Interop;

namespace QuickShareClone.App;

public sealed partial class MainWindow : Window
{
    private readonly NativeCore.StateCallback _callbackDelegate;
    private readonly List<string> _stagedPaths = new();
    private readonly TrayIcon _trayIcon;
    private readonly UiSettings _uiSettings;
    private readonly HashSet<string> _notifiedIncomingIds = new();
    private readonly HashSet<string> _pendingNotifiedIds = new();
    private readonly HashSet<string> _dismissedFloatingIds = new();
    private FloatingTransferWindow? _floatingWindow;
    private EngineSnapshot? _lastSnapshot;
    private bool _isDarkMode;
    private bool _suppressVisEvent;
    private bool _reallyExit;

    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr hWnd);

    public MainWindow()
    {
        InitializeComponent();
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);

        AppWindow.Changed += (_, args) =>
        {
            if (args.DidSizeChange)
            {
                var size = AppWindow.Size;
                int w = Math.Max(420, size.Width);
                int h = Math.Max(460, size.Height);
                if (w != size.Width || h != size.Height)
                {
                    AppWindow.Resize(new Windows.Graphics.SizeInt32(w, h));
                }
            }
        };

        _uiSettings = UiSettings.Load();
        _suppressVisEvent = true;
        StartMinimizedCheckBox.IsChecked = _uiSettings.StartMinimizedToTray;
        SelectReceiveBehaviorItem(_uiSettings.ReceiveBehavior);
        _suppressVisEvent = false;

        _isDarkMode = _uiSettings.IsDarkMode ?? (Application.Current.RequestedTheme == ApplicationTheme.Dark);
        ApplyTheme(_isDarkMode);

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
            _floatingWindow?.ForceClose();
            _trayIcon.Dispose();
            NativeCore.qs_shutdown();
        };

        var initial = NativeCore.GetSnapshot();
        if (initial != null)
        {
            ApplySnapshot(initial);
        }
    }

    private void SelectReceiveBehaviorItem(ReceiveBehavior behavior)
    {
        string targetTag = behavior.ToString();
        foreach (var item in ReceiveBehaviorComboBox.Items)
        {
            if (item is ComboBoxItem cbi && cbi.Tag as string == targetTag)
            {
                ReceiveBehaviorComboBox.SelectedItem = cbi;
                return;
            }
        }
        ReceiveBehaviorComboBox.SelectedIndex = 0;
    }

    private void RootGrid_SizeChanged(object sender, SizeChangedEventArgs e)
    {
        bool isNarrow = e.NewSize.Width < 760;
        bool isShort = e.NewSize.Height < 560;

        if (isNarrow)
        {
            LeftColumnDef.Width = new GridLength(1, GridUnitType.Star);
            RightColumnDef.Width = new GridLength(0);
            TopRowDef.Height = GridLength.Auto;
            BottomRowDef.Height = GridLength.Auto;

            Grid.SetColumn(LeftColumnGrid, 0);
            Grid.SetRow(LeftColumnGrid, 0);
            Grid.SetColumn(RightColumnBorder, 0);
            Grid.SetRow(RightColumnBorder, 1);

            MainContentGrid.ColumnSpacing = 0;
            MainContentGrid.RowSpacing = 16;
            MainContentScroll.VerticalScrollBarVisibility = ScrollBarVisibility.Auto;
            StatusCardBorder.MinHeight = 220;
            RightColumnBorder.MinHeight = 320;
        }
        else
        {
            LeftColumnDef.Width = new GridLength(340);
            RightColumnDef.Width = new GridLength(1, GridUnitType.Star);
            TopRowDef.Height = new GridLength(1, GridUnitType.Star);
            BottomRowDef.Height = new GridLength(0);

            Grid.SetColumn(LeftColumnGrid, 0);
            Grid.SetRow(LeftColumnGrid, 0);
            Grid.SetColumn(RightColumnBorder, 1);
            Grid.SetRow(RightColumnBorder, 0);

            MainContentGrid.ColumnSpacing = 20;
            MainContentGrid.RowSpacing = 0;
            MainContentScroll.VerticalScrollBarVisibility = isShort ? ScrollBarVisibility.Auto : ScrollBarVisibility.Disabled;
            StatusCardBorder.MinHeight = isShort ? 220 : 0;
            RightColumnBorder.MinHeight = isShort ? 340 : 0;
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
        _floatingWindow?.ForceClose();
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
            _floatingWindow?.HideFloating();
            return;
        }

        IdleStatusPanel.Visibility = Visibility.Collapsed;
        TransfersList.Visibility = Visibility.Visible;
        TransfersList.ItemsSource = transfers;

        HandleIncomingTransferBehavior(transfers);
    }

    private void HandleIncomingTransferBehavior(List<TransferSnapshot> transfers)
    {
        var incoming = transfers.Where(t => t.Direction == "incoming").ToList();
        if (incoming.Count == 0)
        {
            _floatingWindow?.HideFloating();
            return;
        }

        var behavior = _uiSettings.ReceiveBehavior;

        foreach (var t in incoming)
        {
            bool isNewIncoming = _notifiedIncomingIds.Add(t.TransferId);

            if (behavior == ReceiveBehavior.ShowWindow)
            {
                if (isNewIncoming)
                {
                    ShowAndActivate();
                }
            }
            else if (behavior == ReceiveBehavior.None)
            {
                // 第一次配對或需要 PIN 確認時，仍需顯示視窗讓使用者確認
                if (t.IsPendingApproval && _pendingNotifiedIds.Add(t.TransferId))
                {
                    ShowAndActivate();
                }
            }
        }

        if (behavior == ReceiveBehavior.FloatingWindow)
        {
            var target = incoming.FirstOrDefault(t => !t.IsFinished && !_dismissedFloatingIds.Contains(t.TransferId))
                      ?? incoming.LastOrDefault(t => !_dismissedFloatingIds.Contains(t.TransferId));

            if (target != null)
            {
                _floatingWindow ??= new FloatingTransferWindow(closedId =>
                {
                    if (!string.IsNullOrEmpty(closedId))
                    {
                        _dismissedFloatingIds.Add(closedId);
                    }
                });
                _floatingWindow.SetTheme(_isDarkMode ? ElementTheme.Dark : ElementTheme.Light);
                _floatingWindow.UpdateTransfer(target, _lastSnapshot?.SaveDir);
                _floatingWindow.ShowFloating();
            }
            else
            {
                _floatingWindow?.HideFloating();
            }
        }
        else
        {
            _floatingWindow?.HideFloating();
        }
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

    private void ThemeToggleBtn_Click(object sender, RoutedEventArgs e)
    {
        _isDarkMode = !_isDarkMode;
        _uiSettings.IsDarkMode = _isDarkMode;
        _uiSettings.Save();
        ApplyTheme(_isDarkMode);
    }

    private void ApplyTheme(bool isDark)
    {
        var theme = isDark ? ElementTheme.Dark : ElementTheme.Light;
        RootGrid.RequestedTheme = theme;
        _floatingWindow?.SetTheme(theme);

        if (isDark)
        {
            ThemeTrackBorder.Background = new SolidColorBrush(Colors.White);
            ThemeTrackBorder.BorderBrush = new SolidColorBrush(Color.FromArgb(255, 208, 208, 208));
            ThemeThumbBorder.Background = new SolidColorBrush(Color.FromArgb(255, 17, 17, 17));
            ThemeThumbBorder.HorizontalAlignment = HorizontalAlignment.Right;
            ThemeThumbIcon.Glyph = "\uE708";
            ThemeThumbIcon.Foreground = new SolidColorBrush(Colors.White);
        }
        else
        {
            ThemeTrackBorder.Background = new SolidColorBrush(Color.FromArgb(255, 43, 47, 51));
            ThemeTrackBorder.BorderBrush = new SolidColorBrush(Color.FromArgb(255, 64, 69, 74));
            ThemeThumbBorder.Background = new SolidColorBrush(Colors.White);
            ThemeThumbBorder.HorizontalAlignment = HorizontalAlignment.Left;
            ThemeThumbIcon.Glyph = "\uE706";
            ThemeThumbIcon.Foreground = new SolidColorBrush(Color.FromArgb(255, 43, 47, 51));
        }

        if (AppWindowTitleBar.IsCustomizationSupported())
        {
            var titleBar = AppWindow.TitleBar;
            titleBar.ButtonForegroundColor = isDark ? Colors.White : Colors.Black;
            titleBar.ButtonHoverForegroundColor = isDark ? Colors.White : Colors.Black;
            titleBar.ButtonHoverBackgroundColor = isDark
                ? Color.FromArgb(30, 255, 255, 255)
                : Color.FromArgb(20, 0, 0, 0);
        }
    }

    private void SettingsBtn_Click(object sender, RoutedEventArgs e)
    {
        if (_lastSnapshot != null)
        {
            SettingsDeviceNameBox.Text = _lastSnapshot.DeviceName;
            SettingsSaveDirBox.Text = _lastSnapshot.SaveDir;
        }
        TroubleshootOverlay.Visibility = Visibility.Collapsed;
        AboutOverlay.Visibility = Visibility.Collapsed;
        SettingsOverlay.Visibility = Visibility.Visible;
    }

    private void CloseSettingsBtn_Click(object sender, RoutedEventArgs e)
    {
        SettingsOverlay.Visibility = Visibility.Collapsed;
    }

    private void TroubleshootBtn_Click(object sender, RoutedEventArgs e)
    {
        SettingsOverlay.Visibility = Visibility.Collapsed;
        AboutOverlay.Visibility = Visibility.Collapsed;
        TroubleshootOverlay.Visibility = Visibility.Visible;
    }

    private void CloseTroubleshootBtn_Click(object sender, RoutedEventArgs e)
    {
        TroubleshootOverlay.Visibility = Visibility.Collapsed;
    }

    private void AboutBtn_Click(object sender, RoutedEventArgs e)
    {
        SettingsOverlay.Visibility = Visibility.Collapsed;
        TroubleshootOverlay.Visibility = Visibility.Collapsed;
        AboutOverlay.Visibility = Visibility.Visible;
    }

    private void CloseAboutBtn_Click(object sender, RoutedEventArgs e)
    {
        AboutOverlay.Visibility = Visibility.Collapsed;
    }

    private void OpenGitHubBtn_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            Process.Start(new ProcessStartInfo("https://github.com/zarakiz/QuickShare-WinUI3-Rust")
            {
                UseShellExecute = true
            });
        }
        catch
        {
            // Ignore browser launch errors gracefully
        }
    }

    private void OpenScriptsFolderLink_Click(Hyperlink sender, HyperlinkClickEventArgs args)
    {
        try
        {
            string? targetDir = null;
            var dir = new DirectoryInfo(AppContext.BaseDirectory);
            for (int i = 0; i < 6 && dir != null; i++)
            {
                string candidate = Path.Combine(dir.FullName, "scripts");
                if (Directory.Exists(candidate))
                {
                    targetDir = candidate;
                    break;
                }
                dir = dir.Parent;
            }
            targetDir ??= AppContext.BaseDirectory;
            Process.Start(new ProcessStartInfo("explorer.exe", targetDir) { UseShellExecute = true });
        }
        catch
        {
            // Ignore explorer launch errors gracefully
        }
    }

    private void OpenDebugFolderLink_Click(Hyperlink sender, HyperlinkClickEventArgs args)
    {
        try
        {
            var dir = UiSettings.GetDataFolder();
            Directory.CreateDirectory(dir);
            Process.Start(new ProcessStartInfo("explorer.exe", dir) { UseShellExecute = true });
        }
        catch
        {
            // Ignore explorer launch errors gracefully
        }
    }

    private void ReceiveBehaviorComboBox_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_suppressVisEvent) return;
        if (ReceiveBehaviorComboBox.SelectedItem is ComboBoxItem item &&
            item.Tag is string tag &&
            Enum.TryParse<ReceiveBehavior>(tag, out var behavior))
        {
            _uiSettings.ReceiveBehavior = behavior;
            _uiSettings.Save();
            if (behavior != ReceiveBehavior.FloatingWindow)
            {
                _floatingWindow?.HideFloating();
            }
        }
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
        UpdateAutoStartRegistry(AutoStartToggle.IsOn, StartMinimizedCheckBox.IsChecked == true);
    }

    private void StartMinimizedCheckBox_Changed(object sender, RoutedEventArgs e)
    {
        if (_suppressVisEvent) return;
        bool minimized = StartMinimizedCheckBox.IsChecked == true;
        _uiSettings.StartMinimizedToTray = minimized;
        _uiSettings.Save();

        if (AutoStartToggle.IsOn)
        {
            UpdateAutoStartRegistry(true, minimized);
        }
    }

    private static void UpdateAutoStartRegistry(bool enabled, bool startMinimized)
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunKeyPath, true);
            if (key == null) return;
            if (enabled)
            {
                var exePath = Environment.ProcessPath;
                if (!string.IsNullOrEmpty(exePath))
                {
                    string value = startMinimized ? $"\"{exePath}\" --minimized" : $"\"{exePath}\"";
                    key.SetValue(AppRunValueName, value);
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
