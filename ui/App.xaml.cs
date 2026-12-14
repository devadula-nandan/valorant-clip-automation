using System.Runtime.InteropServices;
using Microsoft.UI.Xaml;

namespace ValorantClipper_UI;

public partial class App : Application
{
    public static Window? Window { get; private set; }
    static Mutex? _single;

    public App()
    {
        InitializeComponent();
        UnhandledException += (_, e) => Log(e.Exception);
        AppDomain.CurrentDomain.UnhandledException += (_, e) => Log(e.ExceptionObject as Exception);
    }

    static void Log(Exception? e)
    {
        try { Directory.CreateDirectory(Core.Data); File.AppendAllText(Path.Combine(Core.Data, "ui-log.txt"), $"{DateTime.Now:s} {e}{Environment.NewLine}"); } catch { }
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        // One window only: a second launch brings the first to the front.
        _single = new Mutex(true, @"Local\ValorantClipper.UI", out var created);
        if (!created)
        {
            var h = FindWindowW(null, "Valorant Clipper");
            if (h != 0) { ShowWindow(h, 9); SetForegroundWindow(h); }
            Exit();
            return;
        }
        // WebView2 (YouTube embeds) keeps its profile with the app's data, not next to the exe.
        Environment.SetEnvironmentVariable("WEBVIEW2_USER_DATA_FOLDER", Path.Combine(Core.Data, "WebView2"));
        try
        {
            Core.EnsureRunning();
            Window = new MainWindow();
            Window.Activate();
        }
        catch (Exception e) { Log(e); throw; }
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern nint FindWindowW(string? cls, string title);
    [DllImport("user32.dll")] static extern bool ShowWindow(nint h, int cmd);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(nint h);
}
