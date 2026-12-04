using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using System.Diagnostics;
using Windows.Graphics;

namespace QuickShareClone.App;

public sealed partial class FloatingTransferWindow : Window
{
    private string? _currentTransferId;
    private string? _savedDir;
    private bool _allowClose;
    private readonly Action<string?> _onUserClosed;

    public FloatingTransferWindow(Action<string?> onUserClosed)
    {
        _onUserClosed = onUserClosed;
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

    private void ApplyScreenRelativeBounds()
    {
        var displayArea = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary);
        int width = Math.Max(160, (int)Math.Round(displayArea.OuterBounds.Width * 0.15));
        int height = Math.Max(80, (int)Math.Round(displayArea.OuterBounds.Height * 0.10));

        AppWindow.Resize(new SizeInt32(width, height));

        int x = displayArea.WorkArea.X + displayArea.WorkArea.Width - width - 16;
        int y = displayArea.WorkArea.Y + displayArea.WorkArea.Height - height - 16;
        AppWindow.Move(new PointInt32(x, y));
    }

    public void SetTheme(ElementTheme theme)
    {
        RootBorder.RequestedTheme = theme;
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
        ApplyScreenRelativeBounds();
        AppWindow.Show();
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
        AppWindow.Hide();
        _onUserClosed(_currentTransferId);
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
