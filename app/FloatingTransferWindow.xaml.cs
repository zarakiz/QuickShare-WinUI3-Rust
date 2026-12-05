using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Windows.Graphics;
using Windows.UI;
using WinRT.Interop;

namespace QuickShareClone.App;

public sealed partial class FloatingTransferWindow : Window
{
    private const int GWL_EXSTYLE = -20;
    private const int WS_EX_LAYERED = 0x00080000;
    private const uint LWA_ALPHA = 0x00000002;
    private const int SW_SHOWNOACTIVATE = 4;

    [StructLayout(LayoutKind.Sequential)]
    private struct POINT { public int X, Y; }

    [DllImport("user32.dll")]
    private static extern int GetWindowLong(IntPtr hWnd, int nIndex);

    [DllImport("user32.dll")]
    private static extern int SetWindowLong(IntPtr hWnd, int nIndex, int dwNewLong);

    [DllImport("user32.dll")]
    private static extern bool SetLayeredWindowAttributes(IntPtr hwnd, uint crKey, byte bAlpha, uint dwFlags);

    [DllImport("user32.dll")]
    private static extern bool GetCursorPos(out POINT lpPoint);

    [DllImport("user32.dll")]
    private static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

    private string? _currentTransferId;
    private string? _savedDir;
    private bool _allowClose;
    private bool _isDragging;
    private bool _suppressOpacityEvent;
    private POINT _dragStartCursor;
    private PointInt32 _dragStartWindow;
    private int? _savedX;
    private int? _savedY;
    private double _opacity = 0.95;

    private readonly Action<string?> _onUserClosed;
    private readonly Action<double> _onOpacityChanged;
    private readonly Action<int, int> _onPositionChanged;

    public FloatingTransferWindow(
        double initialOpacity,
        int? initialX,
        int? initialY,
        Action<string?> onUserClosed,
        Action<double> onOpacityChanged,
        Action<int, int> onPositionChanged)
    {
        _opacity = Math.Clamp(initialOpacity, 0.25, 1.0);
        _savedX = initialX;
        _savedY = initialY;
        _onUserClosed = onUserClosed;
        _onOpacityChanged = onOpacityChanged;
        _onPositionChanged = onPositionChanged;

        InitializeComponent();

        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.IsResizable = false;
            presenter.IsMaximizable = false;
            presenter.IsMinimizable = false;
            presenter.IsAlwaysOnTop = true;
            presenter.SetBorderAndTitleBar(false, false);
        }

        AppWindow.IsShownInSwitchers = false;

        _suppressOpacityEvent = true;
        int pct = (int)Math.Round(_opacity * 100);
        OpacitySlider.Value = pct;
        OpacityPercentText.Text = $"{pct}%";
        _suppressOpacityEvent = false;

        ApplyWindowOpacity(_opacity);
        ApplyScreenRelativeBounds();

