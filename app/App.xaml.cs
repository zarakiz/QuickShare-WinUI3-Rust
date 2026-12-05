using Microsoft.UI.Xaml;
using System.Threading;

namespace QuickShareClone.App;

public partial class App : Application
{
    private const string SingleInstanceMutexName = "Local\\QuickShareClone_SingleInstance_Mutex";
    private const string ShowWindowEventName = "Local\\QuickShareClone_ShowWindow_Event";

    private Window? _window;
    private Mutex? _instanceMutex;
    private EventWaitHandle? _showEvent;

    public App()
    {
        InitializeComponent();
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        _instanceMutex = new Mutex(true, SingleInstanceMutexName, out bool createdNew);
        if (!createdNew)
        {
            try
            {
                if (EventWaitHandle.TryOpenExisting(ShowWindowEventName, out var existingEvent))
                {
                    existingEvent.Set();
                    existingEvent.Dispose();
                }
            }
            catch
            {
                // Ignore IPC errors
            }
            _instanceMutex.Dispose();
            _instanceMutex = null;
            Environment.Exit(0);
            return;
        }

        _showEvent = new EventWaitHandle(false, EventResetMode.AutoReset, ShowWindowEventName);
        var mainWindow = new MainWindow();
        _window = mainWindow;

        var wakeThread = new Thread(() =>
        {
            while (_showEvent != null)
            {
                try
                {
                    if (!_showEvent.WaitOne()) break;
                    mainWindow.DispatcherQueue.TryEnqueue(() => mainWindow.ActivateFromExternal());
                }
                catch
                {
                    break;
                }
            }
        })
        {
            IsBackground = true,
            Name = "SingleInstanceWakeThread"
        };
        wakeThread.Start();

        bool startMinimized = Environment.GetCommandLineArgs()
            .Any(a => string.Equals(a, "--minimized", StringComparison.OrdinalIgnoreCase));
        if (startMinimized)
        {
            _window.AppWindow.Hide();
        }
        else
        {
            _window.Activate();
        }
    }

    public void ReleaseSingleInstance()
    {
        try
        {
            _showEvent?.Dispose();
            _showEvent = null;
        }
        catch { }

        try
        {
            _instanceMutex?.ReleaseMutex();
            _instanceMutex?.Dispose();
            _instanceMutex = null;
        }
        catch { }
    }
}
