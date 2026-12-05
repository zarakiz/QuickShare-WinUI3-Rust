using System.Runtime.InteropServices;
using System.Text;

namespace QuickShareClone.App;

public static class FullscreenDetector
{
    private const int QUNS_BUSY = 2;
    private const int QUNS_RUNNING_D3D_FULL_SCREEN = 3;
    private const int QUNS_PRESENTATION_MODE = 4;

    private const int GWL_STYLE = -16;
    private const int WS_CAPTION = 0x00C00000;
    private const uint MONITOR_DEFAULTTONEAREST = 2;

    [StructLayout(LayoutKind.Sequential)]
    private struct RECT
    {
        public int Left, Top, Right, Bottom;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Auto)]
    private struct MONITORINFO
    {
        public int cbSize;
        public RECT rcMonitor;
        public RECT rcWork;
        public uint dwFlags;
    }

    [DllImport("shell32.dll")]
    private static extern int SHQueryUserNotificationState(out int pquns);

    [DllImport("user32.dll")]
    private static extern IntPtr GetForegroundWindow();

    [DllImport("user32.dll")]
    private static extern IntPtr GetDesktopWindow();

    [DllImport("user32.dll")]
    private static extern IntPtr GetShellWindow();

    [DllImport("user32.dll", CharSet = CharSet.Auto)]
    private static extern int GetClassName(IntPtr hWnd, StringBuilder lpClassName, int nMaxCount);

    [DllImport("user32.dll")]
    private static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);

    [DllImport("user32.dll")]
    private static extern int GetWindowLong(IntPtr hWnd, int nIndex);

    [DllImport("user32.dll")]
    private static extern IntPtr MonitorFromWindow(IntPtr hwnd, uint dwFlags);

    [DllImport("user32.dll", CharSet = CharSet.Auto)]
    private static extern bool GetMonitorInfo(IntPtr hMonitor, ref MONITORINFO lpmi);

    public static bool IsFullscreenAppActive(params IntPtr[] ignoreHwnds)
    {
        try
        {
            if (SHQueryUserNotificationState(out int state) == 0)
            {
                if (state is QUNS_BUSY or QUNS_RUNNING_D3D_FULL_SCREEN or QUNS_PRESENTATION_MODE)
                {
                    return true;
                }
            }

            IntPtr fg = GetForegroundWindow();
            if (fg == IntPtr.Zero || fg == GetDesktopWindow() || fg == GetShellWindow())
            {
                return false;
            }

            foreach (var ignored in ignoreHwnds)
            {
                if (ignored != IntPtr.Zero && fg == ignored)
                {
                    return false;
                }
            }

            var cls = new StringBuilder(64);
            GetClassName(fg, cls, cls.Capacity);
            string className = cls.ToString();
            if (className is "Progman" or "WorkerW" or "Shell_TrayWnd")
            {
                return false;
            }

            if (!GetWindowRect(fg, out RECT winRect)) return false;

            IntPtr monitor = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
            if (monitor == IntPtr.Zero) return false;

            var mi = new MONITORINFO { cbSize = Marshal.SizeOf<MONITORINFO>() };
            if (!GetMonitorInfo(monitor, ref mi)) return false;

            RECT mon = mi.rcMonitor;
            bool coversMonitor = winRect.Left <= mon.Left && winRect.Top <= mon.Top &&
                                 winRect.Right >= mon.Right && winRect.Bottom >= mon.Bottom;
            if (!coversMonitor) return false;

            int style = GetWindowLong(fg, GWL_STYLE);
            return (style & WS_CAPTION) == 0;
        }
        catch
        {
            return false;
        }
    }
}