        AppWindow.Closing += (_, args) =>
        {
            if (!_allowClose)
            {
                args.Cancel = true;
                HideAndNotify();
            }
        };
    }

    private void ApplyWindowOpacity(double opacity)
    {
        try
        {
            IntPtr hwnd = WindowNative.GetWindowHandle(this);
            int exStyle = GetWindowLong(hwnd, GWL_EXSTYLE);
            if ((exStyle & WS_EX_LAYERED) == 0)
            {
                SetWindowLong(hwnd, GWL_EXSTYLE, exStyle | WS_EX_LAYERED);
            }
            byte alpha = (byte)Math.Clamp((int)Math.Round(opacity * 255), 64, 255);
            SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
        }
        catch
        {
            // Ignore layered window errors
        }
    }

    private void ApplyScreenRelativeBounds()
    {
        var displayArea = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary);
        int width = Math.Max(160, (int)Math.Round(displayArea.OuterBounds.Width * 0.15));
        int height = Math.Max(80, (int)Math.Round(displayArea.OuterBounds.Height * 0.10));

        AppWindow.Resize(new SizeInt32(width, height));

        var work = displayArea.WorkArea;
        int defaultX = work.X + work.Width - width - 16;
        int defaultY = work.Y + work.Height - height - 16;

        int x = _savedX ?? defaultX;
        int y = _savedY ?? defaultY;
        x = Math.Clamp(x, work.X, Math.Max(work.X, work.X + work.Width - width));
        y = Math.Clamp(y, work.Y, Math.Max(work.Y, work.Y + work.Height - height));

        AppWindow.Move(new PointInt32(x, y));
    }

    public void SetTheme(ElementTheme theme)
    {
        RootBorder.RequestedTheme = theme;
        if (theme == ElementTheme.Dark)
        {
            RootBorder.Background = new SolidColorBrush(Color.FromArgb(255, 28, 31, 36)); // #1C1F24
            RootBorder.BorderBrush = new SolidColorBrush(Color.FromArgb(255, 50, 55, 65)); // #323741
        }
        else
        {
            RootBorder.Background = new SolidColorBrush(Color.FromArgb(255, 255, 255, 255));
            RootBorder.BorderBrush = new SolidColorBrush(Color.FromArgb(255, 224, 227, 232));
        }
    }

    public void UpdateTransfer(TransferSnapshot transfer, string? fallbackSaveDir = null)
    {
        _currentTransferId = transfer.TransferId;
        _savedDir = !string.IsNullOrEmpty(transfer.SavedDir) ? transfer.SavedDir : fallbackSaveDir;

        if (transfer.IsPendingApproval)
        {
            ApprovalPanel.Visibility = Visibility.Visible;
            ProgressPanel.Visibility = Visibility.Collapsed;

            ApprovalHeaderText.Text = $"來自 {transfer.PeerName} · {transfer.TotalFiles} 個檔案";
            ApprovalSizeText.Text = NativeCore.FormatBytes(transfer.TotalBytes);
            ApprovalPinText.Text = $"PIN {transfer.PinCode}";
        }
        else
        {
            ApprovalPanel.Visibility = Visibility.Collapsed;
            ProgressPanel.Visibility = Visibility.Visible;

            StatusTitleText.Text = transfer.TitleText;
            FileInfoText.Text = string.IsNullOrEmpty(transfer.CurrentFile)
                ? transfer.PeerDisplayText
                : transfer.CurrentFile;
            SpeedText.Text = transfer.IsFinished
                ? NativeCore.FormatBytes(transfer.TotalBytes)
                : transfer.SpeedText;

            double pct = transfer.Status == "completed" ? 100 : transfer.ProgressPercent;
            PercentText.Text = $"{pct:F0}%";
            TransferProgressBar.Value = pct;

            if (transfer.IsFinished)
            {
                TransferProgressBar.Visibility = Visibility.Collapsed;
                CompletedActionsPanel.Visibility = Visibility.Visible;
                OpenFolderBtn.Visibility = transfer.ShowOpenFolder ? Visibility.Visible : Visibility.Collapsed;
                Grid.SetColumn(DoneBtn, transfer.ShowOpenFolder ? 1 : 0);
                Grid.SetColumnSpan(DoneBtn, transfer.ShowOpenFolder ? 1 : 2);
            }
            else
            {
                TransferProgressBar.Visibility = Visibility.Visible;
                CompletedActionsPanel.Visibility = Visibility.Collapsed;
            }
        }
    }

    public void ShowFloating()
    {
        if (!AppWindow.IsVisible && !_isDragging)
        {
            ApplyScreenRelativeBounds();
            ApplyWindowOpacity(_opacity);
            ShowWindow(WindowNative.GetWindowHandle(this), SW_SHOWNOACTIVATE);
        }
    }

    public void HideFloating()
    {
        AppWindow.Hide();
    }

    public void ForceClose()
    {
        _allowClose = true;
        Close();
    }

    private void HideAndNotify()
    {
        RightClickMenu.Hide();
        OpacityFlyout.Hide();
        AppWindow.Hide();
        _onUserClosed(_currentTransferId);
    }

    private void OpacityMenuItem_Click(object sender, RoutedEventArgs e)
    {
        FlyoutBase.ShowAttachedFlyout(RootBorder);
    }

    private void RootBorder_PointerPressed(object sender, PointerRoutedEventArgs e)
    {
        var props = e.GetCurrentPoint(RootBorder).Properties;
        if (!props.IsLeftButtonPressed) return;

        if (GetCursorPos(out _dragStartCursor))
        {
            _dragStartWindow = AppWindow.Position;
            _isDragging = true;
            RootBorder.CapturePointer(e.Pointer);
        }
    }

    private void RootBorder_PointerMoved(object sender, PointerRoutedEventArgs e)
    {
        if (!_isDragging) return;
        if (GetCursorPos(out var cur))
        {
            int newX = _dragStartWindow.X + (cur.X - _dragStartCursor.X);
            int newY = _dragStartWindow.Y + (cur.Y - _dragStartCursor.Y);
            AppWindow.Move(new PointInt32(newX, newY));
        }
    }

    private void RootBorder_PointerReleased(object sender, PointerRoutedEventArgs e)
    {
        EndDrag(e.Pointer);
    }

    private void RootBorder_PointerCaptureLost(object sender, PointerRoutedEventArgs e)
    {
        EndDrag(null);
    }

    private void EndDrag(Pointer? pointer)
    {
        if (!_isDragging) return;
        _isDragging = false;
        if (pointer != null)
        {
            RootBorder.ReleasePointerCapture(pointer);
        }
        var pos = AppWindow.Position;
        _savedX = pos.X;
        _savedY = pos.Y;
        _onPositionChanged(pos.X, pos.Y);
    }

    private void OpacitySlider_ValueChanged(object sender, RangeBaseValueChangedEventArgs e)
    {
        if (_suppressOpacityEvent) return;
        int pct = (int)Math.Round(e.NewValue);
        _opacity = Math.Clamp(pct / 100.0, 0.25, 1.0);
        OpacityPercentText.Text = $"{pct}%";
        ApplyWindowOpacity(_opacity);
        _onOpacityChanged(_opacity);
    }

    private void CloseMenuItem_Click(object sender, RoutedEventArgs e)
    {
        HideAndNotify();
    }

    private void AcceptBtn_Click(object sender, RoutedEventArgs e)
    {
        if (!string.IsNullOrEmpty(_currentTransferId))
        {
            NativeCore.qs_accept_transfer(_currentTransferId, true);
        }
    }

    private void DeclineBtn_Click(object sender, RoutedEventArgs e)
    {
        if (!string.IsNullOrEmpty(_currentTransferId))
        {
            NativeCore.qs_decline_transfer(_currentTransferId);
            HideAndNotify();
        }
    }

    private void OpenFolderBtn_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            if (!string.IsNullOrEmpty(_savedDir) && Directory.Exists(_savedDir))
            {
                Process.Start(new ProcessStartInfo("explorer.exe", _savedDir) { UseShellExecute = true });
            }
        }
        catch
        {
            // Ignore explorer launch errors gracefully
        }
    }

    private void DoneBtn_Click(object sender, RoutedEventArgs e)
    {
        if (!string.IsNullOrEmpty(_currentTransferId))
        {
            NativeCore.qs_dismiss_transfer(_currentTransferId);
        }
        HideAndNotify();
    }
}
